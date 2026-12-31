//! A storage location that stops answering holds up nothing else. A footage directory whose every call waits
//! (`SW_TEST_FOOTAGE_STALL`) and image writes that wait (`SW_TEST_IMAGES_WRITE_STALL`), against fakecam's streams: the
//! server starts, serves the API and its status, shows the location unavailable, keeps live video, analysis and its
//! journal going, counts what it could not write, stops within its bound, and carries on by itself once the drive
//! answers again.
use super::Service;
use super::analysis::{
    CAMERA_A, CAMERA_B, SEC, active, add_camera, add_camera_with, analysis_state, coverage, get,
    incidents, now_us, script, wait, walk,
};
use super::review1::{media_path, next_text, timeout};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long the server may take to stop while a drive does not answer: its own parts (the analysis thread's 3 s, the
/// camera sessions' 250 ms, the archives' 2 s and the runtime's 2 s) and the configuration apply in progress, 2 s in
/// all.
const STOP_BOUND: Duration = Duration::from_millis(9250);

/// A hook file's place in a new directory of its own (it is created to stall and removed to answer again).
fn hook(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    (dir, path)
}

/// The footage location's ID (the data directory's `footage`, the only one).
fn footage_id(s: &Service, owner: &str) -> String {
    get(s, owner, "/v0/storage")["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["value"]["purpose"] == "footage")
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .expect("a footage location")
}

/// `/v0/status`, asked with the time it took: the location `id`'s entry and the storage component's state.
fn status(s: &Service, owner: &str, id: &str) -> (Option<Value>, String, Duration) {
    let t = Instant::now();
    let r = s.request("GET", "/v0/status", &[("Authorization", owner)], None);
    let took = t.elapsed();
    assert_eq!(r.status, 200, "{}", r.json);
    let space = r.json["storage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == id)
        .cloned();
    (
        space,
        r.json["components"]["storage"].as_str().unwrap().to_owned(),
        took,
    )
}

/// The server's local diagnostics.
fn diagnostics(s: &Service) -> Value {
    let out = s.cli(&["status", "--diagnostic"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Waits for `/v0/status` to show the location `id` not mounted (and the storage component degraded), each answer
/// within a second.
fn shown_unavailable(s: &Service, owner: &str, id: &str) {
    wait(20, "the status to show the location unavailable", || {
        let (space, component, took) = status(s, owner, id);
        assert!(took < Duration::from_secs(1), "/v0/status took {took:?}");
        (space?["mounted"] == false && component == "degraded").then_some(())
    });
}

/// Live video of camera A's main stream: at least `records` media records arrive within 15 s.
fn live_flows(s: &mut Service, owner: &str, records: usize) {
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA_A,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}]});
    let instance = s.key();
    let mut w = s.socket(&media_path(&instance, "live", &set), owner, "sw.media.v0");
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut seen = 0;
    while seen < records {
        assert!(
            Instant::now() < deadline,
            "only {seen} live records in 15 s"
        );
        if let tungstenite::Message::Binary(_) = w.read().unwrap() {
            seen += 1;
        }
    }
}

/// Recorded continuously, with no analysis: the footage side alone.
fn recording(cam: &Fakecam, stall: &std::path::Path) -> (Service, String, String) {
    recording_with(cam, stall, &[])
}

/// [`recording`], with more of the server's environment.
fn recording_with(
    cam: &Fakecam,
    stall: &std::path::Path,
    env: &[(&str, &str)],
) -> (Service, String, String) {
    let mut all = vec![("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())];
    all.extend_from_slice(env);
    let mut s = Service::with_env(&all);
    let (_, owner) = s.owner();
    let continuous = json!([{"key":"mode","value":"continuous"}]);
    add_camera_with(&s, &owner, cam, 1, CAMERA_A, continuous, json!([]));
    let from = now_us();
    wait(40, "footage recorded", || {
        coverage(&s, &owner, CAMERA_A, from)
            .iter()
            .any(|(_, end)| *end > from + 3 * SEC)
            .then_some(())
    });
    let id = footage_id(&s, &owner);
    (s, owner, id)
}

/// The footage drive does not answer when the server starts: the start does not wait for it. The API and the local
/// status answer, the location is shown unavailable, live video flows, and the server stops within its bound.
#[test]
fn a_footage_drive_that_does_not_answer_at_the_start_holds_up_nothing_else() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let (mut s, owner, id) = recording(&cam, &stall);
    s.stop();
    std::fs::write(&stall, b"").unwrap();
    s.restart(true);
    for path in [
        "/v0/storage",
        "/v0/cameras",
        &format!("/v0/cameras/{CAMERA_A}/health"),
    ] {
        let t = Instant::now();
        get(&s, &owner, path);
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "{path} took {:?}",
            t.elapsed()
        );
    }
    shown_unavailable(&s, &owner, &id);
    let d = wait(
        20,
        "the diagnostics to say the location does not answer",
        || {
            let d = diagnostics(&s);
            d["storage"]
                .as_array()?
                .iter()
                .any(|l| l["id"] == id.as_str() && l["not_answering"] == true)
                .then_some(d)
        },
    );
    assert_eq!(d["recording_available"], Value::Null, "{d}");
    live_flows(&mut s, &owner, 20);
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "the server did not stop with the footage drive stalled"
    );
    eprintln!(
        "stopped in {:?} with the footage drive stalled",
        t.elapsed()
    );
}

/// The footage drive stops answering while the server runs: `/v0/status` keeps answering within a second and comes
/// to show the location unavailable, live video keeps flowing, and once the drive answers again recording resumes
/// with no restart. Stalled again, the server stops within its bound.
#[test]
fn a_footage_drive_that_stops_answering_holds_up_nothing_else_and_recording_resumes() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let (mut s, owner, id) = recording(&cam, &stall);
    let (space, _, _) = status(&s, &owner, &id);
    assert_eq!(space.unwrap()["mounted"], true);

    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    shown_unavailable(&s, &owner, &id);
    live_flows(&mut s, &owner, 20);

    // Back: the location is mounted again and footage after this moment is recorded, with no restart.
    std::fs::remove_file(&stall).unwrap();
    let back = now_us();
    wait(30, "the status to show the location mounted again", || {
        let (space, component, _) = status(&s, &owner, &id);
        (space?["mounted"] == true && component == "ready").then_some(())
    });
    wait(40, "footage recorded after the drive answers again", || {
        coverage(&s, &owner, CAMERA_A, back)
            .iter()
            .any(|(_, end)| *end > back + 3 * SEC)
            .then_some(())
    });

    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "the server did not stop with the footage drive stalled"
    );
    eprintln!(
        "stopped in {:?} with the footage drive stalled",
        t.elapsed()
    );
}
/// Stored preview times of camera A from `from_us` on.
fn pictures(s: &Service, owner: &str, from_us: i64) -> Vec<i64> {
    let p: sw_api::Pictures = serde_json::from_value(get(
        s,
        owner,
        &format!(
            "/v0/cameras/{CAMERA_A}/pictures?start_us={from_us}&end_us={}",
            now_us() + 10 * SEC
        ),
    ))
    .unwrap();
    p.times_us.into_iter().map(i64::from).collect()
}

/// The image directory's writes stop answering while analysis runs: tracks and incidents keep being published to the
/// journal and stored, the pictures that could not be written are counted, and once the writes answer again stills
/// are stored again with no restart. The server stops within its bound with the writes stalled.
#[test]
fn image_writes_that_do_not_answer_hold_up_nothing_else_and_stills_resume() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("images");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_IMAGES_WRITE_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    wait(30, "a stored preview picture", || {
        pictures(&s, &owner, now_us() - 120 * SEC).first().copied()
    });

    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 6 * SEC)]);
    // The journal: the incident is published while it lasts.
    let (incident, _) = wait(30, "an active incident in the journal", || {
        active(&s, &owner, "incident").pop()
    });
    // The store: it is stored, and ends there, with the image writes still stalled.
    wait(40, "the incident ended in the store", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == incident.as_str() && !i["end_us"].is_null())
    });
    let d = wait(20, "the pictures not written to be counted", || {
        let d = diagnostics(&s);
        (d["analysis"]["images_skipped"].as_u64()? > 0).then_some(d)
    });
    assert!(
        d["analysis"]["images"]["not_answered"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{d}"
    );

    // Back: new stills are stored, with no restart.
    std::fs::remove_file(&stall).unwrap();
    let back = now_us();
    wait(40, "a preview stored once the writes answer again", || {
        pictures(&s, &owner, back).first().copied()
    });

    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "the server did not stop with the image writes stalled"
    );
    eprintln!("stopped in {:?} with the image writes stalled", t.elapsed());
}

/// A camera removal waiting for its footage to go, on a footage drive that stops answering after a
/// good look. The removal's samples (every 250 ms here) read the quarantine count from the drive's prober, never from the
/// drive: the service loop keeps sampling, so `/v0/status` comes to show the location unavailable, the removal's
/// entry says the location is being checked, and the server stops within its bound.
#[test]
fn a_removal_waiting_on_a_footage_drive_that_stops_answering_holds_up_nothing_else() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let (mut s, owner, id) = recording_with(&cam, &stall, &[("SW_TEST_REMOVAL_SAMPLE_MS", "250")]);
    super::analysis::remove_versioned(&s, &owner, CAMERA_A);
    // Stalled before the pruner's next pass (a second apart): the removal waits for footage it cannot delete.
    std::fs::write(&stall, b"").unwrap();
    shown_unavailable(&s, &owner, &id);
    wait(20, "the removal's location shown being checked", || {
        let snapshot = get(&s, &owner, "/v0/snapshot?limit=200");
        let entry = snapshot["items"]
            .as_array()?
            .iter()
            .find(|i| i["resource"]["kind"] == "removal" && i["id"] == CAMERA_A)?
            .clone();
        (entry["resource"]["data"]["footage"]["locations"][0]["state"] == "checking").then_some(())
    });
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "the server did not stop with a removal waiting on the stalled drive"
    );
    eprintln!(
        "stopped in {:?} with a removal waiting on the stalled drive",
        t.elapsed()
    );
}

const SECOND: &str = "11111111-0000-4000-8000-000000000029";
const INDEX: &str = "11111111-0000-4000-8000-00000000002a";

/// Registers a location `id` of `purpose` in a new directory `name` of the test's own; its canonical path.
fn location(s: &Service, owner: &str, id: &str, name: &str, purpose: &str) -> PathBuf {
    let dir = s.dir.path().join(name);
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":name,"directory":dir,"purpose":purpose,"reserve_bytes":1024})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    dir
}

/// Sets camera A's main stream settings to `main`.
fn main_settings(s: &Service, owner: &str, main: Value) {
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(s, owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    camera["settings"]["main"] = main;
    super::analysis::put_versioned(s, owner, &path, &camera);
}

/// A stream reconfigured three times while its drive does not answer keeps the one writer it had.
/// Its close outlives its bound, and until that worker has ended the stream starts no other (the server logs that it
/// waits); live video keeps flowing meanwhile. Once the drive answers the late writer drains, and the stream records
/// again with no restart. A recording edit keeps the lane and its writer, so the first change is to the
/// stream's address, which builds the lane again and closes its writer; the next two, off and back on, are recording
/// edits, and the kept lane's new writer waits for the old one too.
#[test]
fn a_stream_reconfigured_on_a_stuck_drive_keeps_one_writer_and_records_once_it_answers() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let (mut s, owner, _) = recording(&cam, &stall);
    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    // Each change is let through before the next, so the server cannot fold them into one plan that matches the
    // first: the writer it closes on the stuck drive keeps the stream, and every later writer waits for it.
    let waits = |s: &Service| {
        s.log()
            .matches("the stream's last writer is still closing")
            .count()
    };
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    let main = camera["endpoints"]["main"].as_str().unwrap().to_owned();
    camera["endpoints"]["main"] = json!(format!("{main}&stream=0"));
    super::analysis::put_versioned(&s, &owner, &path, &camera);
    wait(30, "the stream to wait for its last writer", || {
        (waits(&s) >= 1).then_some(())
    });
    main_settings(&s, &owner, json!([{"key":"mode","value":"off"}]));
    main_settings(&s, &owner, json!([{"key":"mode","value":"continuous"}]));
    wait(30, "the stream to wait for its last writer again", || {
        (waits(&s) >= 2).then_some(())
    });
    live_flows(&mut s, &owner, 20);
    std::fs::remove_file(&stall).unwrap();
    let back = now_us();
    wait(60, "footage recorded once the drive answers", || {
        coverage(&s, &owner, CAMERA_A, back)
            .iter()
            .any(|(_, end)| *end > back + 3 * SEC)
            .then_some(())
    });
    s.stop();
}

/// A footage location whose index moves (an index location added) while its drive does not answer
/// keeps one archive on its footage directory. The old archive cannot finish, so the location is reported as one that
/// cannot be opened, waiting for it, instead of a second archive opening on the same files under the new index; once
/// the drive answers the old one retires and the location opens on its new index with no restart.
#[test]
fn a_location_whose_index_moves_on_a_stuck_drive_opens_once_its_old_archive_has_retired() {
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    wait(20, "the second location mounted", || {
        (status(&s, &owner, SECOND).0?["mounted"] == true).then_some(())
    });
    // Only the second location's drive stops answering.
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let index = location(&s, &owner, INDEX, "index", "index");
    let d = wait(
        30,
        "the second location waiting for its old archive",
        || {
            let d = diagnostics(&s);
            d["storage"]
                .as_array()?
                .iter()
                .any(|l| {
                    l["id"] == SECOND
                        && l["error"]
                            .as_str()
                            .is_some_and(|e| e.contains("previous archive is still closing"))
                })
                .then_some(d)
        },
    );
    assert!(
        !index.join(format!("{SECOND}.db")).exists(),
        "a second archive opened on the location: {d}"
    );
    std::fs::remove_file(&stall).unwrap();
    wait(40, "the second location open on its new index", || {
        (status(&s, &owner, SECOND).0?["mounted"] == true).then_some(())
    });
    assert!(index.join(format!("{SECOND}.db")).exists());
    s.stop();
}

/// Every file under `dir` with its size, to tell whether anything was written or removed there.
fn listing(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, u64> {
    let mut found = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(listing(&path));
        } else if let Ok(meta) = path.metadata() {
            found.insert(path, meta.len());
        }
    }
    found
}

/// A storage location deleted while its drive does not answer, its last writer still holding
/// pictures it could not write. The DELETE does not answer success while the archive can still write: it waits until
/// the drive answers and the archive has retired, and from its success on nothing on the location is written or
/// removed.
#[test]
fn a_location_deleted_on_a_stuck_drive_is_answered_only_once_its_archive_has_retired() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    // Camera A moves to the first location, so the second can be deleted; its writer there cannot finish.
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    for stream in ["main", "sub"] {
        camera["settings"][stream] = json!([{"key":"mode","value":"continuous"}]);
    }
    super::analysis::put_versioned(&s, &owner, &path, &camera);
    std::thread::sleep(Duration::from_secs(3));
    let tag = s
        .request(
            "GET",
            &format!("/v0/storage/{SECOND}"),
            &[("Authorization", &owner)],
            None,
        )
        .header("ETag")
        .unwrap()
        .to_owned();
    let (answer, answered) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let r = s.request_within(
                60,
                "DELETE",
                &format!("/v0/storage/{SECOND}"),
                &[("Authorization", &owner), ("If-Match", &tag)],
                None,
            );
            answer.send((r.status, r.json.to_string())).unwrap();
        });
        assert!(
            answered.recv_timeout(Duration::from_secs(6)).is_err(),
            "the deletion was answered while the location's archive could still write"
        );
        std::fs::remove_file(&stall).unwrap();
        let (code, body) = answered.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(code, 200, "{body}");
    });
    let after = listing(&second);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        listing(&second),
        after,
        "the deleted location was written or pruned after its deletion was answered"
    );
}

/// With a camera's removal pending, a location whose drive has not answered is being checked, not
/// shown to be unmounted: its deletion is refused with 409 `removal_in_progress`, so no footage of the removal it may
/// still hold is left behind unpruned.
#[test]
fn a_location_whose_drive_does_not_answer_is_not_deleted_while_a_removal_is_pending() {
    use super::removal::{SECOND, camera_a_on_a_second_location, delete_second, remove_camera_a};
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[
        ("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap()),
        ("SW_TEST_REMOVAL_SAMPLE_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    let second = camera_a_on_a_second_location(&s, &owner, &cam);
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    wait(20, "the second location not answering", || {
        diagnostics(&s)["storage"]
            .as_array()?
            .iter()
            .any(|l| l["id"] == SECOND && l["not_answering"] == true)
            .then_some(())
    });
    remove_camera_a(&mut s, &owner);
    let refused = delete_second(&s, &owner);
    assert_eq!(refused.status, 409, "{}", refused.json);
    assert_eq!(
        refused.json["code"], "removal_in_progress",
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
    std::fs::remove_file(&stall).unwrap();
    s.stop();
}

/// A retention turn held on an image volume that does not answer holds up nothing on the analysis
/// thread. With a pass starting every half second, the image volume stops answering, so the next turn holds there; a
/// camera added meanwhile is applied, and the analysis diagnostics keep refreshing (the second camera counted, and the
/// calls the held stills worker refused counted too). The server stops within its bound.
#[test]
fn a_retention_turn_held_on_the_image_drive_holds_up_no_camera_change() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    let (_hook, stall) = hook("images");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
        ("SW_TEST_IMAGES_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    wait(30, "a stored preview picture", || {
        pictures(&s, &owner, now_us() - 120 * SEC).first().copied()
    });
    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let refused = |d: &Value| {
        d["analysis"]["images"]["not_answered"]
            .as_u64()
            .unwrap_or(0)
    };
    let before = refused(&diagnostics(&s));
    add_camera(&s, &owner, &other, 2, CAMERA_B);
    let d = wait(
        30,
        "the second camera applied while the retention turn is held",
        || {
            let d = diagnostics(&s);
            (d["analysis"]["cameras"] == 2 && refused(&d) > before).then_some(d)
        },
    );
    eprintln!("applied with the retention turn held: {}", d["analysis"]);
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "the server did not stop with a retention turn held"
    );
    eprintln!("stopped in {:?} with a retention turn held", t.elapsed());
    std::fs::remove_file(&stall).unwrap();
}

/// A first configuration poll that fails after it has opened an archive on a footage drive that
/// does not answer. The server's start fails, and the process still ends within its bound: the teardown stops the
/// archive with the bounded shutdown, never the unbounded drop. Camera A's saved login state is made unreadable while
/// the server is stopped, which fails the first poll once the locations are open.
#[test]
fn a_failed_first_poll_on_a_stuck_drive_still_ends_within_the_bound() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let (mut s, _, _) = recording(&cam, &stall);
    s.stop();
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let rows = db.execute("UPDATE camera_auth SET state='{'", []).unwrap();
    assert!(rows > 0, "no saved login state to make unreadable");
    drop(db);
    std::fs::write(&stall, b"").unwrap();
    let t = Instant::now();
    assert!(
        s.restart_failing_within(STOP_BOUND),
        "the server did not end after its first poll failed on the stuck drive"
    );
    eprintln!(
        "ended in {:?} after the first poll failed on the stuck drive",
        t.elapsed()
    );
    let log = s.log();
    assert!(
        log.contains("its drive does not answer; stopping without waiting for it"),
        "{log}"
    );
    std::fs::remove_file(&stall).unwrap();
}

/// What the analysis store holds of `camera`'s tracks and incidents: how many, how many still open, and the latest end.
fn analysis_rows(s: &Service, camera: &str) -> [i64; 6] {
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let mut out = [0; 6];
    for (i, table) in ["tracks", "incidents"].into_iter().enumerate() {
        let (n, open, end): (i64, i64, i64) = db
            .query_row(
                &format!(
                    "SELECT count(*), coalesce(sum(end_us IS NULL), 0), coalesce(max(end_us), 0) FROM {table} WHERE camera = ?1"
                ),
                [camera],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        out[i * 3..i * 3 + 3].copy_from_slice(&[n, open, end]);
    }
    out
}

/// Whether the analysis store has closed `camera` to its writers (retired or removed).
fn closed_to_writers(s: &Service, camera: &str) -> bool {
    rusqlite::Connection::open(s.dir.path().join("analysis.sqlite"))
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM retired_cameras WHERE camera = ?1)
                 OR EXISTS(SELECT 1 FROM removed_cameras WHERE camera = ?1)",
            [camera],
            |r| r.get(0),
        )
        .unwrap()
}

/// A camera removed while a stills call is held on a drive that does not answer. It is closed to
/// the writers at once, on the analysis writer's own connection, so no batch for it is written after; its rows and
/// pictures go once the stills' worker answers again.
#[test]
fn a_camera_removed_while_a_stills_call_is_held_is_closed_at_once_and_purged_later() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    let (_hook, stall) = hook("images");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_IMAGES_WRITE_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    add_camera(&s, &owner, &other, 2, CAMERA_B);
    for camera in [CAMERA_A, CAMERA_B] {
        wait(40, "analysis running", || {
            (analysis_state(&s, &owner, camera).as_deref() == Some("running")).then_some(())
        });
    }
    let t0 = now_us();
    script(&s, &[walk(t0, t0 + 120 * SEC)]);
    wait(40, "a track of camera B", || {
        (analysis_rows(&s, CAMERA_B)[0] > 0).then_some(())
    });
    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    super::analysis::remove_versioned(&s, &owner, CAMERA_B);
    wait(
        15,
        "camera B closed to the writers while a stills call is held",
        || closed_to_writers(&s, CAMERA_B).then_some(()),
    );
    let closed = analysis_rows(&s, CAMERA_B);
    assert!(closed[0] > 0, "{closed:?}");
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        analysis_rows(&s, CAMERA_B),
        closed,
        "a batch for camera B was written after it was closed"
    );
    std::fs::remove_file(&stall).unwrap();
    wait(
        60,
        "camera B's analysis purged once the stills answer",
        || {
            (analysis_rows(&s, CAMERA_B)[0] == 0 && analysis_rows(&s, CAMERA_B)[3] == 0)
                .then_some(())
        },
    );
    s.stop();
}

/// Footage and stills on one drive (as on the trial) that turns slow, each call taking 3 s and then
/// answering, for 12 s. The status keeps answering within a second and never calls the drive away; recording carries
/// on, any footage lost meanwhile counted as a queue overflow; tracks and incidents keep being published, and the
/// stills skipped are counted. Once the delays stop, the status settles: the location mounted, the storage component
/// back to ready and the stills' directory verified, and new stills are stored.
#[test]
fn a_shared_drive_that_turns_slow_loses_nothing_beyond_the_stated_limits() {
    let cam = Fakecam::start(&[]);
    let (_hook, slow) = hook("drive");
    let drive = slow.to_str().unwrap();
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_FOOTAGE_STALL", drive),
        ("SW_TEST_IMAGES_WRITE_STALL", drive),
        ("SW_TEST_IMAGES_STALL", drive),
        ("SW_TEST_DRIVE_DELAY_MS", "3000"),
    ]);
    let (_, owner) = s.owner();
    let continuous = json!([{"key":"mode","value":"continuous"}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, continuous, json!([]));
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let from = now_us();
    wait(40, "footage recorded", || {
        coverage(&s, &owner, CAMERA_A, from)
            .iter()
            .any(|(_, end)| *end > from + 3 * SEC)
            .then_some(())
    });
    wait(30, "a stored preview picture", || {
        pictures(&s, &owner, now_us() - 120 * SEC).first().copied()
    });
    let id = footage_id(&s, &owner);
    let overflows = |s: &Service| {
        diagnostics(s)["storage"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["id"] == id.as_str())
            .and_then(|l| l["queue_overflows"].as_u64())
            .unwrap_or(0)
    };
    let skipped = |s: &Service| {
        diagnostics(s)["analysis"]["images_skipped"]
            .as_u64()
            .unwrap_or(0)
    };
    let (overflows_before, skipped_before) = (overflows(&s), skipped(&s));

    let slow_from = now_us();
    std::fs::write(&slow, b"").unwrap();
    script(&s, &[walk(slow_from + SEC, slow_from + 8 * SEC)]);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(12) {
        let (space, _, took) = status(&s, &owner, &id);
        assert!(took < Duration::from_secs(1), "/v0/status took {took:?}");
        assert_eq!(
            space.as_ref().map(|l| l["mounted"].clone()),
            Some(json!(true)),
            "a slow drive shown away: {space:?}"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    let (incident, _) = wait(20, "an incident in the journal", || {
        active(&s, &owner, "incident").pop()
    });
    eprintln!("incident {incident} published while the drive was slow");
    std::fs::remove_file(&slow).unwrap();
    let slow_to = now_us();

    // Settled: mounted, the storage component ready, the stills verified, and new stills stored.
    wait(30, "the status to settle", || {
        let (space, component, _) = status(&s, &owner, &id);
        let d = diagnostics(&s);
        (space?["mounted"] == true
            && component == "ready"
            && d["analysis"]["images"]["state"] == "verified")
            .then_some(())
    });
    wait(40, "a preview stored once the drive is quick again", || {
        pictures(&s, &owner, slow_to).first().copied()
    });
    wait(40, "footage recorded after the slow spell", || {
        coverage(&s, &owner, CAMERA_A, slow_to)
            .iter()
            .any(|(_, end)| *end > slow_to + 5 * SEC)
            .then_some(())
    });
    // Recording carried on through the slow spell; a gap in it is footage lost to a counted queue overflow.
    let spans = coverage(&s, &owner, CAMERA_A, slow_from - 5 * SEC);
    let gaps: Vec<(i64, i64)> = spans
        .windows(2)
        .filter(|w| w[1].0 - w[0].1 > 2 * SEC)
        .map(|w| (w[0].1, w[1].0))
        .filter(|(end, start)| *start > slow_from - 2 * SEC && *end < slow_to + 5 * SEC)
        .collect();
    let lost = overflows(&s) - overflows_before;
    eprintln!(
        "slow spell: gaps {gaps:?}, queue overflows {lost}, stills skipped {}",
        skipped(&s) - skipped_before
    );
    assert!(
        spans
            .iter()
            .any(|(start, end)| *start < slow_to && *end > slow_from + 2 * SEC),
        "nothing recorded while the drive was slow: {spans:?}"
    );
    assert!(
        gaps.is_empty() || lost > 0,
        "footage missing with no queue overflow counted: {gaps:?}"
    );
    assert!(
        skipped(&s) > skipped_before,
        "no still skipped while each call took 3 s"
    );
    let t = Instant::now();
    assert!(s.stop_within(STOP_BOUND));
    eprintln!("stopped in {:?} after the slow spell", t.elapsed());
}

/// The stop bound includes the configuration step in progress. A camera records on a location
/// whose drive stops answering, then an index location is added, which closes the camera's writers there (one close
/// bound for the location) and moves its archive (one retirement bound for every moved archive together). A stop sent
/// while that step runs still ends within the bound.
#[test]
fn a_stop_during_a_configuration_step_on_a_stuck_drive_ends_within_the_bound() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    location(&s, &owner, INDEX, "index", "index");
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "stopped in {:?} during a configuration step on the stuck drive",
        t.elapsed()
    );
    eprintln!(
        "stopped in {:?} during a configuration step on the stuck drive",
        t.elapsed()
    );
}

/// The newest analysis journal revision, read straight from the control database, so the reading never waits for the
/// API's write connection.
fn journal_revision(s: &Service) -> i64 {
    let db = rusqlite::Connection::open_with_flags(
        s.dir.path().join("config.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT COALESCE(MAX(revision),0) FROM control_journal",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// A storage registration whose drive check is held keeps no control write transaction open
/// meanwhile, so analysis keeps publishing to the event journal while the PUT waits, and the PUT answers 503 within
/// its bound. Once the drive answers the same PUT registers the location.
#[test]
fn a_storage_registration_held_on_its_drive_holds_up_no_journal_entry() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("drive");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_DRIVE_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let from = now_us();
    script(&s, &[walk(from + SEC, from + 40 * SEC)]);
    let before = journal_revision(&s);
    wait(30, "the walk published to the journal", || {
        (journal_revision(&s) > before).then_some(())
    });
    let dir = s.dir.path().join("drive-new");
    std::fs::create_dir_all(&dir).unwrap();
    let body = json!({"name":"New","directory":dir.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024});
    std::fs::write(&stall, b"").unwrap();
    let path = format!("/v0/storage/{SECOND}");
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let (answer, answered) = std::sync::mpsc::channel();
        let (path, body) = (&path, &body);
        scope.spawn(move || {
            let t = Instant::now();
            let r = s.request_within(
                20,
                "PUT",
                path,
                &[("Authorization", owner), ("If-None-Match", "*")],
                Some(body),
            );
            answer.send((t.elapsed(), r.status)).unwrap();
        });
        // The PUT is held on its drive check: give it a moment to start, then watch the journal.
        std::thread::sleep(Duration::from_millis(300));
        let held_from = journal_revision(s);
        wait(
            10,
            "a journal entry while the storage registration is held",
            || {
                if let Ok((took, status)) = answered.try_recv() {
                    panic!(
                        "the PUT answered {status} after {took:?}, before any journal entry was published while it was held"
                    );
                }
                (journal_revision(s) > held_from).then_some(())
            },
        );
        let (took, status) = answered.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(status, 503, "the held PUT");
        assert!(took < Duration::from_secs(7), "the held PUT took {took:?}");
    });
    // Once the drive answers the same registration goes through.
    std::fs::remove_file(&stall).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let r = s.request_within(
        20,
        "PUT",
        &path,
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&body),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Two footage locations, one whose drive stops answering and one that keeps answering, with
/// analysis running. The stuck one is shown unavailable, the healthy one keeps recording its camera, and both a track
/// and an incident are published to the journal while the other drive is stuck.
#[test]
fn a_stuck_footage_drive_beside_a_healthy_one_holds_up_neither_recording_nor_analysis() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let continuous = json!([{"key":"mode","value":"continuous"}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, continuous, json!([]));
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &other, 2, CAMERA_B, on_second, json!([]));
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let from = now_us();
    wait(60, "both locations recording", || {
        (listing(&second).len() > 2
            && coverage(&s, &owner, CAMERA_A, from)
                .iter()
                .any(|(_, end)| *end > from + 3 * SEC))
        .then_some(())
    });
    // Only the second location's drive stops answering.
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    wait(30, "the second location shown unavailable", || {
        (status(&s, &owner, SECOND).0?["mounted"] == false).then_some(())
    });
    let stuck_from = now_us();
    script(&s, &[walk(stuck_from + SEC, stuck_from + 8 * SEC)]);
    let (track, _) = wait(
        30,
        "a track published while the other drive is stuck",
        || active(&s, &owner, "track").pop(),
    );
    let (incident, _) = wait(
        30,
        "an incident published while the other drive is stuck",
        || active(&s, &owner, "incident").pop(),
    );
    wait(
        30,
        "camera A recorded on the healthy location meanwhile",
        || {
            coverage(&s, &owner, CAMERA_A, stuck_from)
                .iter()
                .any(|(_, end)| *end > stuck_from + 6 * SEC)
                .then_some(())
        },
    );
    let (space, component, _) = status(&s, &owner, SECOND);
    assert_eq!(
        space.map(|l| l["mounted"].clone()),
        Some(json!(false)),
        "the stuck location shown answering"
    );
    assert_eq!(component, "degraded");
    eprintln!("track {track} and incident {incident} published while the second drive was stuck");
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "stopped in {:?} with one of two drives stuck",
        t.elapsed()
    );
    eprintln!("stopped in {:?} with one of two drives stuck", t.elapsed());
}

/// One writer per stream across locations. A stream whose writer is held on a stuck location A is
/// moved to a healthy location B. B starts no writer for it until A's writer has joined (the server logs that it
/// waits), live video keeps flowing meanwhile, and once A's drive answers its writer drains and B records the stream.
#[test]
fn a_stream_moved_off_a_stuck_location_waits_for_its_old_writer_before_recording_elsewhere() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second, json!([]));
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let waits = |s: &Service| {
        s.log()
            .matches("the stream's last writer is still closing")
            .count()
    };
    let before = waits(&s);
    // The main stream moves to the data directory's footage location, which answers.
    let moved = now_us();
    main_settings(&s, &owner, json!([{"key":"mode","value":"continuous"}]));
    wait(30, "the moved stream to wait for its old writer", || {
        (waits(&s) > before).then_some(())
    });
    live_flows(&mut s, &owner, 20);
    std::thread::sleep(Duration::from_secs(3));
    let early: Vec<_> = coverage(&s, &owner, CAMERA_A, moved)
        .into_iter()
        .filter(|(_, end)| *end > moved + 2 * SEC)
        .collect();
    assert!(
        early.is_empty(),
        "the healthy location recorded the stream while its old writer was still held: {early:?}"
    );
    std::fs::remove_file(&stall).unwrap();
    let back = now_us();
    wait(60, "the stream recorded on the healthy location", || {
        coverage(&s, &owner, CAMERA_A, back)
            .iter()
            .any(|(_, end)| *end > back + 3 * SEC)
            .then_some(())
    });
    s.stop();
}

/// The one-writer rule holds for a kept lane too. A stream whose writer is
/// held on a stuck location A is moved to a healthy location B and waits. A recording edit then keeps its lane,
/// the waiting lane's retry comes round (every 5 s), and the stream is turned off and on again: through all of them
/// B starts no writer for it while A's is held. Once A's drive answers, B records the stream.
#[test]
fn review140_item1_a_kept_lane_waits_for_its_old_writer_through_edits_and_retries() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second, json!([]));
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let waits = |s: &Service| {
        s.log()
            .matches("the stream's last writer is still closing")
            .count()
    };
    let before = waits(&s);
    let moved = now_us();
    main_settings(&s, &owner, json!([{"key":"mode","value":"continuous"}]));
    wait(30, "the moved stream to wait for its old writer", || {
        (waits(&s) > before).then_some(())
    });
    let recorded_early = |s: &Service| -> Vec<(i64, i64)> {
        coverage(s, &owner, CAMERA_A, moved)
            .into_iter()
            .filter(|(_, end)| *end > moved + 2 * SEC)
            .collect()
    };
    // A recording edit on the kept, waiting lane, then the retry.
    main_settings(
        &s,
        &owner,
        json!([{"key":"mode","value":"continuous"},{"key":"pre_roll_us","value":4*SEC}]),
    );
    std::thread::sleep(Duration::from_secs(7));
    assert!(
        recorded_early(&s).is_empty(),
        "B recorded after a recording edit or a retry while A's writer was held: {:?}",
        recorded_early(&s)
    );
    // Off, then on again: the kept lane starts recording.
    main_settings(&s, &owner, json!([{"key":"mode","value":"off"}]));
    std::thread::sleep(Duration::from_secs(1));
    let waited = waits(&s);
    main_settings(&s, &owner, json!([{"key":"mode","value":"continuous"}]));
    wait(30, "the lane turned on to wait for the old writer", || {
        (waits(&s) > waited).then_some(())
    });
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        recorded_early(&s).is_empty(),
        "B recorded after the stream was turned off and on while A's writer was held: {:?}",
        recorded_early(&s)
    );
    live_flows(&mut s, &owner, 20);
    std::fs::remove_file(&stall).unwrap();
    let back = now_us();
    wait(60, "the stream recorded on the healthy location", || {
        coverage(&s, &owner, CAMERA_A, back)
            .iter()
            .any(|(_, end)| *end > back + 3 * SEC)
            .then_some(())
    });
    s.stop();
}

/// An archive retiring with a stream's writer held keeps the stream reserved. Camera A's main
/// stream records on a second location whose drive stops answering; the location's index moves (an index location
/// added), so its archive retires with the writer it holds; the stream is then pointed at the data directory's
/// location, which answers. It starts no writer there until the retiring archive's writer has ended, and once the
/// drive answers it records there.
#[test]
fn review140_item5_a_retiring_archive_keeps_its_stream_reserved() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second, json!([]));
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    location(&s, &owner, INDEX, "index", "index");
    wait(
        30,
        "the second location waiting for its old archive",
        || {
            diagnostics(&s)["storage"]
                .as_array()?
                .iter()
                .any(|l| {
                    l["id"] == SECOND
                        && l["error"]
                            .as_str()
                            .is_some_and(|e| e.contains("previous archive is still closing"))
                })
                .then_some(())
        },
    );
    let moved = now_us();
    main_settings(&s, &owner, json!([{"key":"mode","value":"continuous"}]));
    std::thread::sleep(Duration::from_secs(8));
    let early: Vec<_> = coverage(&s, &owner, CAMERA_A, moved)
        .into_iter()
        .filter(|(_, end)| *end > moved + 2 * SEC)
        .collect();
    assert!(
        early.is_empty(),
        "the healthy location recorded the stream while the retiring archive's writer was held: {early:?}"
    );
    std::fs::remove_file(&stall).unwrap();
    let back = now_us();
    wait(60, "the stream recorded on the healthy location", || {
        coverage(&s, &owner, CAMERA_A, back)
            .iter()
            .any(|(_, end)| *end > back + 3 * SEC)
            .then_some(())
    });
    s.stop();
}

/// A location's archive already retiring after its index moved, its writer holding pictures on a
/// drive that does not answer, then the location deleted. From the deletion's commit on nothing on it is written or
/// removed, even once the drive answers: every archive with that location ID, retiring ones included, is marked at
/// the configuration read that follows the commit, before any close or wait.
#[test]
fn a_retiring_archive_writes_nothing_once_its_location_is_deleted() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    // The index moves: the second location's archive retires, held by its writer on the stuck drive.
    location(&s, &owner, INDEX, "index", "index");
    wait(
        30,
        "the second location waiting for its old archive",
        || {
            diagnostics(&s)["storage"]
                .as_array()?
                .iter()
                .any(|l| {
                    l["id"] == SECOND
                        && l["error"]
                            .as_str()
                            .is_some_and(|e| e.contains("previous archive is still closing"))
                })
                .then_some(())
        },
    );
    // Camera A moves to the first location, so the second can be deleted.
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    for stream in ["main", "sub"] {
        camera["settings"][stream] = json!([{"key":"mode","value":"continuous"}]);
    }
    super::analysis::put_versioned(&s, &owner, &path, &camera);
    std::thread::sleep(Duration::from_secs(1));
    let tag = s
        .request(
            "GET",
            &format!("/v0/storage/{SECOND}"),
            &[("Authorization", &owner)],
            None,
        )
        .header("ETag")
        .unwrap()
        .to_owned();
    let (answer, answered) = std::sync::mpsc::channel();
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let tag = &tag;
        scope.spawn(move || {
            let r = s.request_within(
                60,
                "DELETE",
                &format!("/v0/storage/{SECOND}"),
                &[("Authorization", owner), ("If-Match", tag)],
                None,
            );
            answer.send((r.status, r.json.to_string())).unwrap();
        });
        wait(20, "the deletion committed", || {
            (s.request(
                "GET",
                &format!("/v0/storage/{SECOND}"),
                &[("Authorization", owner)],
                None,
            )
            .status
                == 404)
                .then_some(())
        });
        // The configuration read that follows the commit has marked the retiring archive.
        std::thread::sleep(Duration::from_secs(1));
        let committed = listing(&second);
        std::fs::remove_file(&stall).unwrap();
        let (code, body) = answered.recv_timeout(Duration::from_secs(40)).unwrap();
        assert_eq!(code, 200, "{body}");
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(
            listing(&second),
            committed,
            "the retiring archive wrote or removed on the location after its deletion committed"
        );
    });
}

/// Every configuration apply the server logged as having waited, in milliseconds.
fn apply_times(s: &Service) -> Vec<u64> {
    s.log()
        .lines()
        .filter_map(|l| {
            l.split("applying the configuration took ")
                .nth(1)?
                .strip_suffix(" ms")?
                .parse()
                .ok()
        })
        .collect()
}

/// The apply's one budget, with room for the rest of the step.
const APPLY_BOUND_MS: u64 = 2300;

/// One budget for a whole configuration apply. A stuck location holds several writers with mixed
/// close times (continuous streams held on the drive, an incidents-only stream with nothing to write), and its index
/// moves, so the apply closes them all and retires the archive. The apply returns within its 2 s, and a stop sent
/// during it ends within the server's parts and that 2 s.
#[test]
fn a_configuration_apply_closing_several_writers_on_a_stuck_drive_keeps_one_budget() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let continuous =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    let incidents =
        json!([{"key":"mode","value":"incidents"},{"key":"location_id","value":SECOND}]);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        continuous.clone(),
        continuous,
    );
    add_camera_with(
        &s,
        &owner,
        &other,
        2,
        CAMERA_B,
        incidents.clone(),
        incidents,
    );
    wait(60, "footage on the second location", || {
        (listing(&second).len() > 3).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    location(&s, &owner, INDEX, "index", "index");
    std::thread::sleep(Duration::from_millis(500));
    let t = Instant::now();
    assert!(
        s.stop_within(STOP_BOUND),
        "stopped in {:?} during an apply closing several writers",
        t.elapsed()
    );
    let took = t.elapsed();
    let applies = apply_times(&s);
    eprintln!(
        "stopped in {took:?} during an apply closing several writers; applies took {applies:?} ms"
    );
    assert!(
        applies.iter().all(|&ms| ms <= APPLY_BOUND_MS),
        "an apply outlived its budget: {applies:?} ms"
    );
}

/// The apply's one budget covers opening a location too. Another process holds a new location's
/// writer lock, so its open waits for it; the apply gives up within its 2 s and the location is tried again later, and
/// a stop sent meanwhile ends within the bound.
#[test]
fn a_location_whose_lock_is_held_is_waited_for_within_the_apply_budget() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(
            s.dir
                .path()
                .join(format!("archive-{SECOND}.db.writer-lock")),
        )
        .unwrap();
    lock.lock().unwrap();
    location(&s, &owner, SECOND, "second", "footage");
    wait(20, "the location's open given up", || {
        (!apply_times(&s).is_empty()).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    assert!(s.stop_within(STOP_BOUND), "stopped in {:?}", t.elapsed());
    let applies = apply_times(&s);
    eprintln!(
        "stopped in {:?} with a location's lock held; applies took {applies:?} ms",
        t.elapsed()
    );
    assert!(
        applies.iter().all(|&ms| ms <= APPLY_BOUND_MS),
        "an apply outlived its budget: {applies:?} ms"
    );
    drop(lock);
}

/// The configuration as exported, with its ETag, and a copy that adds a new footage location for each directory.
fn import_adding(s: &Service, owner: &str, dirs: &[(&str, &std::path::Path)]) -> (String, String) {
    let r = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200);
    let generation = r.header("ETag").unwrap().to_owned();
    let mut backup: toml::Table = String::from_utf8(r.bytes).unwrap().parse().unwrap();
    let storage = backup
        .entry("storage")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .unwrap();
    for (n, (id, dir)) in dirs.iter().enumerate() {
        let mut location = toml::Table::new();
        location.insert("name".into(), format!("Drive {n}").into());
        location.insert("directory".into(), dir.to_str().unwrap().into());
        location.insert("purpose".into(), "footage".into());
        location.insert("reserve_bytes".into(), 1024.into());
        storage.insert((*id).to_owned(), location.into());
    }
    (generation, backup.to_string())
}

/// The names in a directory.
fn names(dir: &std::path::Path) -> Vec<String> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

/// An import that registers two locations, its check of the second held past the request's bound.
/// The import answers 503; once the held check ends, its job writes nothing into the second directory and removes what
/// it wrote into the first, so neither keeps a sentinel. The same import then goes through.
#[test]
fn an_import_whose_drive_check_times_out_leaves_no_sentinels_once_its_job_ends() {
    let (_hook, stall) = hook("drive");
    let mut s = Service::with_env(&[("SW_TEST_DRIVE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let first = s.dir.path().join("drive-a");
    let second = s.dir.path().join("drive-b");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let (first, second) = (
        first.canonicalize().unwrap(),
        second.canonicalize().unwrap(),
    );
    let (generation, text) = import_adding(
        &s,
        &owner,
        &[
            ("11111111-0000-4000-8000-000000000031", &first),
            ("11111111-0000-4000-8000-000000000032", &second),
        ],
    );
    // Only the second directory's check is held.
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    let import = || {
        s.request_text_within(
            "PUT",
            "/v0/configuration",
            &[("Authorization", owner.as_str()), ("If-Match", &generation)],
            Some(("application/toml", &text)),
            20,
        )
    };
    let t = Instant::now();
    let r = import();
    assert_eq!(r.status, 503, "{}", r.json);
    assert!(
        t.elapsed() < Duration::from_secs(7),
        "the import took {:?}",
        t.elapsed()
    );
    // The held check ends after the request failed.
    std::fs::remove_file(&stall).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(names(&first), Vec::<String>::new(), "the first directory");
    assert_eq!(names(&second), Vec::<String>::new(), "the second directory");
    let r = import();
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(names(&first).len(), 3, "{:?}", names(&first));
    assert_eq!(names(&second).len(), 3, "{:?}", names(&second));
}

/// A new location's directory replaced by an empty one between its check and the write. The write
/// commits, but the server refuses the empty directory as unverified, as it would a blank disk mounted at the path:
/// it is shown unavailable, and a camera set to record there writes nothing into it.
#[test]
fn a_directory_swapped_after_its_check_is_refused_as_unverified_and_never_written() {
    let cam = Fakecam::start(&[]);
    let (_hook, hold) = hook("staged");
    let mut s = Service::with_env(&[("SW_TEST_STAGED_HOLD", hold.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let dir = s.dir.path().join("drive-new");
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    std::fs::write(&hold, b"").unwrap();
    let body = json!({"name":"New","directory":dir,"purpose":"footage","reserve_bytes":1024});
    let path = format!("/v0/storage/{SECOND}");
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let (path, body) = (&path, &body);
        let put = scope.spawn(move || {
            s.request_within(
                20,
                "PUT",
                path,
                &[("Authorization", owner), ("If-None-Match", "*")],
                Some(body),
            )
        });
        wait(10, "the directory checked and stamped", || {
            dir.join(".sw-volume").exists().then_some(())
        });
        // Swapped: the checked directory moves away, and an empty one takes its path.
        std::fs::rename(&dir, s.dir.path().join("drive-moved")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::remove_file(&hold).unwrap();
        let r = put.join().unwrap();
        assert_eq!(r.status, 201, "{}", r.json);
    });
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(s, owner, &cam, 1, CAMERA_A, on_second, json!([]));
    shown_unavailable(s, owner, SECOND);
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(names(&dir), Vec::<String>::new(), "the empty directory");
}

/// A storage change held on its drive check holds no shared writer, so an unrelated camera change
/// meanwhile answers at once. Once the drive answers the storage change goes through.
#[test]
fn a_camera_change_does_not_wait_for_a_storage_change_held_on_its_drive() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("drive");
    let mut s = Service::with_env(&[("SW_TEST_DRIVE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let dir = s.dir.path().join("drive-new");
    std::fs::create_dir(&dir).unwrap();
    let body = json!({"name":"New","directory":dir.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024});
    let path = format!("/v0/storage/{SECOND}");
    std::fs::write(&stall, b"").unwrap();
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let (path, body) = (&path, &body);
        let put = scope.spawn(move || {
            let t = Instant::now();
            let r = s.request_within(
                20,
                "PUT",
                path,
                &[("Authorization", owner), ("If-None-Match", "*")],
                Some(body),
            );
            (r, t.elapsed())
        });
        std::thread::sleep(Duration::from_millis(500));
        let t = Instant::now();
        main_settings(s, owner, json!([{"key":"mode","value":"continuous"}]));
        let took = t.elapsed();
        assert!(
            took < Duration::from_secs(1),
            "the camera change waited {took:?} for the storage change"
        );
        std::fs::remove_file(&stall).unwrap();
        let (r, took) = put.join().unwrap();
        assert_eq!(r.status, 201, "{}", r.json);
        assert!(
            took < Duration::from_secs(5),
            "the storage change took {took:?}"
        );
    });
}

/// An import held on its drive check while a camera change commits. The import's version no longer
/// matches when it takes the writer again, so it is refused with 412 `stale_version`, before any location check.
#[test]
fn an_import_overtaken_while_its_drive_is_checked_answers_stale_version() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("drive");
    let mut s = Service::with_env(&[("SW_TEST_DRIVE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let dir = s.dir.path().join("drive-new");
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let (generation, text) = import_adding(&s, &owner, &[(SECOND, &dir)]);
    std::fs::write(&stall, b"").unwrap();
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let (generation, text) = (&generation, &text);
        let import = scope.spawn(move || {
            s.request_text_within(
                "PUT",
                "/v0/configuration",
                &[("Authorization", owner), ("If-Match", generation)],
                Some(("application/toml", text)),
                20,
            )
        });
        std::thread::sleep(Duration::from_millis(500));
        let camera = scope.spawn(move || {
            main_settings(s, owner, json!([{"key":"mode","value":"continuous"}]));
        });
        std::thread::sleep(Duration::from_millis(1000));
        std::fs::remove_file(&stall).unwrap();
        camera.join().unwrap();
        let r = import.join().unwrap();
        assert_eq!(r.status, 412, "{}", r.json);
        assert_eq!(r.json["code"], "stale_version", "{}", r.json);
    });
    // Nothing was registered, and the job removed what it wrote.
    let storage = get(s, owner, "/v0/storage");
    assert!(
        !storage["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == SECOND),
        "{storage}"
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(names(&dir), Vec::<String>::new());
}

/// The configuration without storage location `id`, imported, waiting up to `seconds` for the answer.
fn import_without(s: &Service, owner: &str, id: &str, seconds: u32) -> super::api::Reply {
    let r = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200);
    let generation = r.header("ETag").unwrap().to_owned();
    let mut backup: toml::Table = String::from_utf8(r.bytes).unwrap().parse().unwrap();
    backup["storage"]
        .as_table_mut()
        .unwrap()
        .remove(id)
        .unwrap();
    s.request_text_within(
        "PUT",
        "/v0/configuration",
        &[("Authorization", owner), ("If-Match", &generation)],
        Some(("application/toml", &backup.to_string())),
        seconds,
    )
}

/// DELETE of location `id` with its current version, waiting up to `seconds` for the answer.
fn delete_location(s: &Service, owner: &str, id: &str, seconds: u32) -> super::api::Reply {
    let path = format!("/v0/storage/{id}");
    let tag = s
        .request("GET", &path, &[("Authorization", owner)], None)
        .header("ETag")
        .unwrap()
        .to_owned();
    s.request_within(
        seconds,
        "DELETE",
        &path,
        &[("Authorization", owner), ("If-Match", &tag)],
        None,
    )
}

/// A footage location whose directory can no longer be opened (an I/O error, here a permission
/// error) while a camera's removal waits for its footage there. The error is not the drive being away: the status
/// does not show it answered, and both DELETE and an import that drops the location are refused with 409
/// `removal_in_progress`.
#[test]
fn a_probe_error_is_not_an_unmount_for_a_location_holding_a_removal() {
    use std::os::unix::fs::PermissionsExt;
    let cam = Fakecam::start(&[]);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o000)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = Restore(second.clone());
    super::analysis::remove_versioned(&s, &owner, CAMERA_A);
    // A few looks of the prober, each an error.
    std::thread::sleep(Duration::from_secs(3));
    let r = delete_location(&s, &owner, SECOND, 10);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (409, Some("removal_in_progress")),
        "{}",
        r.json
    );
    let r = import_without(&s, &owner, SECOND, 10);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (409, Some("removal_in_progress")),
        "{}",
        r.json
    );
    assert_eq!(
        get(&s, &owner, &format!("/v0/storage/{SECOND}"))["id"],
        SECOND
    );
}

/// A location whose old archive is still retiring (a move of the index off a drive that does not
/// answer) is not in the open list, yet not shut down: while a removal is pending its DELETE is refused with 409
/// `removal_in_progress` at once, as for a check that has not answered.
#[test]
fn a_location_still_retiring_is_unresolved_for_a_pending_removal() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    location(&s, &owner, INDEX, "index", "index");
    wait(
        30,
        "the second location waiting for its old archive",
        || {
            diagnostics(&s)["storage"]
                .as_array()?
                .iter()
                .any(|l| {
                    l["id"] == SECOND
                        && l["error"]
                            .as_str()
                            .is_some_and(|e| e.contains("previous archive is still closing"))
                })
                .then_some(())
        },
    );
    super::analysis::remove_versioned(&s, &owner, CAMERA_A);
    let t = Instant::now();
    let r = delete_location(&s, &owner, SECOND, 10);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (409, Some("removal_in_progress")),
        "{}",
        r.json
    );
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "the DELETE took {:?}",
        t.elapsed()
    );
    std::fs::remove_file(&stall).unwrap();
}

/// An import that drops a footage location whose writer is held on a drive that does not answer
/// is answered, as a DELETE is, only once the location's archive has shut down; nothing is written there after.
#[test]
fn an_import_that_drops_a_location_waits_for_its_archive_to_shut_down() {
    let cam = Fakecam::start(&[]);
    let (_hook, stall) = hook("footage");
    let mut s = Service::with_env(&[("SW_TEST_FOOTAGE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let second = location(&s, &owner, SECOND, "second", "footage");
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (listing(&second).len() > 2).then_some(())
    });
    std::fs::write(&stall, second.to_str().unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    // Camera A moves to the first location, so the import may drop the second.
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    for stream in ["main", "sub"] {
        camera["settings"][stream] = json!([{"key":"mode","value":"continuous"}]);
    }
    super::analysis::put_versioned(&s, &owner, &path, &camera);
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let (answer, answered) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let r = import_without(s, owner, SECOND, 60);
            answer.send((r.status, r.json.to_string())).unwrap();
        });
        wait(20, "the import committed", || {
            (s.request(
                "GET",
                &format!("/v0/storage/{SECOND}"),
                &[("Authorization", owner)],
                None,
            )
            .status
                == 404)
                .then_some(())
        });
        std::thread::sleep(Duration::from_secs(3));
        assert!(
            answered.try_recv().is_err(),
            "the import answered while the dropped location's archive was still open"
        );
        let committed = listing(&second);
        std::fs::remove_file(&stall).unwrap();
        let (code, body) = answered.recv_timeout(Duration::from_secs(40)).unwrap();
        assert_eq!(code, 200, "{body}");
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(listing(&second), committed);
    });
}

/// A removal's count that outlives its 3 s bound answers with the quarantine counts the location's
/// prober last found, marked as a lower bound, rather than zero.
#[test]
fn a_count_past_its_bound_keeps_the_cached_quarantine_counts() {
    let (_hook, hold) = hook("measure");
    let mut s = Service::with_env(&[("SW_TEST_MEASURE_STALL", hold.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let cam = Fakecam::start(&[]);
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let quarantined = s.dir.path().join(format!(
        "footage/quarantine/{CAMERA_A}/main/2026-01-01/1_0.mp4"
    ));
    std::fs::create_dir_all(quarantined.parent().unwrap()).unwrap();
    std::fs::write(&quarantined, b"damaged").unwrap();
    let count = |s: &Service| get(s, &owner, &format!("/v0/cameras/{CAMERA_A}/removal"));
    wait(20, "the quarantined file counted", || {
        (count(&s)["footage"]["quarantined"] == 1).then_some(())
    });
    std::fs::write(&hold, b"").unwrap();
    let t = Instant::now();
    let counted = count(&s);
    assert!(
        t.elapsed() < Duration::from_secs(4),
        "the count took {:?}",
        t.elapsed()
    );
    assert_eq!(counted["footage"]["quarantined"], 1, "{counted}");
    assert_eq!(counted["footage"]["at_least"], true, "{counted}");
    std::fs::remove_file(&hold).unwrap();
}

/// Camera A's purge keeps failing (a stills call is held, so the stills' worker refuses it) and
/// waits out a doubling backoff. Camera B, removed during that backoff, is closed to the writers at once, and no batch
/// for it is written after.
#[test]
fn a_camera_removed_during_another_purges_backoff_is_closed_at_once() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    let (_hook, stall) = hook("images");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_IMAGES_WRITE_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    add_camera(&s, &owner, &other, 2, CAMERA_B);
    for camera in [CAMERA_A, CAMERA_B] {
        wait(40, "analysis running", || {
            (analysis_state(&s, &owner, camera).as_deref() == Some("running")).then_some(())
        });
    }
    let t0 = now_us();
    script(&s, &[walk(t0, t0 + 120 * SEC)]);
    wait(40, "a track of camera B", || {
        (analysis_rows(&s, CAMERA_B)[0] > 0).then_some(())
    });
    std::fs::write(&stall, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    super::analysis::remove_versioned(&s, &owner, CAMERA_A);
    // A's purge has failed twice: it now waits 10 s before its next try.
    wait(30, "camera A's purge backing off", || {
        s.log()
            .contains("removing a deleted camera's data is tried again in 10 s")
            .then_some(())
    });
    super::analysis::remove_versioned(&s, &owner, CAMERA_B);
    let t = Instant::now();
    wait(
        3,
        "camera B closed to the writers during camera A's purge backoff",
        || closed_to_writers(&s, CAMERA_B).then_some(()),
    );
    eprintln!("camera B closed to the writers in {:?}", t.elapsed());
    let closed = analysis_rows(&s, CAMERA_B);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        analysis_rows(&s, CAMERA_B),
        closed,
        "a batch for camera B was written after it was closed"
    );
    std::fs::remove_file(&stall).unwrap();
    s.stop();
}
