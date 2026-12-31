//! Viewing and the camera order against the running binary: a viewer's snapshot and event
//! socket carry Viewing and only its own part of the order, and a reorder among cameras it can't see sends it
//! nothing at all.
use super::Service;
use super::review1::{device_for, events, rename, timeout};
use serde_json::{Value, json};
use sw_api::{Change, Event, Resource, Snapshot};

const A: &str = "00000000-0000-4000-8000-00000000a001";
const B: &str = "00000000-0000-4000-8000-00000000a002";
const X: &str = "00000000-0000-4000-8000-00000000a003";
const Y: &str = "00000000-0000-4000-8000-00000000a004";

/// A camera enabled with no endpoints: nothing is ingested.
fn bare(s: &Service, owner: &str, id: &str, name: &str) {
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":name,"enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// PUT /camera-order with the whole order's current ETag, as an admin; answers the canonical order.
fn reorder(s: &Service, owner: &str, ids: &[&str]) -> Value {
    let current = s.request("GET", "/v0/camera-order", &[("Authorization", owner)], None);
    assert_eq!(current.status, 200, "{}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    let r = s.request(
        "PUT",
        "/v0/camera-order",
        &[("Authorization", owner), ("If-Match", &tag)],
        Some(&json!({"camera_ids": ids})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    r.json
}

/// The `camera_order` and `viewing` entries of a snapshot.
fn entries(snap: &Snapshot) -> (Option<(u64, Vec<String>)>, Option<Value>) {
    let mut order = None;
    let mut viewing = None;
    for e in &snap.items {
        match &e.resource {
            Resource::CameraOrder { data } => {
                assert!(order.is_none(), "one camera_order entry");
                order = Some((
                    u64::from(e.version),
                    data.camera_ids
                        .iter()
                        .map(|id| id.as_str().to_owned())
                        .collect(),
                ));
            }
            Resource::Viewing { data } => viewing = Some(serde_json::to_value(data).unwrap()),
            _ => {}
        }
    }
    (order, viewing)
}

/// Read what the socket sends until it is quiet for its timeout.
fn drain(w: &mut super::api::Ws) -> Vec<Event> {
    let mut out = vec![];
    while let Ok(message) = w.read() {
        if let Ok(event) = serde_json::from_str(message.to_text().unwrap()) {
            out.push(event);
        }
    }
    out
}

#[test]
fn a_viewer_mirror_carries_viewing_and_its_own_order_and_hears_nothing_of_a_concealed_reorder() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    for (id, name) in [(A, "A"), (B, "B"), (X, "X"), (Y, "Y")] {
        bare(&s, &owner, id, name);
    }
    let user = "11111111-0000-4000-8000-0000000000dd";
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[
            {"camera_id":A,"live":true,"playback":false},
            {"camera_id":B,"live":false,"playback":true}]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, user);
    reorder(&s, &owner, &[A, X, B, Y]);

    // The snapshot has Viewing and the viewer's part of the order, at the version GET answers.
    let (snap, path) = events(&s, &viewer);
    let (order, viewing) = entries(&snap);
    let read = s.request(
        "GET",
        "/v0/camera-order",
        &[("Authorization", &viewer)],
        None,
    );
    assert_eq!(read.json["value"]["camera_ids"], json!([A, B]));
    assert_eq!(
        order,
        Some((
            read.json["version"].as_u64().unwrap(),
            vec![A.to_owned(), B.to_owned()]
        ))
    );
    assert_eq!(
        viewing,
        Some(
            json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","plain_motion_tiles":"off","not_moving_labels":"off","time_format":"24h","text_overlay_style":{"font":"system","weight":"regular","size_pct":3,"color":"#FFFFFF","opacity_pct":100,"edge":"shadow","background":"none"},"date_pattern":"yyyy-MM-dd","time_pattern":"HH:mm:ss"})
        )
    );

    let mut w = s.socket(&path, &viewer, "sw.events.v0");
    timeout(&w, 2);
    drain(&mut w);
    // The admin moves only X and Y, the cameras this viewer can't see, renames one of them and adds another.
    reorder(&s, &owner, &[Y, A, X, B]);
    reorder(&s, &owner, &[A, B, X, Y]);
    rename(&s, &owner, X, "X renamed");
    bare(&s, &owner, "00000000-0000-4000-8000-00000000a005", "Z");
    let quiet = drain(&mut w);
    assert!(
        quiet.is_empty(),
        "the viewer was told about a change it can't see: {quiet:?}"
    );
    let again = s.request(
        "GET",
        "/v0/camera-order",
        &[("Authorization", &viewer)],
        None,
    );
    assert_eq!(again.json, read.json, "same item, same version");

    // A reorder of its own cameras sends the new projection, alone in its transaction.
    reorder(&s, &owner, &[X, B, Y, A]);
    let seen = drain(&mut w);
    let after = s.request(
        "GET",
        "/v0/camera-order",
        &[("Authorization", &viewer)],
        None,
    );
    assert_eq!(after.json["value"]["camera_ids"], json!([B, A]));
    let [Event::Transaction { changes, .. }] = seen.as_slice() else {
        panic!("one transaction: {seen:?}")
    };
    let [Change::Upsert { entry }] = changes.as_slice() else {
        panic!("one change: {changes:?}")
    };
    assert_eq!(json!(entry.version), after.json["version"]);
    assert!(
        matches!(&entry.resource, Resource::CameraOrder { data } if json!(data.camera_ids) == json!([B, A]))
    );

    // A Viewing change reaches the viewer too.
    let r = s.request(
        "PUT",
        "/v0/viewing",
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&json!({"not_moving":"shown","labels":"class","tile_boxes":"never","plain_motion":"listed"})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let seen = drain(&mut w);
    let text = serde_json::to_string(&seen).unwrap();
    assert!(
        text.contains("\"viewing\"") && text.contains("listed"),
        "{text}"
    );
}
