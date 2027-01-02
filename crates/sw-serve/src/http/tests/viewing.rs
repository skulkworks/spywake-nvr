//! `/viewing` and `/camera-order` over HTTP: who may read and change them, their
//! preconditions, and the capabilities.
use super::*;

const CAM_C: &str = "00000000-0000-4000-8000-00000000000c";

/// A viewer person with these grants and a device signed in for them: its bearer token.
pub(super) async fn viewer_device(h: &Harness, grants: Vec<PutGrant>) -> String {
    h.server
        .shared()
        .database(move |c| {
            let user = id(&fresh_id());
            let (code, _) = c.authorized(Credential::Owner, "unix", |a| {
                a.put_user(
                    &user,
                    Condition::Create,
                    PutUser {
                        email: None,
                        name: "viewer".into(),
                        role: ApiRole::Viewer,
                        grants,
                        can_switch_mode: None,
                        may_send_links: None,
                    },
                )?;
                let key = id(&fresh_id());
                a.pair(
                    &user,
                    Receipt {
                        key: &key,
                        method: "POST",
                        target: "/v0/pairings",
                        content_type: "application/json",
                        body: b"{}",
                    },
                )
            })?;
            let key = id(&fresh_id());
            let issued = c.redeem(
                Redeem {
                    code,
                    name: "viewer-device".into(),
                    delivery: Delivery::Bearer,
                },
                Receipt {
                    key: &key,
                    method: "POST",
                    target: "/v0/pairings/redeem",
                    content_type: "application/json",
                    body: b"{}",
                },
                "127.0.0.1",
            )?;
            Ok(issued.response.token.unwrap().expose().to_owned())
        })
        .await
        .unwrap()
}

fn grant(camera: &str) -> PutGrant {
    PutGrant {
        camera_id: id(camera),
        live: true,
        playback: true,
        sound: false,
        talk: false,
    }
}

const SEED: &str = r##"{"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","plain_motion_tiles":"off","not_moving_labels":"off","time_format":"24h","text_overlay_style":{"font":"system","weight":"regular","size_pct":3,"color":"#FFFFFF","opacity_pct":100,"edge":"shadow","background":"none"},"date_pattern":"yyyy-MM-dd","time_pattern":"HH:mm:ss","default_text_overlays":[{"enabled":true,"template":"{name}","anchor":"top_left","margin_pct":2},{"enabled":true,"template":"{time}","anchor":"top_right","margin_pct":2}]}"##;

#[tokio::test]
async fn viewing_seed_round_trip_and_preconditions() {
    let h = Harness::new().await;
    let read = h
        .send(Method::GET, "/v0/viewing", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(read.header("etag"), Some("\"1\""));
    assert_eq!(
        read.body["value"],
        serde_json::from_str::<Value>(SEED).unwrap()
    );
    let mut changed = json!({"not_moving":"hidden","labels":"class_confidence","tile_boxes":"never","plain_motion":"listed","plain_motion_tiles":"on","not_moving_labels":"on","time_format":"12h"});
    // No precondition: 428. A stale one: 412 with the current version.
    let missing = h.admin_put("/v0/viewing", &[], &changed).await;
    assert_eq!(
        (missing.status, missing.body["code"].as_str()),
        (428, Some("precondition_required"))
    );
    let put = h
        .admin_put("/v0/viewing", &[("if-match", "\"1\"")], &changed)
        .await;
    assert_eq!(put.status, 200, "{}", put.body);
    assert_eq!(put.header("x-resource-version"), Some("2"));
    for field in [
        "default_text_overlays",
        "text_overlay_style",
        "date_pattern",
        "time_pattern",
    ] {
        changed[field] = read.body["value"][field].clone();
    }
    assert_eq!(put.body["value"], changed);
    let stale = h
        .admin_put("/v0/viewing", &[("if-match", "\"1\"")], &changed)
        .await;
    assert_eq!(
        (
            stale.status,
            stale.body["code"].as_str(),
            &stale.body["current_version"]
        ),
        (412, Some("stale_version"), &json!(2))
    );
    let again = h
        .send(Method::GET, "/v0/viewing", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(
        (again.header("etag"), &again.body["value"]),
        (Some("\"2\""), &changed)
    );
    // Closed: an unknown field, a missing one or an unknown value is refused.
    for body in [
        json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","extra":1}),
        json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320"}),
        json!({"not_moving":"dim","labels":"class","tile_boxes":"from_320","plain_motion":"faint"}),
        json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","plain_motion_tiles":"bright"}),
        json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","not_moving_labels":"dim"}),
        json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","time_format":"12"}),
    ] {
        let refused = h
            .admin_put("/v0/viewing", &[("if-match", "\"2\"")], &body)
            .await;
        assert_eq!(refused.status, 400, "{body}");
    }
}

#[tokio::test]
async fn viewers_and_keys_read_viewing_and_get_403_on_put() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    let device = viewer_device(&h, vec![grant(CAM_A)]).await;
    let (_, key) = h.issue_viewer(vec![grant(CAM_A)]).await;
    let mut body: Value = serde_json::from_str(SEED).unwrap();
    body.as_object_mut()
        .unwrap()
        .remove("default_text_overlays");
    for token in [&device, &key] {
        let read = h
            .send(Method::GET, "/v0/viewing", Some(token), &[], None)
            .await;
        assert_eq!((read.status, &read.body["value"]), (200, &body));
        let head = h
            .send(Method::HEAD, "/v0/viewing", Some(token), &[], None)
            .await;
        assert_eq!((head.status, head.header("etag")), (200, Some("\"1\"")));
        for target in ["/v0/viewing", "/v0/camera-order"] {
            let body = if target == "/v0/viewing" {
                body.clone()
            } else {
                json!({"camera_ids":[CAM_A]})
            };
            let refused = h
                .send(
                    Method::PUT,
                    target,
                    Some(token),
                    &[("if-match", "\"1\"")],
                    Some(&body),
                )
                .await;
            assert_eq!(
                (refused.status, refused.body["code"].as_str()),
                (403, Some("forbidden")),
                "{target}"
            );
        }
    }
}

#[tokio::test]
async fn camera_order_answers_each_principal_its_own_cameras_and_put_is_canonical() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    h.add_camera(CAM_B, "B").await;
    h.add_camera(CAM_C, "C").await;
    let device = viewer_device(&h, vec![grant(CAM_A), grant(CAM_C)]).await;
    let (_, key) = h.issue_viewer(vec![grant(CAM_B)]).await;
    let admin = h
        .send(
            Method::GET,
            "/v0/camera-order",
            Some(&h.admin_token),
            &[],
            None,
        )
        .await;
    assert_eq!(admin.status, 200, "{}", admin.body);
    assert_eq!(
        admin.body["value"]["camera_ids"],
        json!([CAM_A, CAM_B, CAM_C])
    );
    let etag = admin.header("etag").unwrap().to_owned();
    assert_eq!(etag, format!("\"{}\"", admin.body["version"]));
    // No precondition, a stale one, and a weak one are refused.
    let order = json!({"camera_ids":[CAM_C, fresh_id(), CAM_C]});
    let missing = h.admin_put("/v0/camera-order", &[], &order).await;
    assert_eq!(missing.status, 428);
    for stale in ["\"1\"", &format!("W/{etag}")] {
        let refused = h
            .admin_put("/v0/camera-order", &[("if-match", stale)], &order)
            .await;
        assert_eq!(
            (refused.status, &refused.body["current_version"]),
            (412, &admin.body["version"]),
            "{stale}"
        );
    }
    // Unknown IDs and repeats are dropped and the cameras left out appended, in their current order.
    let put = h
        .admin_put("/v0/camera-order", &[("if-match", &etag)], &order)
        .await;
    assert_eq!(put.status, 200, "{}", put.body);
    assert_eq!(
        put.body["value"]["camera_ids"],
        json!([CAM_C, CAM_A, CAM_B])
    );
    assert_eq!(
        put.header("x-resource-version"),
        Some(put.body["version"].to_string().as_str())
    );
    // Each other principal reads only its own cameras, in that order.
    for (token, expected) in [(&device, json!([CAM_C, CAM_A])), (&key, json!([CAM_B]))] {
        let read = h
            .send(Method::GET, "/v0/camera-order", Some(token), &[], None)
            .await;
        assert_eq!(
            (read.status, &read.body["value"]["camera_ids"]),
            (200, &expected)
        );
        assert_eq!(read.body["id"], admin.body["id"]);
        assert_ne!(read.body["version"], put.body["version"]);
    }
    // A malformed body is refused.
    let refused = h
        .admin_put(
            "/v0/camera-order",
            &[("if-match", &format!("\"{}\"", put.body["version"]))],
            &json!({"camera_ids":[CAM_A],"extra":true}),
        )
        .await;
    assert_eq!(refused.status, 400);
}

#[tokio::test]
async fn info_advertises_viewing_and_camera_order() {
    let h = Harness::new().await;
    let info = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    let capabilities: Vec<&str> = info.body["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(capabilities.contains(&"viewing.v1") && capabilities.contains(&"camera.order"));
}

#[tokio::test]
async fn configuration_exports_schema_2() {
    let h = Harness::new().await;
    h.add_camera(CAM_B, "B").await;
    h.add_camera(CAM_A, "A").await;
    let export = h
        .send(
            Method::GET,
            "/v0/configuration?schema=2",
            Some(&h.admin_token),
            &[],
            None,
        )
        .await;
    assert_eq!(export.status, 200);
    // sw-serve doesn't read TOML itself: the document is checked as text (sw-control reads it back).
    let text = std::str::from_utf8(&export.raw_body).unwrap();
    assert!(text.contains("schema_version = 2"), "{text}");
    let (b, a) = (text.find(CAM_B).unwrap(), text.find(CAM_A).unwrap());
    let order = text.find("camera_order = [").unwrap();
    assert!(order < b && b < a, "B is first in the order: {text}");
    assert!(
        text.contains("[viewing]") && text.contains("tile_boxes = \"from_320\""),
        "{text}"
    );
}

#[tokio::test]
async fn text_overlays_are_seeded_for_a_granted_camera() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    let (_, key) = h.issue_viewer(vec![grant(CAM_A)]).await;
    let catalog = h
        .send(Method::GET, "/v0/catalog", Some(&key), &[], None)
        .await;
    assert_eq!(catalog.status, 200, "{}", catalog.body);
    let camera = &catalog.body["items"][0];
    assert_eq!(camera["id"], CAM_A);
    let rows = camera["value"]["text_overlays"]
        .as_array()
        .expect("the granted camera has default text overlays");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["template"], "{name}");
    assert_eq!(rows[1]["template"], "{time}");
}

#[tokio::test]
async fn text_format_writes_normalize_and_keep_omitted_fields() {
    let h = Harness::new().await;
    let mut body: Value = serde_json::from_str(SEED).unwrap();
    body["text_overlay_style"]["color"] = json!("#fFaabb");
    body["time_pattern"] = json!("HH:mm 'local'");
    let tag = [("if-match", "\"1\"")];
    let changed = h.admin_put("/v0/viewing", &tag, &body).await;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert_eq!(
        changed.body["value"]["text_overlay_style"]["color"],
        "#FFAABB"
    );
    let tag = [("if-match", "\"2\"")];
    let same = h.admin_put("/v0/viewing", &tag, &body).await;
    assert_eq!(
        (same.status, same.header("x-resource-version")),
        (200, Some("2"))
    );
    body["time_pattern"] = json!("YYYY");
    let refused = h.admin_put("/v0/viewing", &tag, &body).await;
    assert_eq!(
        (refused.status, &refused.body["field"]),
        (422, &json!("time_pattern"))
    );
    for key in ["text_overlay_style", "time_pattern", "date_pattern"] {
        body.as_object_mut().unwrap().remove(key);
    }
    body["plain_motion_tiles"] = json!("on");
    let older = h.admin_put("/v0/viewing", &tag, &body).await;
    assert_eq!(older.status, 200, "{}", older.body);
    assert_eq!(older.body["value"]["time_pattern"], "HH:mm 'local'");
    assert_eq!(
        older.body["value"]["text_overlay_style"]["color"],
        "#FFAABB"
    );
}

#[tokio::test]
async fn only_admins_can_change_camera_text_defaults_and_follow_choice() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    let token = viewer_device(&h, vec![grant(CAM_A)]).await;
    let mut body: Value = serde_json::from_str(SEED).unwrap();
    body["default_text_overlays"] = json!([]);
    let headers = [("if-match", "\"1\"")];
    let viewer = h
        .send(
            Method::PUT,
            "/v0/viewing",
            Some(&token),
            &headers,
            Some(&body),
        )
        .await;
    assert_eq!(viewer.status, 403, "{}", viewer.body);
    let admin = h.admin_put("/v0/viewing", &headers, &body).await;
    assert_eq!(admin.status, 200, "{}", admin.body);
    let catalog = h
        .send(Method::GET, "/v0/catalog", Some(&token), &[], None)
        .await;
    assert_eq!(
        catalog.body["items"][0]["value"]["text_overlays"],
        json!([])
    );

    let path = format!("/v0/cameras/{CAM_A}");
    let camera = h
        .send(Method::GET, &path, Some(&h.admin_token), &[], None)
        .await;
    let mut own = camera.body["value"].clone();
    own["text_overlays_follow_defaults"] = json!(false);
    own["text_overlays"] = serde_json::to_value(sw_api::default_text_overlays()).unwrap();
    let headers = [("if-match", camera.header("etag").unwrap())];
    let viewer = h
        .send(Method::PUT, &path, Some(&token), &headers, Some(&own))
        .await;
    assert_eq!(viewer.status, 403, "{}", viewer.body);
    let admin = h.admin_put(&path, &headers, &own).await;
    assert_eq!(admin.status, 200, "{}", admin.body);
    assert_eq!(admin.body["value"]["text_overlays_follow_defaults"], false);
    let catalog = h
        .send(Method::GET, "/v0/catalog", Some(&token), &[], None)
        .await;
    assert_eq!(
        catalog.body["items"][0]["value"]["text_overlays"],
        own["text_overlays"]
    );
}
