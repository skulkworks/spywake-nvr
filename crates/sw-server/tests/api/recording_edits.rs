//! A recording edit (a stream's mode, pre-roll or post-roll) applies to the running camera in place. The source
//! stays connected (counted as RTSP sessions at fakecam), analysis keeps running with its open incident and live
//! track, and the index proves what was recorded. Each camera is analysed on its main stream, the one edited, so an
//! edit that rebuilt the stream would end the track and close the incident.
use super::Service;
use super::analysis::{
    CAMERA_A, SEC, active, active_track, add_camera_with, analysed, analysis_state, ended_after,
    get, incident_settings, incidents, long_walk, now_us, put_versioned, script, still_live,
    stream_coverage, stream_health, wait, walk,
};
use super::setup::{Fakecam, requests};
use serde_json::{Value, json};
use std::time::Duration;

fn continuous() -> Value {
    json!([{"key":"mode","value":"continuous"}])
}

/// A camera analysed on its main stream (with `main` settings, the sub stream off), both streams live, a long walk on
/// and its track and incident open: the service, the owner, the track's and the incident's ids.
fn watched(cam: &Fakecam, main: Value) -> (Service, String, String, String) {
    let (s, owner) = analysed();
    add_camera_with(
        &s,
        &owner,
        cam,
        1,
        CAMERA_A,
        main,
        json!([{"key":"mode","value":"off"}]),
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
    wait(20, "both streams live", || {
        (stream_health(&s, &owner, CAMERA_A, "main").1 == "live"
            && stream_health(&s, &owner, CAMERA_A, "sub").1 == "live")
            .then_some(())
    });
    script(&s, &[long_walk(180)]);
    let (track, _) = active_track(&s, &owner, CAMERA_A);
    let (incident, _) = wait(30, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    (s, owner, track, incident)
}

/// The camera's sessions with the source so far: each lane's RTSP PLAY.
fn plays(cam: &Fakecam) -> usize {
    requests(cam, "rtsp-PLAY")
}

/// Replaces the main stream's settings.
fn edit_main(s: &Service, owner: &str, main: Value) {
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(s, owner, &path)["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    camera.as_object_mut().unwrap().remove("state");
    camera["settings"]["main"] = main;
    put_versioned(s, owner, &path, &camera);
}

/// Asserts that the incident is still open in the mirror.
fn still_open(s: &Service, owner: &str, incident: &str, after: &str) {
    assert!(
        active(s, owner, "incident")
            .iter()
            .any(|(id, _)| id == incident),
        "the incident closed after {after}"
    );
}

/// The open incident's range start.
fn open_start(s: &Service, owner: &str, incident: &str) -> i64 {
    active(s, owner, "incident")
        .into_iter()
        .find(|(id, _)| id == incident)
        .unwrap()
        .1["start_us"]
        .as_i64()
        .unwrap()
}

fn sleep_until(at: i64) {
    let left = at - now_us();
    if left > 0 {
        std::thread::sleep(Duration::from_micros(left as u64));
    }
}

/// Incidents to continuous during an open incident: one session, the track and incident go on, and the main stream's
/// footage runs unbroken from the incident's start through the change: one interval.
#[test]
fn j28_to_continuous_keeps_the_session_and_records_with_no_gap() {
    let cam = Fakecam::start(&[]);
    let (s, owner, track, incident) = watched(&cam, incident_settings());
    let start_us = open_start(&s, &owner, &incident);
    let before = plays(&cam);
    edit_main(&s, &owner, continuous());
    let changed = now_us();
    still_live(&s, &owner, &track, "a mode change to continuous");
    still_open(&s, &owner, &incident, "a mode change to continuous");
    sleep_until(changed + 8 * SEC);
    let now = now_us();
    assert_eq!(plays(&cam), before, "no new session");
    let main = stream_coverage(&s, &owner, CAMERA_A, "main", start_us - 10 * SEC);
    assert_eq!(main.len(), 1, "main {main:?}: one interval, no gap");
    assert!(
        main[0].0 <= start_us && main[0].1 >= now - 2 * SEC,
        "main {main:?}: from the incident's start {start_us} to now {now}"
    );
    still_live(&s, &owner, &track, "the change, at the end");
}

/// Continuous to incidents during an open incident: one session, the track and incident go on, and the main stream
/// records unbroken from before the change to the incident's normal end, then stops.
#[test]
fn j28_to_incidents_keeps_an_open_incidents_recording_to_its_end() {
    let cam = Fakecam::start(&[]);
    let (s, owner, track, incident) = watched(&cam, continuous());
    let before = plays(&cam);
    let changed = now_us();
    edit_main(&s, &owner, incident_settings());
    still_live(&s, &owner, &track, "a mode change to incidents");
    still_open(&s, &owner, &incident, "a mode change to incidents");
    sleep_until(changed + 6 * SEC);
    still_open(&s, &owner, &incident, "a mode change to incidents, later");
    // The walker leaves: the incident ends at its normal end.
    script(&s, &[]);
    let ended = wait(60, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == incident.as_str() && !i["end_us"].is_null())
    });
    let end_us = ended["end_us"].as_i64().unwrap();
    sleep_until(end_us + 8 * SEC);
    assert_eq!(plays(&cam), before, "no new session");
    let main = stream_coverage(&s, &owner, CAMERA_A, "main", changed - 10 * SEC);
    assert_eq!(main.len(), 1, "main {main:?}: one interval, no gap");
    assert!(
        main[0].0 <= changed - 5 * SEC,
        "main {main:?}: continuous before the change at {changed}"
    );
    assert!(
        main[0].1 >= end_us - SEC / 4 && main[0].1 <= end_us + 4 * SEC,
        "main {main:?}: recording ends at the incident's end, {end_us}"
    );
}

/// Continuous to off: one session, the track and incident go on, and the main stream's recording stops at the next
/// key after the change, its last segment finished cleanly: indexed and exported.
#[test]
fn j28_to_off_keeps_the_session_and_finishes_the_segment() {
    let cam = Fakecam::start(&[]);
    let (s, owner, track, incident) = watched(&cam, continuous());
    let before = plays(&cam);
    let changed = now_us();
    edit_main(&s, &owner, json!([{"key":"mode","value":"off"}]));
    still_live(&s, &owner, &track, "a mode change to off");
    still_open(&s, &owner, &incident, "a mode change to off");
    // Past the store's index commit (about every 10 s).
    sleep_until(changed + 15 * SEC);
    assert_eq!(plays(&cam), before, "no new session");
    let main = stream_coverage(&s, &owner, CAMERA_A, "main", changed - 10 * SEC);
    assert_eq!(main.len(), 1, "main {main:?}: one interval");
    let (_, end) = main[0];
    assert!(
        end >= changed - SEC && end <= changed + 4 * SEC,
        "main {main:?}: stopped soon after the change at {changed}"
    );
    let r = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={}&end_us={end}",
            end - 2 * SEC
        ),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(!r.bytes.is_empty());
    assert!(r.header("X-End-Us").unwrap().parse::<i64>().unwrap() >= end - SEC);
    still_live(&s, &owner, &track, "the change, at the end");
}

/// Pre-roll and post-roll edits during an open incident, on the analysed stream: one session, the track and incident
/// go on, and the stream keeps recording the incident.
#[test]
fn j28_roll_edits_keep_the_session_and_the_incident() {
    let cam = Fakecam::start(&[]);
    let (s, owner, track, incident) = watched(&cam, incident_settings());
    let start_us = open_start(&s, &owner, &incident);
    let before = plays(&cam);
    edit_main(
        &s,
        &owner,
        json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":8*SEC},{"key":"post_roll_us","value":5*SEC}]),
    );
    still_live(&s, &owner, &track, "a longer pre-roll and post-roll");
    edit_main(
        &s,
        &owner,
        json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":SEC},{"key":"post_roll_us","value":SEC}]),
    );
    let changed = now_us();
    still_live(&s, &owner, &track, "a shorter pre-roll and post-roll");
    still_open(&s, &owner, &incident, "the roll edits");
    sleep_until(changed + 4 * SEC);
    let now = now_us();
    assert_eq!(plays(&cam), before, "no new session");
    let main = stream_coverage(&s, &owner, CAMERA_A, "main", start_us - 10 * SEC);
    assert_eq!(main.len(), 1, "main {main:?}: one interval, no gap");
    assert!(
        main[0].0 <= start_us && main[0].1 >= now - 2 * SEC,
        "main {main:?}: the open incident from {start_us}, still recording at {now}"
    );
}

/// Two edits in quick succession, the mode to incidents and then the pre-roll to 6 s: one session, and the stream
/// ends in the second's state: its continuous recording stopped after the change, and the next incident records from
/// its range start, 6 s before the activity.
#[test]
fn j28_two_quick_edits_end_in_the_state_of_the_second() {
    let cam = Fakecam::start(&[]);
    let (s, owner, _, incident) = watched(&cam, continuous());
    // No walker: the open incident ends first, while the stream is still continuous.
    script(&s, &[]);
    wait(60, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == incident.as_str() && !i["end_us"].is_null())
    });
    let before = plays(&cam);
    let changed = now_us();
    edit_main(&s, &owner, incident_settings());
    edit_main(
        &s,
        &owner,
        json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":6*SEC},{"key":"post_roll_us","value":3*SEC}]),
    );
    // The ring fills: 6 s of pre-roll and the 10 s it keeps beyond it.
    sleep_until(changed + 18 * SEC);
    let t0 = now_us();
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    let next = ended_after(&s, &owner, CAMERA_A, t0 - SEC);
    let (start_us, end_us) = (
        next["start_us"].as_i64().unwrap(),
        next["end_us"].as_i64().unwrap(),
    );
    assert_eq!(
        next["activity_start_us"].as_i64().unwrap() - start_us,
        6 * SEC,
        "the second edit's pre-roll"
    );
    sleep_until(end_us + 6 * SEC);
    assert_eq!(plays(&cam), before, "no new session");
    let main = stream_coverage(&s, &owner, CAMERA_A, "main", changed - 10 * SEC);
    assert_eq!(
        main.len(),
        2,
        "main {main:?}: the continuous run, then the incident"
    );
    assert!(
        main[0].1 <= changed + 4 * SEC,
        "main {main:?}: continuous stopped soon after the change at {changed}"
    );
    assert!(
        main[1].0 <= start_us && main[1].1 >= end_us - SEC / 4 && main[1].1 <= end_us + 4 * SEC,
        "main {main:?}: the incident {start_us} to {end_us}"
    );
}

/// A connection change still builds the streams again, as it did before recording edits applied in place, one session
/// for each lane built. The camera's login is kept under a fingerprint of both streams' addresses (`sw-control`'s
/// `login_fingerprint`), so a change of either address, or turning a stream off or on, builds every lane of the camera
/// again: the main stream's address changed (both lanes, two sessions), the sub stream turned off (the main lane, one)
/// and on again (both, two).
#[test]
fn j28_a_connection_change_still_rebuilds_the_streams() {
    let cam = Fakecam::start(&[]);
    let (s, owner, _, _) = watched(&cam, continuous());
    let path = format!("/v0/cameras/{CAMERA_A}");
    let edit = |change: &dyn Fn(&mut Value)| {
        let mut camera = get(&s, &owner, &path)["value"].clone();
        camera.as_object_mut().unwrap().remove("state");
        change(&mut camera);
        put_versioned(&s, &owner, &path, &camera);
    };
    // Waits for `count` sessions in all, then checks no more come.
    let settled = |count: usize, what: &str| {
        wait(20, what, || (plays(&cam) >= count).then_some(()));
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(plays(&cam), count, "{what}");
    };
    let live = |stream: &str| {
        wait(20, "the stream live", || {
            (stream_health(&s, &owner, CAMERA_A, stream).1 == "live").then_some(())
        })
    };
    let before = plays(&cam);
    let main = get(&s, &owner, &path)["value"]["endpoints"]["main"]
        .as_str()
        .unwrap()
        .to_owned();
    edit(&|c| c["endpoints"]["main"] = json!(format!("{main}&stream=0")));
    settled(
        before + 2,
        "the main address changed: both lanes built again",
    );
    live("main");
    let sub = get(&s, &owner, &path)["value"]["endpoints"]["sub"].clone();
    edit(&|c| c["endpoints"]["sub"] = Value::Null);
    settled(before + 3, "the sub stream off: the main lane built again");
    edit(&|c| c["endpoints"]["sub"] = sub.clone());
    settled(before + 5, "the sub stream on: both lanes built again");
    live("main");
    live("sub");
}

/// Main stream settings in `mode` with a 2 s pre-roll and an 8 s post-roll, so an incident stays open 8 s after its
/// activity ends (the merge gap follows the post-roll).
fn long_post(mode: &str) -> Value {
    json!([{"key":"mode","value":mode},{"key":"pre_roll_us","value":2*SEC},{"key":"post_roll_us","value":8*SEC}])
}

/// The incident's ended range, once it has ended, and the main stream's recorded intervals once its recording can
/// have stopped.
fn ended_and_recorded(
    s: &Service,
    owner: &str,
    incident: &str,
    from_us: i64,
) -> (i64, i64, Vec<(i64, i64)>) {
    let ended = wait(60, "the incident's end", || {
        incidents(s, owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == incident && !i["end_us"].is_null())
    });
    let (start_us, end_us) = (
        ended["start_us"].as_i64().unwrap(),
        ended["end_us"].as_i64().unwrap(),
    );
    sleep_until(end_us.max(now_us()) + 8 * SEC);
    let main = stream_coverage(s, owner, CAMERA_A, "main", from_us);
    (start_us, end_us, main)
}

/// A post-roll edit after an incident's activity ended, while it is open in its merge gap, after
/// the recording's end was decided with the old 8 s post-roll. Raised to 20 s or lowered to none, the incident's
/// `end_us` stays where the recording was told to stop, so the advertised range is what was recorded: before, a
/// raise advertised 12 s the server never recorded, and a lowering advertised 8 s less than it recorded.
#[test]
fn review140_item4_a_post_roll_edit_after_the_end_was_decided_keeps_the_incident_inside_its_recording()
 {
    for post in [20 * SEC, 0] {
        let cam = Fakecam::start(&[]);
        let (s, owner, _track, incident) = watched(&cam, long_post("incidents"));
        let start_us = open_start(&s, &owner, &incident);
        script(&s, &[]);
        let left = now_us();
        // The track stops counting as active 2 s after its last sample, and the recording's end is decided then.
        sleep_until(left + 5 * SEC);
        still_open(&s, &owner, &incident, "the walker left");
        edit_main(
            &s,
            &owner,
            json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":2*SEC},{"key":"post_roll_us","value":post}]),
        );
        let (_, end_us, main) = ended_and_recorded(&s, &owner, &incident, start_us - 10 * SEC);
        assert_eq!(main.len(), 1, "post-roll {post}: main {main:?}");
        assert!(
            main[0].0 <= start_us,
            "post-roll {post}: main {main:?} starts after the incident's start {start_us}"
        );
        assert!(
            main[0].1 >= end_us - SEC / 4 && main[0].1 <= end_us + 4 * SEC,
            "post-roll {post}: main {main:?}, the incident's end {end_us}"
        );
        assert!(
            end_us >= left + 4 * SEC,
            "post-roll {post}: the end {end_us} kept the 8 s post-roll (the walker left at {left})"
        );
    }
}

/// The main stream enters incident mode after an incident's activity ended and before it closed
/// (its 8 s post-roll still running). From continuous, the recording goes on to the incident's end instead of
/// stopping at the next key; from off, it records from the change to the incident's end.
#[test]
fn review140_item3_entering_incident_mode_during_the_post_roll_records_to_the_incidents_end() {
    for from in ["continuous", "off"] {
        let cam = Fakecam::start(&[]);
        let (s, owner, _track, incident) = watched(&cam, long_post(from));
        let opened = now_us();
        script(&s, &[]);
        let left = now_us();
        sleep_until(left + 4 * SEC);
        still_open(&s, &owner, &incident, "the walker left");
        let changed = now_us();
        edit_main(&s, &owner, long_post("incidents"));
        let (_, end_us, main) = ended_and_recorded(&s, &owner, &incident, opened - 10 * SEC);
        assert!(
            end_us > changed + 2 * SEC,
            "{from}: the incident ended at {end_us}, too soon after the change at {changed}"
        );
        let last = *main
            .last()
            .unwrap_or_else(|| panic!("{from}: nothing recorded"));
        assert!(
            last.1 >= end_us - SEC / 4 && last.1 <= end_us + 4 * SEC,
            "{from}: main {main:?}, the incident's end {end_us}"
        );
        assert!(
            last.0 <= changed + SEC,
            "{from}: main {main:?} does not run from the change at {changed}"
        );
    }
}

/// The sub stream, off, moves to another footage location (its lane built again) while the
/// analysis thread holds off its passes, so no pass gives the new lane the camera's cue watch; it then enters incident
/// mode, and a whole cue window (an incident's activity, started and ended, its 20 s post-roll still ahead) goes by
/// before the passes resume. The engine gave the lane the watch when it built it, so the mode edit has a cursor and
/// the cue task made after the hold replays the window: the sub stream records the incident. Before, the lane had no
/// watch at the edit, and the task, counting from the watch as it found it after the hold, took the window for
/// history: the sub stream recorded nothing.
#[test]
fn review143_finding2_a_lane_built_while_analysis_is_held_still_records_a_window_it_missed() {
    const OTHER: &str = "11111111-0000-4000-8000-00000000002b";
    let cam = Fakecam::start(&[]);
    let hold_dir = tempfile::tempdir().unwrap();
    let hold = hold_dir.path().join("hold");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_HOLD", hold.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    let other = s.dir.path().join("footage-other");
    std::fs::create_dir(&other).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{OTHER}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Other","directory":other.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let main = json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":3*SEC},{"key":"post_roll_us","value":20*SEC}]);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        main,
        json!([{"key":"mode","value":"off"}]),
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
    wait(20, "both streams live", || {
        (stream_health(&s, &owner, CAMERA_A, "main").1 == "live"
            && stream_health(&s, &owner, CAMERA_A, "sub").1 == "live")
            .then_some(())
    });
    let edit_sub = |sub: Value| {
        let path = format!("/v0/cameras/{CAMERA_A}");
        let mut camera = get(&s, &owner, &path)["value"].clone();
        camera.as_object_mut().unwrap().remove("state");
        camera["settings"]["sub"] = sub;
        put_versioned(&s, &owner, &path, &camera);
    };
    // The analysis thread holds off its passes from here (it looks at the hold every 250 ms).
    std::fs::write(&hold, b"").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let before = plays(&cam);
    edit_sub(json!([{"key":"mode","value":"off"},{"key":"location_id","value":OTHER}]));
    wait(30, "the sub stream's lane built again", || {
        (plays(&cam) > before && stream_health(&s, &owner, CAMERA_A, "sub").1 == "live")
            .then_some(())
    });
    edit_sub(json!([{"key":"mode","value":"incidents"},{"key":"location_id","value":OTHER}]));
    let edited = now_us();
    // The walk starts 4 s after the edit, so its 3 s pre-roll is in the sub stream's ring, which fills from the edit;
    // its activity ends 2 s after the walk's last sample, and the passes resume 5 s after that, with the window's
    // start 10 s back, inside the ring's 13 s.
    let from = edited + 4 * SEC;
    script(&s, &[walk(from, from + 2 * SEC)]);
    sleep_until(from + 7 * SEC);
    std::fs::remove_file(&hold).unwrap();
    let released = now_us();
    let ended = wait(60, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| !i["end_us"].is_null())
    });
    let (start_us, end_us) = (
        ended["start_us"].as_i64().unwrap(),
        ended["end_us"].as_i64().unwrap(),
    );
    assert!(
        end_us > released + 5 * SEC,
        "the incident's end {end_us} is not ahead of the release at {released}: its post-roll"
    );
    sleep_until(end_us + 8 * SEC);
    let sub = stream_coverage(&s, &owner, CAMERA_A, "sub", edited - 10 * SEC);
    let first = *sub.first().expect("the sub stream recorded nothing");
    let last = *sub.last().unwrap();
    assert!(
        first.0 <= start_us + SEC && last.1 >= end_us - SEC / 4 && last.1 <= end_us + 4 * SEC,
        "sub {sub:?}, the incident ({start_us}, {end_us}), released at {released}"
    );
    s.stop();
}
