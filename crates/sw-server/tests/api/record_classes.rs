//! Which recognised things start a recording over HTTP: capability `analysis.record_classes`, the
//! `?fields=record_classes` opt-in, and a camera that records around events recording a walking person only once its
//! list has people, against the analysis test hook (fakecam's synthetic streams on loopback; its detector sees a
//! person).
use super::Service;
use super::analysis::{
    CAMERA_A, SEC, add_camera, analysed, analysis_state, coverage, incidents, now_us, script, wait,
    walk,
};
use super::setup::Fakecam;
use serde_json::{Value, json};

/// PUT `body` to `path` (which may carry a query) at the current ETag of the path without its query.
fn put(s: &Service, owner: &str, path: &str, body: &Value) -> super::api::Reply {
    let current = s.request(
        "GET",
        path.split('?').next().unwrap(),
        &[("Authorization", owner)],
        None,
    );
    let tag = current.header("ETag").unwrap_or_default().to_owned();
    s.request(
        "PUT",
        path,
        &[("Authorization", owner), ("If-Match", &tag)],
        Some(body),
    )
}

/// The defaults as a PUT /analysis body, with `record_classes` set.
fn defaults_with(s: &Service, owner: &str, record: Value) -> Value {
    let r = s.request("GET", "/v0/analysis", &[("Authorization", owner)], None);
    let mut value = r.json["value"].clone();
    value.as_object_mut().unwrap().remove("models");
    value["defaults"]["record_classes"] = record;
    value
}

#[test]
fn record_classes_is_advertised_and_written_only_with_the_opt_in() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let info = s.request("GET", "/v0/info", &[("Authorization", &owner)], None);
    assert!(
        info.json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "analysis.record_classes"),
        "{}",
        info.json
    );
    let r = s.request("GET", "/v0/analysis", &[("Authorization", &owner)], None);
    assert_eq!(r.json["value"]["defaults"]["record_classes"], Value::Null);

    // Without the opt-in an echoed value is ignored; with it, written, alone or beside `preview`.
    let r = put(
        &s,
        &owner,
        "/v0/analysis",
        &defaults_with(&s, &owner, json!([1])),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json["value"]["defaults"]["record_classes"], Value::Null);
    let r = put(
        &s,
        &owner,
        "/v0/analysis?fields=record_classes",
        &defaults_with(&s, &owner, json!([1, 302])),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json["value"]["defaults"]["record_classes"],
        json!([1, 302])
    );
    let r = put(
        &s,
        &owner,
        "/v0/analysis?fields=preview,record_classes",
        &defaults_with(&s, &owner, json!([])),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json["value"]["defaults"]["record_classes"], json!([]));
    // An unknown field to opt in to, and a code the class table doesn't have, are refused.
    let r = put(
        &s,
        &owner,
        "/v0/analysis?fields=record",
        &defaults_with(&s, &owner, json!([1])),
    );
    assert_eq!(r.status, 400, "{}", r.json);
    let r = put(
        &s,
        &owner,
        "/v0/analysis?fields=record_classes",
        &defaults_with(&s, &owner, json!([0])),
    );
    assert_eq!(r.status, 422, "{}", r.json);
}

#[test]
fn a_camera_records_a_walking_person_only_once_its_list_has_people() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let path = format!("/v0/cameras/{CAMERA_A}/analysis?fields=record_classes");
    let r = put(&s, &owner, &path, &json!({"record_classes": [2]}));
    assert_eq!(r.status, 200, "{}", r.json);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });

    // Vehicles only: the person's incident opens and closes as always, and nothing is recorded.
    let started = now_us();
    let t0 = started + SEC;
    script(&s, &[walk(t0, t0 + 4 * SEC)]);
    let first = wait(40, "the first incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| !i["end_us"].is_null())
    });
    let first_end = first["end_us"].as_i64().unwrap();
    wait(20, "past the first incident's end", || {
        (now_us() > first_end + 5 * SEC).then_some(())
    });
    assert_eq!(coverage(&s, &owner, CAMERA_A, started), vec![], "{first}");

    // People: the next walk is recorded from its pre-roll to its post-roll.
    let r = put(&s, &owner, &path, &json!({"record_classes": [1]}));
    assert_eq!(r.status, 200, "{}", r.json);
    let t1 = now_us() + 2 * SEC;
    script(&s, &[walk(t1, t1 + 4 * SEC)]);
    let second = wait(40, "the second incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] != first["id"] && !i["end_us"].is_null())
    });
    let (start_us, end_us) = (
        second["start_us"].as_i64().unwrap(),
        second["end_us"].as_i64().unwrap(),
    );
    let intervals = wait(20, "the recording to close", || {
        let c = coverage(&s, &owner, CAMERA_A, started);
        (c.last().is_some_and(|(_, end)| *end >= end_us - SEC) && now_us() > end_us + 5 * SEC)
            .then_some(c)
    });
    assert_eq!(intervals.len(), 1, "{intervals:?}");
    let (rec_start, rec_end) = intervals[0];
    assert!(
        rec_start <= start_us + SEC && rec_start >= start_us - 3 * SEC,
        "recording starts at {rec_start}, the incident at {start_us}"
    );
    assert!(
        rec_end >= end_us - SEC && rec_end <= end_us + 4 * SEC,
        "recording ends at {rec_end}, the incident at {end_us}"
    );
}
