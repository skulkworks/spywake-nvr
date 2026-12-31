//! Camera events settings, topic overrides, settings copy, and schema 0/1/2 backup rules.
use super::*;
use serde_json::{Value, json};
use sw_api::{
    CameraEventTopicMapping, CameraEventTopicRule, CameraEventsMode, CopySettings, PutTarget,
    Section,
};

fn camera_body(name: &str, camera_events: Option<&str>) -> Value {
    let mut body = json!({
        "name": name,
        "enabled": true,
        "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": null },
        "settings": { "main": [], "sub": [] }
    });
    if let Some(mode) = camera_events {
        body["camera_events"] = json!(mode);
    }
    body
}

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

#[test]
fn camera_events_setting_defaults_off_updates_and_preserves_when_omitted() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();

    let created = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_body("Front", None),
        )
    })
    .unwrap();
    assert_eq!(created.value["camera_events"], json!("off"));

    // Update to `observe` and verify plan reports Observe.
    let observed = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Match(created.version.into()),
            camera_body("Front", Some("observe")),
        )
    })
    .unwrap();
    assert_eq!(observed.value["camera_events"], json!("observe"));
    let obs_plan = owner(&mut c, |a| a.camera_events_plan()).unwrap();
    assert_eq!(obs_plan.cameras[0].mode, CameraEventsMode::Observe);

    // Update to `hint`.
    let updated = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Match(observed.version.into()),
            camera_body("Front", Some("hint")),
        )
    })
    .unwrap();
    assert_eq!(updated.value["camera_events"], json!("hint"));

    // Omitting `camera_events` keeps the stored mode (`hint`).
    let kept = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Match(updated.version.into()),
            camera_body("Front renamed", None),
        )
    })
    .unwrap();
    assert_eq!(kept.value["camera_events"], json!("hint"));

    // Invalid value is rejected as malformed naming `camera_events`.
    let err = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Match(kept.version.into()),
            camera_body("Front", Some("bogus")),
        )
    })
    .unwrap_err();
    assert_eq!(err.code(), Some("malformed"));

    // Plan reports the camera and its mode.
    let plan = owner(&mut c, |a| a.camera_events_plan()).unwrap();
    assert_eq!(plan.cameras.len(), 1);
    assert_eq!(plan.cameras[0].camera, cam);
    assert_eq!(plan.cameras[0].mode, CameraEventsMode::Hint);
}

#[test]
fn settings_copy_copies_camera_events_only_when_selected() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let src = id().unwrap();
    let dst = id().unwrap();

    let s = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &src,
            Condition::Create,
            camera_body("Source", Some("hint")),
        )
    })
    .unwrap();
    let d = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &dst,
            Condition::Create,
            camera_body("Dest", Some("incidents")),
        )
    })
    .unwrap();

    // Copying Recording alone keeps Dest's `incidents`.
    let k1 = id().unwrap();
    let res = owner(&mut c, |a| {
        a.copy_settings(
            CopySettings {
                source: PutTarget {
                    camera_id: src.clone(),
                    version: s.version,
                },
                targets: vec![PutTarget {
                    camera_id: dst.clone(),
                    version: d.version,
                }],
                sections: vec![Section::Recording],
            },
            Receipt {
                key: &k1,
                method: "POST",
                target: "/v0/settings/copy",
                content_type: "application/json",
                body: b"rec",
            },
        )
    })
    .unwrap();
    assert_eq!(res[0].value["camera_events"], json!("incidents"));

    // Copying CameraEvents copies Source's `hint` to Dest.
    let d_ver = res[0].version;
    let k2 = id().unwrap();
    let res = owner(&mut c, |a| {
        a.copy_settings(
            CopySettings {
                source: PutTarget {
                    camera_id: src.clone(),
                    version: s.version,
                },
                targets: vec![PutTarget {
                    camera_id: dst.clone(),
                    version: d_ver,
                }],
                sections: vec![Section::CameraEvents],
            },
            Receipt {
                key: &k2,
                method: "POST",
                target: "/v0/settings/copy",
                content_type: "application/json",
                body: b"ce",
            },
        )
    })
    .unwrap();
    assert_eq!(res[0].value["camera_events"], json!("hint"));
}

#[test]
fn backups_keep_camera_events_and_topics_in_schema_2_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_body("Gate", Some("incidents")),
        )
    })
    .unwrap();

    // Schema 0 and 1 exports omit camera_events and [camera_events].
    for schema in [0u8, 1u8] {
        let (_, text) = owner(&mut c, |a| a.export_config_schema(schema)).unwrap();
        assert!(
            !text.contains("camera_events"),
            "schema {schema} must omit camera_events:\n{text}"
        );
    }

    // Schema 2 export includes per-camera camera_events.
    let (v2, text2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    assert!(text2.contains("camera_events = \"incidents\""), "{text2}");

    // Schema 0 and 1 imports refuse camera_events on a camera and top-level [camera_events].
    let (_, text0) = owner(&mut c, |a| a.export_config_schema(0)).unwrap();
    let mut bad0: toml::Table = toml::from_str(&text0).unwrap();
    bad0["cameras"][cam.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("camera_events".into(), toml::Value::String("hint".into()));
    let err = owner(&mut c, |a| {
        a.import_config(
            Condition::Match(v2.into()),
            &toml::to_string(&bad0).unwrap(),
        )
    })
    .unwrap_err();
    assert_eq!(err.code(), Some("malformed"));

    let (_, text1) = owner(&mut c, |a| a.export_config_schema(1)).unwrap();
    let bad1 = format!("{text1}\n[camera_events.topics]\n\"Vendor/Custom\" = \"person\"\n");
    let err = owner(&mut c, |a| {
        a.import_config(Condition::Match(v2.into()), &bad1)
    })
    .unwrap_err();
    assert_eq!(err.code(), Some("malformed"));

    // Schema 2 import sets camera_events = "hint" and [camera_events.topics].
    let with_topics = format!(
        "{}\n[camera_events.topics]\n\"Vendor/Door\" = \"person\"\n\"Vendor/Drive\" = {{ kind = \"vehicle\", item = \"State\" }}\n",
        text2.replace("camera_events = \"incidents\"", "camera_events = \"hint\"")
    );
    owner(&mut c, |a| {
        a.import_config(Condition::Match(v2.into()), &with_topics)
    })
    .unwrap();

    let plan = owner(&mut c, |a| a.camera_events_plan()).unwrap();
    assert_eq!(plan.cameras[0].mode, CameraEventsMode::Hint);
    assert_eq!(
        plan.topics.get("Vendor/Door"),
        Some(&CameraEventTopicMapping::Kind("person".into()))
    );
    assert_eq!(
        plan.topics.get("Vendor/Drive"),
        Some(&CameraEventTopicMapping::Rule(CameraEventTopicRule {
            kind: "vehicle".into(),
            item: Some("State".into()),
        }))
    );

    // Schema 2 export round-trips the topics table.
    let (v3, exported2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    assert!(exported2.contains("[camera_events.topics]"), "{exported2}");
    assert!(exported2.contains("Vendor/Door"), "{exported2}");

    // Omitting [camera_events] and camera_events in schema 2 keeps server values.
    let mut omitted: toml::Table = toml::from_str(&exported2).unwrap();
    omitted.remove("camera_events");
    omitted["cameras"][cam.as_str()]
        .as_table_mut()
        .unwrap()
        .remove("camera_events");
    owner(&mut c, |a| {
        a.import_config(
            Condition::Match(v3.into()),
            &toml::to_string(&omitted).unwrap(),
        )
    })
    .unwrap();
    let plan2 = owner(&mut c, |a| a.camera_events_plan()).unwrap();
    assert_eq!(plan2.cameras[0].mode, CameraEventsMode::Hint);
    assert_eq!(plan2.topics.len(), 2);

    // Invalid topic kind is rejected as invalid_value.
    let (v4, _) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let bad_kind = format!("{text2}\n[camera_events.topics]\n\"Vendor/Bad\" = \"alien\"\n");
    let err = owner(&mut c, |a| {
        a.import_config(Condition::Match(v4.into()), &bad_kind)
    })
    .unwrap_err();
    assert_eq!(err.code(), Some("invalid_value"));
}

#[test]
fn reconcile_analysis_leaves_active_camera_incidents_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = Id::try_from("00000000-0000-4000-8000-0000000000c1".to_owned()).unwrap();
    let obj_id = Id::try_from("00000000-0000-4000-8000-0000000000e1".to_owned()).unwrap();
    let cam_inc_id = Id::try_from("00000000-0000-4000-8000-0000000000e2".to_owned()).unwrap();
    let obj_inc = sw_api::Incident {
        camera_id: cam.clone(),
        kind: "object".into(),
        start_us: 10_000_000i64.try_into().unwrap(),
        end_us: None,
        activity_start_us: 10_000_000i64.try_into().unwrap(),
        activity_end_us: 15_000_000i64.try_into().unwrap(),
        track_ids: vec![],
        classes: vec![],
        zone_ids: vec![],
        snapshot: None,
        motion_peak: None,
        detector_ran: Some(true),
        camera_kind: None,
        topic: None,
        related: vec![],
        region: None,
        with_person: None,
        found_later: None,
    };
    let cam_inc = sw_api::Incident {
        camera_id: cam.clone(),
        kind: "camera".into(),
        start_us: 20_000_000i64.try_into().unwrap(),
        end_us: None,
        activity_start_us: 20_000_000i64.try_into().unwrap(),
        activity_end_us: 25_000_000i64.try_into().unwrap(),
        track_ids: vec![],
        classes: vec![],
        zone_ids: vec![],
        snapshot: None,
        motion_peak: None,
        detector_ran: None,
        camera_kind: Some("person".into()),
        topic: Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect".into()),
        related: vec![],
        region: None,
        with_person: None,
        found_later: None,
    };
    owner(&mut c, |a| {
        a.publish_analysis(vec![
            AnalysisChange::IncidentUpsert {
                id: obj_id.clone(),
                incident: obj_inc.clone(),
            },
            AnalysisChange::IncidentUpsert {
                id: cam_inc_id.clone(),
                incident: cam_inc.clone(),
            },
        ])
    })
    .unwrap();

    // Analysis startup reconcile must close object incidents and leave active camera incidents alone.
    owner(&mut c, |a| a.reconcile_analysis(vec![], vec![])).unwrap();
    let (_, active_incidents) = owner(&mut c, |a| a.active_analysis()).unwrap();
    assert_eq!(
        active_incidents.len(),
        1,
        "camera incident must survive analysis reconcile"
    );
    assert_eq!(active_incidents[0].0, cam_inc_id);

    // Camera-events startup reconcile closes active camera incidents.
    owner(&mut c, |a| a.reconcile_camera_incidents(vec![])).unwrap();
    let (_, after) = owner(&mut c, |a| a.active_analysis()).unwrap();
    assert!(after.is_empty());

    // Idempotent publish_camera_incident_end writes no duplicate terminal entry.
    let before_rev = c.journal_head().get();
    let mut closed = cam_inc.clone();
    closed.end_us = Some(25_000_000i64.try_into().unwrap());
    owner(&mut c, |a| {
        a.publish_camera_incident_end(cam_inc_id.clone(), closed.clone())
    })
    .unwrap();
    let after_rev = c.journal_head().get();
    assert_eq!(
        after_rev, before_rev,
        "idempotent mirror close must not emit a duplicate journal entry"
    );
}

#[test]
fn a_reserved_lease_is_never_shortened_and_clearing_it_ends_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    for (reserve, until) in [
        (999_999, 999_999),
        (500_000, 999_999),
        (1_500_000, 1_500_000),
    ] {
        owner(&mut c, |a| {
            a.camera_events_reserve_lease("gate:80", reserve)
        })
        .unwrap();
        assert_eq!(
            owner(&mut c, |a| a.camera_events_lease_until("gate:80")).unwrap(),
            until
        );
    }
    owner(&mut c, |a| a.camera_events_clear_lease("gate:80")).unwrap();
    assert_eq!(
        owner(&mut c, |a| a.camera_events_lease_until("gate:80")).unwrap(),
        0
    );
}

#[test]
fn camera_events_plan_auth_config_matches_recording_plan() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    let cred = id().unwrap();
    owner(&mut c, |a| {
        a.put_credential(&cred, Condition::Create, "Cam", "user", Some("ref-1"), None)
    })
    .unwrap();
    let mut body = camera_body("Front", Some("incidents"));
    body["credential_id"] = json!(cred);
    owner(&mut c, |a| {
        a.put_resource(ResourceKind::Camera, &cam, Condition::Create, body)
    })
    .unwrap();

    let legacy = recorder::Settings {
        footage: std::path::PathBuf::from("/tmp/footage"),
        index: std::path::PathBuf::from("/tmp/index.sqlite"),
        listen: "127.0.0.1:0".parse().unwrap(),
        segment_seconds: 60,
        quota_bytes: None,
        defaults: recorder::Policy::default(),
    };
    let rec_plan = owner(&mut c, |a| a.recording_plan(None, &legacy))
        .unwrap()
        .unwrap();
    let ev_plan = owner(&mut c, |a| a.camera_events_plan()).unwrap();
    assert_eq!(
        ev_plan.cameras[0].auth_config,
        rec_plan.profiles[0].auth_config
    );

    // Changing the credential's secret reference produces a new auth_config matching recording_plan.
    let old_fp = ev_plan.cameras[0].auth_config.clone();
    owner(&mut c, |a| {
        a.put_credential(
            &cred,
            Condition::Match(1),
            "Cam",
            "user",
            Some("ref-2"),
            None,
        )
    })
    .unwrap();
    let rec_plan2 = owner(&mut c, |a| a.recording_plan(None, &legacy))
        .unwrap()
        .unwrap();
    let ev_plan2 = owner(&mut c, |a| a.camera_events_plan()).unwrap();
    assert_ne!(ev_plan2.cameras[0].auth_config, old_fp);
    assert_eq!(
        ev_plan2.cameras[0].auth_config,
        rec_plan2.profiles[0].auth_config
    );
}

#[test]
fn review241_finding6_refuses_duplicate_onvif_endpoint_and_keeps_lease_across_remove() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam_a = id().unwrap();
    let cam_b = id().unwrap();
    let cam_c = id().unwrap();

    let with_mgmt = |name: &str, mode: &str, url: &str| {
        json!({
            "name": name,
            "enabled": true,
            "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": null },
            "management": { "driver": "onvif", "url": url },
            "settings": { "main": [], "sub": [] },
            "camera_events": mode
        })
    };

    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_a,
            Condition::Create,
            with_mgmt(
                "A",
                "incidents",
                "http://Cam.Local:8080/onvif/device_service",
            ),
        )
    })
    .unwrap();

    // Same ONVIF endpoint (case-insensitive host + port) with camera_events = off IS allowed.
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_c,
            Condition::Create,
            with_mgmt("C", "off", "http://cam.local:8080/other/path"),
        )
    })
    .unwrap();

    // Same ONVIF endpoint (host and port) with camera_events enabled MUST be refused.
    let err = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_b,
            Condition::Create,
            with_mgmt("B", "observe", "http://cam.local:8080/onvif/event_service"),
        )
    })
    .unwrap_err();
    assert_eq!(err.code(), Some("events_endpoint_taken"));

    // Turning camera_events on via PUT /cameras/{c} for cam_c (same endpoint) MUST also be refused.
    let err_put = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_c,
            Condition::Match(1),
            with_mgmt("C", "hint", "http://cam.local:8080/other/path"),
        )
    })
    .unwrap_err();
    assert_eq!(err_put.code(), Some("events_endpoint_taken"));

    // Lease row keyed by endpoint survives camera removal and is seen by a re-added camera ID.
    let ep_key = events_endpoint_key("http://Cam.Local:8080/onvif/device_service").unwrap();
    owner(&mut c, |a| {
        a.camera_events_reserve_lease(&ep_key, 2_000_000)
    })
    .unwrap();
    owner(&mut c, |a| {
        a.remove_camera(
            &cam_a,
            Condition::Match(1),
            None,
            sw_api::RemovalFootage {
                segments_left: 0u64.try_into().unwrap(),
                bytes_left: 0u64.try_into().unwrap(),
                at_least: false,
                quarantined: 0u64.try_into().unwrap(),
                locations: vec![],
            },
        )
    })
    .unwrap();
    assert_eq!(
        owner(&mut c, |a| a.camera_events_lease_until(&ep_key)).unwrap(),
        2_000_000
    );
    // Re-adding under a new ID with the same endpoint now succeeds (cam_a is gone) and sees the same lease.
    let cam_d = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_d,
            Condition::Create,
            with_mgmt(
                "D",
                "incidents",
                "http://cam.local:8080/onvif/device_service",
            ),
        )
    })
    .unwrap();
    assert_eq!(
        owner(&mut c, |a| a.camera_events_lease_until(&ep_key)).unwrap(),
        2_000_000
    );
}
