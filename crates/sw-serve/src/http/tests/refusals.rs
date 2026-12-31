//! A refused zone, mask or storage location says why, in `reason`, while its status and code stay as they were.
use super::*;

#[tokio::test]
async fn a_refused_zone_or_mask_answers_422_invalid_value_with_its_reason() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    let bowtie = json!([
        {"x": 0.0, "y": 0.0},
        {"x": 1.0, "y": 1.0},
        {"x": 1.0, "y": 0.0},
        {"x": 0.0, "y": 1.0}
    ]);
    let mut zone = zone_body(CAM_A, "Driveway");
    zone["polygon"] = bowtie.clone();
    let r = h
        .admin_put(
            &format!("/v0/zones/{}", fresh_id()),
            &[("If-None-Match", "*")],
            &zone,
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.header("x-error-code"), Some("invalid_value"));
    assert_eq!(r.body["code"], "invalid_value", "{}", r.body);
    assert_eq!(r.body["reason"], "crossing_edges", "{}", r.body);
    assert_eq!(r.body["field"], "polygon", "{}", r.body);
    let message = r.body["message"].as_str().unwrap();
    assert!(
        message.contains("point 1 to point 2") && message.contains("point 3 to point 4"),
        "{message}"
    );

    let mut mask = mask_body(CAM_A, "Tree", "motion");
    mask["name"] = json!("Tree\u{200B}");
    let r = h
        .admin_put(
            &format!("/v0/masks/{}", fresh_id()),
            &[("If-None-Match", "*")],
            &mask,
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["code"], "invalid_value");
    assert_eq!(r.body["reason"], "name_unprintable", "{}", r.body);
    assert_eq!(r.body["field"], "name");
}

#[tokio::test]
async fn a_refusal_without_a_reason_has_no_reason_field() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    // A camera's analysis override of the wrong type is refused by a check that has no reason.
    let r = h
        .admin_put(
            &format!("/v0/cameras/{CAM_A}/analysis"),
            &[("If-Match", "\"1\"")],
            &json!({"enabled": "yes"}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["code"], "invalid_value");
    assert!(r.body.get("reason").is_none(), "{}", r.body);
}

#[tokio::test]
async fn a_refused_storage_location_answers_422_invalid_value_with_its_reason() {
    let h = Harness::new().await;
    let drives = TempDir::new().unwrap();
    let base = drives.path().canonicalize().unwrap();
    let full = base.join("full");
    std::fs::create_dir(&full).unwrap();
    std::fs::write(full.join("holiday.mp4"), b"someone else's file").unwrap();
    for (directory, reason) in [
        (base.join("missing"), "folder_missing"),
        (full.clone(), "folder_not_empty"),
    ] {
        let r = h
            .admin_put(
                &format!("/v0/storage/{}", fresh_id()),
                &[("If-None-Match", "*")],
                &json!({"name": "Footage", "directory": directory, "purpose": "footage", "reserve_bytes": 0}),
            )
            .await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert_eq!(r.body["code"], "invalid_value");
        assert_eq!(r.body["reason"], reason, "{}", r.body);
        assert_eq!(r.body["field"], "directory");
    }
    // Nothing was written into the folder that was refused.
    assert_eq!(std::fs::read_dir(&full).unwrap().count(), 1);
}
