//! The stills cadence and the stills space over HTTP: capability `analysis.preview`, the
//! `?fields=preview` opt-in on both analysis PUTs, what a PUT without it keeps, the effective view's versions, and
//! backup schema 2.
use super::Service;
use serde_json::{Value, json};

const CAMERA: &str = "00000000-0000-4000-8000-00000000b001";

fn get(s: &Service, owner: &str, path: &str) -> (Value, String) {
    let r = s.request("GET", path, &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{path}: {}", r.json);
    let tag = r.header("ETag").unwrap_or_default().to_owned();
    (r.json, tag)
}

/// PUT `body` to `path` (which may carry a query) at the current ETag of the path without its query.
fn put(s: &Service, owner: &str, path: &str, body: &Value) -> super::api::Reply {
    let (_, tag) = get(s, owner, path.split('?').next().unwrap());
    s.request(
        "PUT",
        path,
        &[("Authorization", owner), ("If-Match", &tag)],
        Some(body),
    )
}

/// The `/analysis` value as a PUT body, edited.
fn body(s: &Service, owner: &str, edit: impl FnOnce(&mut Value)) -> Value {
    let (item, _) = get(s, owner, "/v0/analysis");
    let mut value = item["value"].clone();
    value.as_object_mut().unwrap().remove("models");
    edit(&mut value);
    value
}

fn stills(s: &Service, owner: &str) -> (Value, Value, Value) {
    let (analysis, _) = get(s, owner, "/v0/analysis");
    let (own, _) = get(s, owner, &format!("/v0/cameras/{CAMERA}/analysis"));
    (
        analysis["value"]["preview_max_bytes"].clone(),
        analysis["value"]["defaults"]["preview_every_us"].clone(),
        own["value"]
            .get("preview_every_us")
            .cloned()
            .unwrap_or(Value::Null),
    )
}

#[test]
fn the_stills_fields_are_written_only_with_the_opt_in() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(
            &json!({"name":"Porch","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let (info, _) = get(&s, &owner, "/v0/info");
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("analysis.preview")),
        "{info}"
    );
    // A new server: every 10 s, 20 GB.
    assert_eq!(
        stills(&s, &owner),
        (json!(20_000_000_000u64), json!(10_000_000), Value::Null)
    );

    // With the opt-in: written.
    let opted = body(&s, &owner, |b| {
        b["preview_max_bytes"] = json!(5_000_000_000u64);
        b["defaults"]["preview_every_us"] = json!(30_000_000);
    });
    let r = put(&s, &owner, "/v0/analysis?fields=preview", &opted);
    assert_eq!(r.status, 200, "{}", r.json);
    let path = format!("/v0/cameras/{CAMERA}/analysis");
    let r = put(
        &s,
        &owner,
        &format!("{path}?fields=preview"),
        &json!({"preview_every_us": 5_000_000, "schedule": "gate"}),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let set = (json!(5_000_000_000u64), json!(30_000_000), json!(5_000_000));
    assert_eq!(stills(&s, &owner), set);

    // Without it: echoed values are ignored and left-out ones kept, while the rest is written.
    let echoed = body(&s, &owner, |b| {
        b["preview_max_bytes"] = json!(9_000_000_000u64);
        b["defaults"]["preview_every_us"] = json!(60_000_000);
        b["defaults"]["motion_records"] = json!(true);
    });
    let r = put(&s, &owner, "/v0/analysis", &echoed);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json["value"]["defaults"]["motion_records"], true);
    let older = body(&s, &owner, |b| {
        b.as_object_mut().unwrap().remove("preview_max_bytes");
        b["defaults"]
            .as_object_mut()
            .unwrap()
            .remove("preview_every_us");
    });
    assert_eq!(put(&s, &owner, "/v0/analysis", &older).status, 200);
    let r = put(
        &s,
        &owner,
        &path,
        &json!({"preview_every_us": 60_000_000, "schedule": "always-10"}),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json["value"],
        json!({"preview_every_us": 5_000_000, "schedule": "always-10"})
    );
    assert_eq!(stills(&s, &owner), set);

    // The effective view: the cadence's source, and the versions of the items it came from.
    let (effective, _) = get(&s, &owner, &format!("{path}/effective"));
    assert_eq!(effective["values"]["preview_every_us"], 5_000_000);
    assert_eq!(effective["sources"]["preview_every_us"], "camera");
    let (analysis, _) = get(&s, &owner, "/v0/analysis");
    let (own, _) = get(&s, &owner, &path);
    assert_eq!(effective["analysis_version"], analysis["version"]);
    assert_eq!(effective["camera_analysis_version"], own["version"]);

    // Opted, a camera's PUT is its whole override set: leaving the cadence out clears it.
    let r = put(
        &s,
        &owner,
        &format!("{path}?fields=preview"),
        &json!({"schedule": "always-10"}),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json["value"], json!({"schedule": "always-10"}));
    let (effective, _) = get(&s, &owner, &format!("{path}/effective"));
    assert_eq!(effective["values"]["preview_every_us"], 30_000_000);
    assert_eq!(effective["sources"]["preview_every_us"], "server");

    // Refusals: another fields value, an opted /analysis without the cap, a cadence or cap out of range.
    let r = put(&s, &owner, "/v0/analysis?fields=stills", &opted);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (400, Some("malformed"))
    );
    let without_cap = body(&s, &owner, |b| {
        b.as_object_mut().unwrap().remove("preview_max_bytes");
    });
    let r = put(&s, &owner, "/v0/analysis?fields=preview", &without_cap);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (400, Some("malformed"))
    );
    assert_eq!(r.json["field"], "preview_max_bytes", "{}", r.json);
    // A null cap is no number: refused as a missing one, and nothing changes.
    let (before, before_tag) = get(&s, &owner, "/v0/analysis");
    let null_cap = body(&s, &owner, |b| b["preview_max_bytes"] = Value::Null);
    let r = put(&s, &owner, "/v0/analysis?fields=preview", &null_cap);
    assert_eq!(
        (r.status, r.json["code"].as_str(), r.json["field"].as_str()),
        (400, Some("malformed"), Some("preview_max_bytes")),
        "{}",
        r.json
    );
    assert_eq!(get(&s, &owner, "/v0/analysis"), (before, before_tag));
    let r = put(
        &s,
        &owner,
        &format!("{path}?fields=preview"),
        &json!({"preview_every_us": 7_000_000}),
    );
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (422, Some("invalid_value"))
    );
    let small = body(&s, &owner, |b| b["preview_max_bytes"] = json!(999_999_999));
    let r = put(&s, &owner, "/v0/analysis?fields=preview", &small);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (422, Some("invalid_value"))
    );

    // Backup schema 2 carries them; schema 0 doesn't.
    let r = s.request_text(
        "GET",
        "/v0/configuration?schema=2",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200);
    let text = String::from_utf8(r.bytes).unwrap();
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(
        table["analysis"]["preview_max_bytes"].as_integer(),
        Some(5_000_000_000)
    );
    assert_eq!(
        table["analysis"]["defaults"]["preview_every_us"].as_integer(),
        Some(30_000_000)
    );
    let r = s.request_text(
        "GET",
        "/v0/configuration",
        &[("Authorization", &owner)],
        None,
    );
    assert!(!String::from_utf8(r.bytes).unwrap().contains("preview_"));
}
