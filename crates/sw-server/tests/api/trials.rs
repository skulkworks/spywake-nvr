//! Trying a change on a day that has been, over the whole server: who may ask, what is answered, and that none of it is
//! anywhere else: not in the events, not in the mirror, not at a receiver.
use super::Service;
use super::analysis::{CAMERA_A, SEC, analysed, get, now_us};
use super::notify::{Receiver, create};
use super::playback::write_sized;
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use serde_json::{Value, json};
use sw_analysis_store::{
    AnalysisStore, IncidentRow, NewRun, RunKind, SampleRow, TrackRow, WriteOp,
};
use sw_media::StreamKind;
use uuid::Uuid;

const HOOK: &str = "00000000-0000-4000-8000-0000000000e1";

fn today() -> Date {
    TimeZone::system()
        .to_datetime(Timestamp::from_microsecond(now_us()).unwrap())
        .date()
}

/// Stores a person who walked across the picture at noon yesterday, as the server would have, with higher confidences in
/// force than are saved now. Gives the day and the event.
fn a_walk_yesterday(s: &mut Service) -> (String, Uuid) {
    let day = today().yesterday().unwrap();
    let noon = TimeZone::system()
        .to_timestamp(day.at(12, 0, 0, 0))
        .unwrap()
        .as_microsecond();
    s.stop();
    let mut store = AnalysisStore::open(
        &s.dir.path().join("analysis.sqlite"),
        &s.dir.path().join("analysis"),
    )
    .unwrap();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "m@1".into(),
            model_sha256: "0".repeat(64),
            compute: "ane".into(),
            label: None,
            started_us: noon,
        })
        .unwrap()
        .id;
    let last = noon + 10 * SEC;
    let track = TrackRow {
        uuid: Uuid::new_v4(),
        run,
        camera: CAMERA_A.into(),
        class: 1,
        start_us: noon,
        last_us: last,
        end_us: None,
        end_reason: None,
        confirmed_us: Some(noon),
        moved_us: Some(noon + SEC),
        counted_us: Some(noon + SEC),
        stationary_since_us: None,
        max_confidence: 52_000,
        samples: 0,
    };
    let samples = (0..=10u16)
        .map(|n| SampleRow {
            at_us: noon + i64::from(n) * SEC,
            x: 6_500 + n * 4_000,
            y: 26_000,
            w: 6_500,
            h: 16_000,
            confidence: 52_000,
            measured: true,
            still: false,
        })
        .collect();
    let event = IncidentRow {
        uuid: Uuid::new_v4(),
        run,
        camera: CAMERA_A.into(),
        kind: "object".into(),
        start_us: noon - 5 * SEC,
        end_us: Some(last + 10 * SEC),
        activity_start_us: noon,
        activity_end_us: last,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: Some(true),
        camera_kind: None,
        topic: None,
        end_reason: Some("ended".into()),
        tracks: vec![track.uuid],
        classes: vec![(1, 1)],
        zones: vec![],
        region: None,
        with_person: None,
    };
    let id = event.uuid;
    // Half a minute later something only moved.
    let moved = IncidentRow {
        uuid: Uuid::new_v4(),
        kind: "motion".into(),
        start_us: noon + 35 * SEC,
        end_us: Some(noon + 45 * SEC),
        activity_start_us: noon + 35 * SEC,
        activity_end_us: noon + 45 * SEC,
        tracks: vec![],
        classes: vec![],
        ..event.clone()
    };
    let ended = TrackRow {
        end_us: Some(last),
        end_reason: Some("lost".into()),
        ..track.clone()
    };
    store
        .apply(vec![
            WriteOp::CameraSettings {
                camera: CAMERA_A.into(),
                run,
                from_us: noon - SEC,
                settings: json!({"detection":true,"source":"sub","detail_tiles":0,"schedule":"always-10","min_confidence":0.3,"strong_confidence":0.6,"duplicate_iou":0.5,"duplicate_contained":0.9,"pre_roll_us":5*SEC,"post_roll_us":10*SEC,"zones":[],"masks":[]}).to_string(),
            },
            WriteOp::Track(track.clone()),
            WriteOp::Samples {
                track: track.uuid,
                samples,
            },
            WriteOp::Track(ended),
            WriteOp::Incident(event),
            WriteOp::Incident(moved),
        ])
        .unwrap();
    drop(store);
    s.restart(true);
    (day.to_string(), id)
}

fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Value {
    json!([{"x":x0,"y":y0},{"x":x1,"y":y0},{"x":x1,"y":y1},{"x":x0,"y":y1}])
}

fn rule(channel: &str) -> Value {
    json!({"name":"Walk","enabled":true,"channel_ids":[channel],"send_end":true,"cameras":[CAMERA_A],"classes":[],"zones":[],"kinds":["object"],"cooldown_us":0})
}

#[test]
fn a_trial_is_for_administrators_and_nothing_of_it_is_anywhere_else() {
    let hook = Receiver::start(200);
    let (mut s, owner) = analysed();
    let camera = json!({"name":"Gate","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let path = format!("/v0/cameras/{CAMERA_A}");
    assert_eq!(create(&s, &owner, &path, &camera).status, 201);
    let channel =
        json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}});
    let path = format!("/v0/notification-channels/{HOOK}");
    assert_eq!(create(&s, &owner, &path, &channel).status, 201);
    // A saved rule that is on, which the event of a trial must not wake.
    let path = "/v0/notification-rules/00000000-0000-4000-8000-0000000000f1";
    let r = create(&s, &owner, path, &rule(HOOK));
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = "11111111-0000-4000-8000-000000000099";
    let user = json!({"name":"Read only","role":"viewer","grants":[]});
    assert_eq!(
        create(&s, &owner, &format!("/v0/users/{viewer}"), &user).status,
        201
    );
    let key = s.key();
    let headers = [("Authorization", &*owner), ("Idempotency-Key", &*key)];
    let issued = json!({"user_id":viewer,"name":"integration","grants":[]});
    let r = s.request("POST", "/v0/keys", &headers, Some(&issued));
    let viewer = format!("Bearer {}", r.json["token"].as_str().unwrap());

    let (day, event) = a_walk_yesterday(&mut s);
    let events = get(&s, &owner, "/v0/incidents?kinds=object");
    assert_eq!(events["items"].as_array().unwrap().len(), 1);
    let revision = get(&s, &owner, "/v0/snapshot")["revision"].clone();
    let info = get(&s, &owner, "/v0/info");
    let capabilities = info["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("analysis.trials.v1")));

    let mut ask = |auth: &str, day: &str, change: Value| {
        let key = s.key();
        let headers = [("Authorization", auth), ("Idempotency-Key", &*key)];
        let body = json!({"day":day,"change":change});
        s.request("POST", "/v0/trials", &headers, Some(&body))
    };
    let area = |polygon: Value| json!({"camera_id":CAMERA_A,"name":"","polygon":polygon});
    let everywhere = square(0.0, 0.0, 1.0, 1.0);
    let zone = json!({"zone":{"id":null,"value":area(everywhere.clone())}});
    assert_eq!(ask(&viewer, &day, zone.clone()).status, 403);
    let today = today().to_string();
    assert_eq!(ask(&owner, &today, zone.clone()).status, 422);

    let zone = ask(&owner, &day, zone);
    assert_eq!(zone.status, 200, "{}", zone.json);
    let t = &zone.json;
    assert_eq!(
        (&t["before"], &t["after"], &t["new"]),
        (&json!(null), &json!(1), &json!(1))
    );
    assert_eq!(t["dots"][0]["held"], true);

    let mut mask = area(everywhere);
    mask["applies_to"] = json!("motion_and_detection");
    let mask = ask(&owner, &day, json!({"mask":{"id":null,"value":mask}}));
    assert_eq!(mask.status, 200, "{}", mask.json);
    assert_eq!(
        (&mask.json["before"], &mask.json["goes"]),
        (&json!(1), &json!(1))
    );

    let alerts = ask(&owner, &day, json!({"rule":{"id":null,"value":rule(HOOK)}}));
    assert_eq!(alerts.status, 200, "{}", alerts.json);
    assert_eq!(
        (&alerts.json["counted"], &alerts.json["after"]),
        (&json!("alerts"), &json!(1))
    );

    // What a lower confidence would have found isn't in what was kept.
    let lower = json!({"confidence":{"camera_id":CAMERA_A,"min_confidence":0.11}});
    let lower = ask(&owner, &day, lower);
    assert_eq!(lower.status, 422);
    assert_eq!(lower.json["reason"], "needs_video");

    let trial = format!("/v0/trials/{}", zone.json["id"].as_str().unwrap());
    assert_eq!(get(&s, &owner, &trial), zone.json);
    let tried = get(&s, &owner, &format!("{trial}/events?verdict=new"));
    assert_eq!(tried["items"][0]["incident"]["id"], event.to_string());
    assert_eq!(tried["next"], json!(null));
    for path in [trial.clone(), format!("{trial}/events")] {
        let r = s.request("GET", &path, &[("Authorization", &viewer)], None);
        assert_eq!(r.status, 403, "{path}");
    }
    let unknown = format!("/v0/trials/{}", Uuid::new_v4());
    let r = s.request("GET", &unknown, &[("Authorization", &owner)], None);
    assert_eq!((r.status, &r.json["code"]), (410, &json!("expired")));

    // Nothing else has changed: the events, the mirror and its journal, what was sent, and the receiver.
    assert_eq!(get(&s, &owner, "/v0/incidents?kinds=object"), events);
    assert_eq!(get(&s, &owner, "/v0/snapshot")["revision"], revision);
    let sent = get(&s, &owner, "/v0/notification-deliveries?limit=500");
    assert_eq!(sent["items"], json!([]));
    assert_eq!(hook.got().len(), 0);
}

/// A mask left as it is or made smaller takes nothing away, though it may open something; and a confidence between what
/// is saved now and what was in force that day can't be told, higher than the saved one or not.
#[test]
fn what_takes_nothing_away_or_cannot_be_told_is_said_to_be_so() {
    let (mut s, owner) = analysed();
    let camera = json!({"name":"Gate","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let path = format!("/v0/cameras/{CAMERA_A}");
    assert_eq!(create(&s, &owner, &path, &camera).status, 201);
    // All of the walk but its last two sightings, which are just enough for an event.
    let id = "00000000-0000-4000-8000-0000000000d1";
    let mask = |to: f64| json!({"camera_id":CAMERA_A,"name":"Most","polygon":square(0.0, 0.0, to, 1.0),"applies_to":"motion_and_detection"});
    let r = create(&s, &owner, &format!("/v0/masks/{id}"), &mask(0.67));
    assert_eq!(r.status, 201, "{}", r.json);
    let (day, _) = a_walk_yesterday(&mut s);
    let mut ask = |change: Value| {
        let key = s.key();
        let headers = [("Authorization", &*owner), ("Idempotency-Key", &*key)];
        let body = json!({"day":day,"change":change});
        s.request("POST", "/v0/trials", &headers, Some(&body))
    };
    for (to, uncovered) in [(0.67, false), (0.3, true)] {
        let r = ask(json!({"mask":{"id":id,"value":mask(to)}}));
        assert_eq!(r.status, 200, "{}", r.json);
        let t = &r.json;
        assert_eq!(
            (&t["before"], &t["stays"], &t["unsure"], &t["uncovered"]),
            (&json!(1), &json!(1), &json!(0), &json!(uncovered)),
            "{to}"
        );
        assert_eq!(t["stays_unsure"], false, "{to}");
    }

    let mut confidence =
        |min: f64| ask(json!({"confidence":{"camera_id":CAMERA_A,"min_confidence":min}}));
    let between = confidence(0.25);
    assert_eq!(between.status, 422, "{}", between.json);
    assert_eq!(between.json["reason"], "needs_video");
    assert_eq!(confidence(0.32).status, 200);
}

/// A lower confidence is answered by the day's video: what it finds with everything as saved and with the change, what is
/// only found now with its picture, and how much of the day there was to look at. The server's events stay as they are.
#[test]
fn the_days_video_answers_for_a_lower_confidence() {
    let (mut s, owner) = analysed();
    let camera = json!({"name":"Gate","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let path = format!("/v0/cameras/{CAMERA_A}");
    assert_eq!(create(&s, &owner, &path, &camera).status, 201);
    let (day, event) = a_walk_yesterday(&mut s);
    let events = get(&s, &owner, "/v0/incidents?kinds=object");
    let noon = events["items"][0]["activity_start_us"].as_i64().unwrap();
    let change =
        json!({"confidence":{"camera_id":CAMERA_A,"min_confidence":0.12,"strong_confidence":0.15}});
    let ask = |s: &mut Service, video: bool| {
        let key = s.key();
        let headers = [("Authorization", &*owner), ("Idempotency-Key", &*key)];
        let body = json!({"day":day,"change":change,"video":video});
        s.request("POST", "/v0/trials", &headers, Some(&body))
    };
    assert_eq!(ask(&mut s, false).json["reason"], "needs_video");
    assert_eq!(ask(&mut s, true).json["reason"], "no_video");

    // The walk again, and somebody faint half a minute later whom nobody noticed.
    s.stop();
    let pictures: Vec<_> = (0..450u64)
        .map(|n| (n, n as i64 * SEC / 5, n % 5 == 0))
        .collect();
    let data = s.dir.path();
    let (footage, index) = (data.join("footage"), data.join("index.db"));
    let from = noon - 25 * SEC;
    write_sized(
        &footage,
        &index,
        from,
        &pictures,
        StreamKind::Sub,
        &[CAMERA_A],
        1,
    );
    let walk = |at: i64, confidence: f64| json!({"from_us":noon + at * SEC,"to_us":noon + (at + 10) * SEC,"from":[0.1,0.4,0.1,0.25],"to":[0.7,0.4,0.1,0.25],"confidence":confidence});
    std::fs::write(
        data.join("test-analysis.json"),
        json!([walk(0, 0.9), walk(35, 0.17)]).to_string(),
    )
    .unwrap();
    s.restart(true);

    let asked = ask(&mut s, true);
    assert_eq!(asked.status, 200, "{}", asked.json);
    let trial = format!("/v0/trials/{}", asked.json["id"].as_str().unwrap());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(40);
    let done = loop {
        let t = get(&s, &owner, &trial);
        let state = t["check"]["state"].as_str().unwrap();
        if state == "finished" || state == "failed" || std::time::Instant::now() > until {
            break t;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(done["check"]["state"], "finished", "{done}");
    assert_eq!(
        ["before", "after", "stays", "goes", "new"].map(|k| done[k].as_i64()),
        [1, 2, 1, 0, 1].map(Some),
        "{done}"
    );
    let kept = done["check"]["kept_us"].as_i64().unwrap();
    assert!((88 * SEC..=91 * SEC).contains(&kept), "{done}");
    let listed = |verdict: &str| {
        let path = format!("{trial}/events?verdict={verdict}");
        get(&s, &owner, &path)["items"][0].clone()
    };
    assert_eq!(listed("stays")["incident"]["id"], event.to_string());
    let new = listed("new");
    assert_eq!(new["incident"], json!(null));
    let picture = format!("{trial}/pictures/{}", new["picture"].as_str().unwrap());
    let r = s.request("GET", &picture, &[("Authorization", &owner)], None);
    assert_eq!((r.status, &r.bytes[..4]), (200, &b"RIFF"[..]));
    // Asked again it is the same one, and forgotten it is gone. Nothing of it is among the events.
    let again = ask(&mut s, true);
    assert_eq!(again.json["id"], asked.json["id"]);
    assert_eq!(get(&s, &owner, "/v0/incidents?kinds=object"), events);
    let key = s.key();
    let headers = [("Authorization", &*owner), ("Idempotency-Key", &*key)];
    assert_eq!(s.request("DELETE", &trial, &headers, None).status, 204);
    let r = s.request("GET", &trial, &[("Authorization", &owner)], None);
    assert_eq!(r.status, 410);
}

/// Stops the server and gives it two and a half minutes of video from 25 s before `noon`, in which its detector sees a
/// walk of ten seconds at each of `walks`, in seconds from noon.
fn video_of_walks(s: &mut Service, noon: i64, walks: &[i64]) {
    s.stop();
    let pictures: Vec<_> = (0..750u64)
        .map(|n| (n, n as i64 * SEC / 5, n % 5 == 0))
        .collect();
    let data = s.dir.path();
    write_sized(
        &data.join("footage"),
        &data.join("index.db"),
        noon - 25 * SEC,
        &pictures,
        StreamKind::Sub,
        &[CAMERA_A],
        1,
    );
    let walk = |at: &i64| json!({"from_us":noon + at * SEC,"to_us":noon + (at + 10) * SEC,"from":[0.1,0.4,0.1,0.25],"to":[0.7,0.4,0.1,0.25],"confidence":0.9});
    let walks: Vec<_> = walks.iter().map(walk).collect();
    std::fs::write(data.join("test-analysis.json"), json!(walks).to_string()).unwrap();
}

/// While the pictures' disk is away, a look again that has something to store waits, says why, lets a check go first and
/// can be stopped. And one whose camera is removed half-way ends without counting what it found.
#[test]
fn a_look_again_with_its_disk_or_its_camera_gone() {
    let (mut s, owner) = analysed();
    let camera = json!({"name":"Gate","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let path = format!("/v0/cameras/{CAMERA_A}");
    assert_eq!(create(&s, &owner, &path, &camera).status, 201);
    let (day, _) = a_walk_yesterday(&mut s);
    let before = get(&s, &owner, "/v0/incidents?kinds=object");
    let noon = before["items"][0]["activity_start_us"].as_i64().unwrap();
    let data = s.dir.path().to_owned();
    video_of_walks(&mut s, noon, &[0, 60, 105]);
    s.restart(true);
    let send = |s: &mut Service, method: &str, path: &str, body: Option<Value>| {
        let key = s.key();
        let headers = [("Authorization", &*owner), ("Idempotency-Key", &*key)];
        let r = s.request(method, path, &headers, body.as_ref());
        assert!((200..300).contains(&r.status), "{path}: {}", r.json);
        r.json
    };
    let until = |s: &Service, path: &str, is: &dyn Fn(&Value) -> bool| {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let now = get(s, &owner, path);
            if is(&now) {
                return now;
            }
            assert!(std::time::Instant::now() < until, "{now}");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    };
    let path = |job: &Value, of: &str| format!("/v0/{of}/{}", job["id"].as_str().unwrap());
    let video = get(&s, &owner, "/v0/reruns/video")["days"][0].clone();
    let new =
        json!({"camera_ids":[CAMERA_A],"start_us":video["start_us"],"end_us":video["end_us"]});

    let marker = data.join("analysis/.sw-images");
    std::fs::rename(&marker, data.join("away")).unwrap();
    let look = send(&mut s, "POST", "/v0/reruns", Some(new.clone()));
    let look = path(&look, "reruns");
    until(&s, &look, &|now| {
        now["state"] == "waiting" && now["reason"] == "disk"
    });
    let lower =
        json!({"confidence":{"camera_id":CAMERA_A,"min_confidence":0.12,"strong_confidence":0.15}});
    let ask = json!({"day":day,"change":lower,"video":true});
    let check = send(&mut s, "POST", "/v0/trials", Some(ask));
    until(&s, &path(&check, "trials"), &|now| {
        now["check"]["state"] == "finished"
    });
    let stopped = send(&mut s, "POST", &format!("{look}/stop"), None);
    assert_eq!(
        (&stopped["state"], &stopped["added"]),
        (&json!("stopped"), &json!(0))
    );

    // The disk is back, and it is asked for again.
    std::fs::rename(data.join("away"), &marker).unwrap();
    std::fs::write(data.join("test-analysis-delay-ms"), "6").unwrap();
    let look = send(&mut s, "POST", "/v0/reruns", Some(new));
    let look = path(&look, "reruns");
    until(&s, &look, &|now| {
        now["done_us"].as_i64().unwrap() > 100 * SEC
    });
    super::removal::remove_camera_a(&mut s, &owner);
    std::fs::write(data.join("test-analysis-delay-ms"), "0").unwrap();
    let ended = until(&s, &look, &|now| now["state"] == "finished");
    assert_eq!(
        (&ended["added"], &ended["unread_days"]),
        (&json!(0), &json!(0))
    );
    assert_eq!(get(&s, &owner, &look)["state"], "finished");
}

/// A look again at kept video adds what wasn't there, says so on it, and tells nobody: no rule wakes, not after the server
/// was killed half-way either. It goes on from where it was, adds nothing twice, lets a check go first, and can be taken
/// away again.
#[test]
fn a_look_again_adds_what_was_missed_and_alerts_nobody() {
    let hook = Receiver::start(200);
    let (mut s, owner) = analysed();
    let camera = json!({"name":"Gate","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let path = format!("/v0/cameras/{CAMERA_A}");
    assert_eq!(create(&s, &owner, &path, &camera).status, 201);
    let channel =
        json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}});
    let path = format!("/v0/notification-channels/{HOOK}");
    assert_eq!(create(&s, &owner, &path, &channel).status, 201);
    let path = "/v0/notification-rules/00000000-0000-4000-8000-0000000000f1";
    assert_eq!(create(&s, &owner, path, &rule(HOOK)).status, 201);
    let (day, event) = a_walk_yesterday(&mut s);
    let before = get(&s, &owner, "/v0/incidents?kinds=object");
    let noon = before["items"][0]["activity_start_us"].as_i64().unwrap();
    // Two and a half minutes of video: the walk that is there, and two that nobody noticed.
    let data = s.dir.path().to_owned();
    video_of_walks(&mut s, noon, &[0, 60, 105]);
    std::fs::write(data.join("test-analysis-delay-ms"), "6").unwrap();
    s.restart(true);

    let send = |s: &mut Service, method: &str, path: &str, body: Option<Value>| {
        let key = s.key();
        let headers = [("Authorization", &*owner), ("Idempotency-Key", &*key)];
        s.request(method, path, &headers, body.as_ref())
    };
    let info = get(&s, &owner, "/v0/info");
    let capabilities = info["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("analysis.reruns.v1")));
    let path = format!("/v0/reruns/video?camera_id={CAMERA_A}");
    let video = get(&s, &owner, &path)["days"][0].clone();
    assert_eq!(video["day"], day);
    let (start_us, end_us) = (video["start_us"].clone(), video["end_us"].clone());
    let new = json!({"camera_ids":[CAMERA_A],"start_us":start_us,"end_us":end_us});
    let asked = send(&mut s, "POST", "/v0/reruns", Some(new.clone()));
    assert_eq!(asked.status, 202, "{}", asked.json);
    let same = send(&mut s, "POST", "/v0/reruns", Some(new.clone()));
    assert_eq!(same.json["id"], asked.json["id"]);
    let look = format!("/v0/reruns/{}", asked.json["id"].as_str().unwrap());
    let until = |s: &Service, what: &str, is: &dyn Fn(&Value) -> bool| {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let now = get(s, &owner, &look);
            if is(&now) {
                return now;
            }
            assert!(std::time::Instant::now() < until, "{what}: {now}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let done = |now: &Value| now["done_us"].as_i64().unwrap();
    until(&s, "past the first two", &|now| done(now) > 125 * SEC);
    let paused = send(&mut s, "PUT", &format!("{look}/paused"), Some(json!(true)));
    assert_eq!(paused.json["state"], "paused", "{}", paused.json);
    until(&s, "one added", &|now| now["added"] == 1);

    // Killed: it is still paused, and goes on from there. A check asked for meanwhile is answered first.
    s.restart(false);
    let now = get(&s, &owner, &look);
    assert_eq!(
        (&now["state"], &now["added"]),
        (&json!("paused"), &json!(1))
    );
    assert!(done(&now) > 90 * SEC && done(&now) < 230 * SEC, "{now}");
    send(&mut s, "PUT", &format!("{look}/paused"), Some(json!(false)));
    until(&s, "it goes on", &|n| done(n) > done(&now) + 5 * SEC);
    let lower =
        json!({"confidence":{"camera_id":CAMERA_A,"min_confidence":0.12,"strong_confidence":0.15}});
    std::fs::write(data.join("test-analysis-delay-ms"), "0").unwrap();
    let ask = json!({"day":day,"change":lower,"video":true});
    let check = send(&mut s, "POST", "/v0/trials", Some(ask));
    assert_eq!(check.status, 200, "{}", check.json);
    let trial = format!("/v0/trials/{}", check.json["id"].as_str().unwrap());
    let at = get(&s, &owner, &look);
    loop {
        let state = get(&s, &owner, &trial)["check"]["state"].clone();
        assert_ne!(state, "failed");
        if state == "finished" {
            break;
        }
        let now = get(&s, &owner, &look);
        assert!(done(&now) <= done(&at) + 5 * SEC, "{now}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Killed again while it runs, or done by now: either way there are two more events, once each.
    s.restart(false);
    let now = until(&s, "finished", &|now| now["state"] == "finished");
    assert_eq!((&now["added"], &now["unread_days"]), (&json!(2), &json!(0)));
    assert_eq!(done(&now), now["total_us"].as_i64().unwrap());
    let after = get(&s, &owner, "/v0/incidents?kinds=object");
    let events = after["items"].as_array().unwrap();
    assert_eq!(events.len(), 3, "{after}");
    let starts = events.iter().map(|e| e["activity_start_us"].as_i64());
    let starts: Vec<i64> = starts.map(|at| (at.unwrap() - noon) / SEC).collect();
    assert!((105..109).contains(&starts[0]) && (60..64).contains(&starts[1]));
    // The one that was there is as it was, but for the day's others beside it.
    assert_eq!(events[2], before["items"][0]);
    assert_eq!(events[2]["id"], event.to_string());
    for found in &events[..2] {
        assert!(found["found_later"]["at_us"].as_i64().unwrap() > noon);
        assert_eq!(found["found_later"]["model"], now["model"]);
        let picture = found["snapshot"]["id"].as_str().unwrap();
        let path = format!("/v0/snapshots/{picture}?width=640");
        let r = s.request("GET", &path, &[("Authorization", &owner)], None);
        assert_eq!((r.status, &r.bytes[..4]), (200, &b"RIFF"[..]));
    }

    // Once more it finds nothing new, and what the first added can be taken away.
    let again = send(&mut s, "POST", "/v0/reruns", Some(new));
    let second = format!("/v0/reruns/{}", again.json["id"].as_str().unwrap());
    let ended = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while get(&s, &owner, &second)["state"] != "finished" {
        assert!(std::time::Instant::now() < ended);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(get(&s, &owner, &second)["added"], 0);
    assert_eq!(get(&s, &owner, "/v0/incidents?kinds=object"), after);
    assert_eq!(send(&mut s, "DELETE", &look, None).status, 204);
    while s
        .request("GET", &look, &[("Authorization", &owner)], None)
        .status
        != 404
    {
        assert!(std::time::Instant::now() < ended);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(get(&s, &owner, "/v0/incidents?kinds=object"), before);

    // Nobody heard of any of it.
    let sent = get(&s, &owner, "/v0/notification-deliveries?limit=500");
    assert_eq!(sent["items"], json!([]));
    assert_eq!(hook.got().len(), 0);
}
