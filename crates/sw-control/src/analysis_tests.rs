use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::Item;
use sw_api::{
    AnalysisSettings, CameraAnalysisValues, Change, Compute, Delivery, DetectorSetting, Event, Id,
    InstalledModel, IssueKey, IssuedToken, Mask, MaskAppliesTo, Point, PutAnalysisSettings,
    PutGrant, PutMask, PutZone, Redeem, Resource, Zone,
};

fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/pairings/redeem",
        content_type: "application/json",
        body: b"one exact body",
    }
}

pub(crate) fn bootstrap_admin(c: &mut Control) -> IssuedToken {
    let (code, _) = c
        .authorized(Credential::Owner, "local", |a| a.bootstrap())
        .unwrap();
    c.redeem(
        Redeem {
            code,
            name: "Admin".into(),
            delivery: Delivery::Bearer,
        },
        receipt(&id().unwrap()),
        "local",
    )
    .unwrap()
    .response
}

pub(crate) fn bearer(t: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: t.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

pub(crate) fn issue_viewer(
    c: &mut Control,
    admin: &IssuedToken,
    cameras: &[(&Id, bool, bool)],
) -> IssuedToken {
    let user_id = admin.item.value.user_id.clone();
    c.authorized(bearer(admin), "local", |a| {
        a.key(
            IssueKey {
                user_id,
                name: "Viewer".into(),
                expires_us: None,
                grants: cameras
                    .iter()
                    .map(|(cam, live, playback)| PutGrant {
                        camera_id: (*cam).clone(),
                        live: *live,
                        playback: *playback,
                        sound: false,
                        talk: false,
                    })
                    .collect(),
            },
            receipt(&id().unwrap()),
        )
    })
    .unwrap()
}

fn camera_json(name: &str) -> Value {
    json!({
        "name": name,
        "enabled": true,
        "endpoints": {"main": null, "sub": null},
        "settings": {"main": [], "sub": []}
    })
}

fn square_points() -> Vec<Point> {
    vec![
        Point { x: 0.1, y: 0.1 },
        Point { x: 0.5, y: 0.1 },
        Point { x: 0.5, y: 0.5 },
        Point { x: 0.1, y: 0.5 },
    ]
}

fn zone_json(camera_id: &Id, name: &str, polygon: Value, classes: Value) -> Value {
    json!({
        "camera_id": camera_id,
        "name": name,
        "polygon": polygon,
        "classes": classes,
    })
}

fn mask_json(camera_id: &Id, name: &str, polygon: Value, applies_to: &str) -> Value {
    json!({
        "camera_id": camera_id,
        "name": name,
        "polygon": polygon,
        "applies_to": applies_to,
    })
}

fn sample_model() -> InstalledModel {
    InstalledModel {
        name: "rf-detr-small".into(),
        version: "2026.12.1".into(),
        family: "rf-detr".into(),
        input: 512u64.try_into().unwrap(),
        licence: "Apache-2.0".into(),
        package_sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
        model: Some("rf-detr-small".into()),
    }
}

pub(crate) fn collect_events(
    c: &mut Control,
    cred: Credential<'_>,
    generation: &Id,
    mut sent: u64,
) -> Vec<Event> {
    c.recheck(cred, "local", |a| {
        let mut events = Vec::new();
        let mut scanned = sent;
        loop {
            let (event, next_scanned) = a.next_event(generation, sent, scanned)?;
            if let Some(ev) = event {
                if let Event::Transaction { revision, .. } = &ev {
                    sent = u64::from(*revision);
                }
                events.push(ev);
            }
            if next_scanned == scanned {
                break;
            }
            scanned = next_scanned;
        }
        Ok(events)
    })
    .unwrap()
}

#[test]
fn zone_validation_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    let unknown_cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("Front"),
        )
    })
    .unwrap();

    // Seed one valid zone for duplicate-name check.
    let existing = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &existing,
            Condition::Create,
            zone_json(&cam, "Driveway", json!(square_points()), json!([1, 2])),
        )
    })
    .unwrap();

    // 1. Bowtie polygon.
    let bowtie = json!([
        {"x": 0.0, "y": 0.0},
        {"x": 1.0, "y": 1.0},
        {"x": 1.0, "y": 0.0},
        {"x": 0.0, "y": 1.0}
    ]);
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Bowtie", bowtie, json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    // 2. Two points.
    let two_points = json!([{"x": 0.1, "y": 0.1}, {"x": 0.9, "y": 0.1}]);
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Two", two_points, json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    // 3. Name of 65 characters.
    let long_name = "a".repeat(65);
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, &long_name, json!(square_points()), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    // 4. Duplicate name on the same camera.
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Driveway", json!(square_points()), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    // 5. Class 301 (species code, not top-level).
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Birds", json!(square_points()), json!([301])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    // 6. Unknown camera.
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&unknown_cam, "Ghost", json!(square_points()), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));
}

#[test]
fn zone_limit_per_camera() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    for i in 0..32 {
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(
                    &cam,
                    &format!("Zone {i}"),
                    json!(square_points()),
                    json!([]),
                ),
            )
        })
        .unwrap();
    }

    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Zone 33", json!(square_points()), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));
}

#[test]
fn zone_closing_point_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    let p1 = Point { x: 0.1, y: 0.1 };
    let p2 = Point { x: 0.9, y: 0.1 };
    let p3 = Point { x: 0.5, y: 0.9 };
    let zid = id().unwrap();
    let created = c
        .authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &zid,
                Condition::Create,
                zone_json(&cam, "Tri", json!([p1, p2, p2, p3, p1]), json!([])),
            )
        })
        .unwrap();

    let zone: Zone = serde_json::from_value(created.value).unwrap();
    assert_eq!(zone.polygon, vec![p1, p2, p3]);

    let read_back = c
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Zone, &zid)
        })
        .unwrap();
    let read_zone: Zone = serde_json::from_value(read_back.value).unwrap();
    assert_eq!(read_zone.polygon, vec![p1, p2, p3]);

    // p1, p2, p1 cleans down to two points -> Error::Rule.
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Degenerate", json!([p1, p2, p1]), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));
}

#[test]
fn camera_delete_removes_its_zones_and_masks() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = id().unwrap();
    let (z1, z2, m1) = (id().unwrap(), id().unwrap(), id().unwrap());
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &z1,
            Condition::Create,
            zone_json(&cam, "Z1", json!(square_points()), json!([])),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &z2,
            Condition::Create,
            zone_json(&cam, "Z2", json!(square_points()), json!([])),
        )?;
        a.put_resource(
            ResourceKind::Mask,
            &m1,
            Condition::Create,
            mask_json(&cam, "M1", json!(square_points()), "motion"),
        )
    })
    .unwrap();

    let viewer = issue_viewer(&mut c, &admin, &[(&cam, true, false)]);
    let (admin_gen, rev_before) = c
        .read(bearer(&admin), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    let viewer_gen = c
        .read(bearer(&viewer), "local", |a| a.generation())
        .unwrap();

    c.authorized(bearer(&admin), "local", |a| {
        crate::removal_tests::removed(a, &cam, Condition::Match(1))
    })
    .unwrap();

    // Admin sees all three removed in the same mirror transaction.
    let admin_events = collect_events(&mut c, bearer(&admin), &admin_gen, rev_before);
    assert_eq!(admin_events.len(), 1);
    let Event::Transaction { changes, .. } = &admin_events[0] else {
        panic!("expected transaction");
    };
    let has_remove = |list: &[Change], kind: &str, target: &Id| {
        list.iter()
            .any(|ch| matches!(ch, Change::Remove { kind: k, id } if k == kind && id == target))
    };
    assert!(has_remove(changes, "zone", &z1));
    assert!(has_remove(changes, "zone", &z2));
    assert!(has_remove(changes, "mask", &m1));

    // Viewer of the camera also sees all three removals in that same transaction.
    let viewer_events = collect_events(&mut c, bearer(&viewer), &viewer_gen, rev_before);
    assert_eq!(viewer_events.len(), 1);
    let Event::Transaction {
        changes: viewer_changes,
        ..
    } = &viewer_events[0]
    else {
        panic!("expected transaction");
    };
    assert!(has_remove(viewer_changes, "zone", &z1));
    assert!(has_remove(viewer_changes, "zone", &z2));
    assert!(has_remove(viewer_changes, "mask", &m1));
}

#[test]
fn analysis_settings_singleton() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let inst = c.installation().clone();

    let item = c
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap();
    assert_eq!(u64::from(item.version), 1);
    let settings: AnalysisSettings = serde_json::from_value(item.value).unwrap();
    assert!(settings.detector.model.is_none());
    assert!(settings.models.is_empty());
    let expected_defaults = CameraAnalysisValues::default();
    assert_eq!(
        serde_json::to_value(&settings.defaults).unwrap(),
        serde_json::to_value(&expected_defaults).unwrap()
    );

    // PUT naming a model that is not installed -> Error::Rule.
    let missing_model = json!({
        "detector": {"model": "rf-detr-small@2026.12.1", "compute": "gpu"},
        "defaults": expected_defaults,
    });
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(1),
                missing_model,
            )
        }),
        Err(Error::Rule(_))
    ));

    // Unknown key inside detector -> Error::Rule.
    let bad_detector = json!({
        "detector": {"model": null, "compute": "all", "extra": 1},
        "defaults": expected_defaults,
    });
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(1),
                bad_detector,
            )
        }),
        Err(Error::Rule(_))
    ));

    // Unknown key inside defaults -> Error::Rule.
    let mut bad_defaults_map = serde_json::to_value(&expected_defaults).unwrap();
    bad_defaults_map
        .as_object_mut()
        .unwrap()
        .insert("extra".into(), json!(true));
    let bad_defaults = json!({
        "detector": {"model": null, "compute": "all"},
        "defaults": bad_defaults_map,
    });
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(1),
                bad_defaults,
            )
        }),
        Err(Error::Rule(_))
    ));
}

#[test]
fn camera_overrides_and_effective() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam,
            Condition::Match(1),
            json!({"schedule": "gate"}),
        )
    })
    .unwrap();

    let eff = c
        .read(Credential::Owner, "local", |a| a.effective_analysis(&cam))
        .unwrap();
    assert_eq!(eff.camera_id, cam);
    assert_eq!(eff.values.schedule, "gate");
    assert_eq!(
        eff.sources.get("schedule").map(String::as_str),
        Some("camera")
    );
    assert_eq!(eff.sources.len(), 16);
    for (k, v) in &eff.sources {
        if k == "schedule" {
            assert_eq!(v, "camera");
        } else {
            assert_eq!(v, "server", "field {k} should have source server");
        }
    }
}

#[test]
fn override_type_checked() {
    let bad_type: BTreeMap<String, Value> = serde_json::from_value(json!({"schedule": 2})).unwrap();
    assert!(matches!(
        validate_camera_analysis(&bad_type),
        Err(Error::Rule(_))
    ));

    let unknown_key: BTreeMap<String, Value> =
        serde_json::from_value(json!({"unknown": true})).unwrap();
    assert!(matches!(
        validate_camera_analysis(&unknown_key),
        Err(Error::Rule(_))
    ));

    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::CameraAnalysis,
                &cam,
                Condition::Match(1),
                json!({"schedule": 2}),
            )
        }),
        Err(Error::Rule(_))
    ));
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::CameraAnalysis,
                &cam,
                Condition::Match(1),
                json!({"unknown": true}),
            )
        }),
        Err(Error::Rule(_))
    ));
}

#[test]
fn mirror_carries_zone_and_mask() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let (cam_a, cam_b) = (id().unwrap(), id().unwrap());
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_a,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &cam_b,
            Condition::Create,
            camera_json("B"),
        )
    })
    .unwrap();

    let viewer_a = issue_viewer(&mut c, &admin, &[(&cam_a, true, false)]);
    let viewer_b = issue_viewer(&mut c, &admin, &[(&cam_b, true, true)]);

    let zid = id().unwrap();
    let mid = id().unwrap();
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            zone_json(&cam_a, "Driveway", json!(square_points()), json!([1])),
        )?;
        a.put_resource(
            ResourceKind::Mask,
            &mid,
            Condition::Create,
            mask_json(&cam_a, "Trees", json!(square_points()), "motion"),
        )
    })
    .unwrap();

    let admin_gen = c.read(bearer(&admin), "local", |a| a.generation()).unwrap();
    let viewer_a_gen = c
        .read(bearer(&viewer_a), "local", |a| a.generation())
        .unwrap();
    let viewer_b_gen = c
        .read(bearer(&viewer_b), "local", |a| a.generation())
        .unwrap();

    let has_zone_upsert = |events: &[Event]| {
        events.iter().any(|ev| match ev {
            Event::Transaction { changes, .. } => changes.iter().any(|ch| {
                matches!(
                    ch,
                    Change::Upsert { entry }
                        if entry.id == zid && matches!(entry.resource, Resource::Zone { .. })
                )
            }),
            _ => false,
        })
    };
    let has_mask_upsert = |events: &[Event]| {
        events.iter().any(|ev| match ev {
            Event::Transaction { changes, .. } => changes.iter().any(|ch| {
                matches!(
                    ch,
                    Change::Upsert { entry }
                        if entry.id == mid && matches!(entry.resource, Resource::Mask { .. })
                )
            }),
            _ => false,
        })
    };

    let admin_events = collect_events(&mut c, bearer(&admin), &admin_gen, 0);
    assert!(has_zone_upsert(&admin_events));
    assert!(has_mask_upsert(&admin_events));

    let viewer_a_events = collect_events(&mut c, bearer(&viewer_a), &viewer_a_gen, 0);
    assert!(has_zone_upsert(&viewer_a_events));
    assert!(has_mask_upsert(&viewer_a_events));

    let viewer_b_events = collect_events(&mut c, bearer(&viewer_b), &viewer_b_gen, 0);
    assert!(!has_zone_upsert(&viewer_b_events));
    assert!(!has_mask_upsert(&viewer_b_events));

    // Snapshots enforce the same visibility: viewers never see analysis or camera_analysis,
    // and viewer B never sees A's zone or mask.
    let snap_a = c
        .read(bearer(&viewer_a), "local", |a| a.snapshot(200, None))
        .unwrap();
    assert!(snap_a.items.iter().any(|e| e.id == zid));
    assert!(snap_a.items.iter().any(|e| e.id == mid));
    assert!(!snap_a.items.iter().any(|e| matches!(
        e.resource,
        Resource::Analysis { .. } | Resource::CameraAnalysis { .. }
    )));

    let snap_b = c
        .read(bearer(&viewer_b), "local", |a| a.snapshot(200, None))
        .unwrap();
    assert!(!snap_b.items.iter().any(|e| e.id == zid || e.id == mid));
}

#[test]
fn backup_round_trip() {
    let dir1 = tempfile::tempdir().unwrap();
    let mut c1 = Control::open(dir1.path()).unwrap();
    let (cam_a, cam_b) = (id().unwrap(), id().unwrap());
    let (zid, mid) = (id().unwrap(), id().unwrap());
    c1.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_a,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &cam_b,
            Condition::Create,
            camera_json("B"),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            zone_json(&cam_a, "Driveway", json!(square_points()), json!([1, 2])),
        )?;
        a.put_resource(
            ResourceKind::Mask,
            &mid,
            Condition::Create,
            mask_json(
                &cam_a,
                "Trees",
                json!(square_points()),
                "motion_and_detection",
            ),
        )?;
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam_a,
            Condition::Match(1),
            json!({"schedule": "gate", "preview": false}),
        )
    })
    .unwrap();

    // Bump zone version to 2 on installation 1 to confirm import resets versions to 1.
    c1.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Match(1),
            zone_json(&cam_a, "Driveway", json!(square_points()), json!([1])),
        )
    })
    .unwrap();

    let (_, exported) = c1
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();

    let dir2 = tempfile::tempdir().unwrap();
    let mut c2 = Control::open(dir2.path()).unwrap();
    let (ver2, _) = c2
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    c2.authorized(Credential::Owner, "local", |a| {
        a.import_config(Condition::Match(u64::from(ver2)), &exported)
    })
    .unwrap();

    let z1 = c1
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Zone, &zid)
        })
        .unwrap();
    let z2 = c2
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Zone, &zid)
        })
        .unwrap();
    assert_eq!(z2.value, z1.value);
    assert_eq!(u64::from(z2.version), 1);

    let m1 = c1
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Mask, &mid)
        })
        .unwrap();
    let m2 = c2
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Mask, &mid)
        })
        .unwrap();
    assert_eq!(m2.value, m1.value);
    assert_eq!(u64::from(m2.version), 1);

    let ca_a1 = c1
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::CameraAnalysis, &cam_a)
        })
        .unwrap();
    let ca_a2 = c2
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::CameraAnalysis, &cam_a)
        })
        .unwrap();
    assert_eq!(ca_a2.value, ca_a1.value);
    assert_eq!(u64::from(ca_a2.version), 1);

    // Camera B had no overrides in the backup; import seeds an empty map at version 1.
    let ca_b2 = c2
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::CameraAnalysis, &cam_b)
        })
        .unwrap();
    assert_eq!(ca_b2.value, json!({}));
    assert_eq!(u64::from(ca_b2.version), 1);
}

#[test]
fn seeded_on_migration_and_camera_create() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (cam1, cam2, retired) = (id().unwrap(), id().unwrap(), id().unwrap());
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam1,
            Condition::Create,
            camera_json("One"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &cam2,
            Condition::Create,
            camera_json("Two"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &retired,
            Condition::Create,
            camera_json("Old"),
        )?;
        crate::removal_tests::removed(a, &retired, Condition::Match(1))
    })
    .unwrap();

    // Simulate a pre-migration database that had no analysis or camera_analysis rows yet.
    let (pre_gen, pre_rev) = c
        .read(Credential::Owner, "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    c.db.execute(
        "DELETE FROM control_items WHERE kind IN ('analysis', 'camera_analysis')",
        [],
    )
    .unwrap();
    drop(c);

    // Reopen to trigger migration seeding; seeded rows appear in one mirror transaction.
    let mut c = Control::open(dir.path()).unwrap();
    let inst = c.installation().clone();
    let seeded_events = collect_events(&mut c, Credential::Owner, &pre_gen, pre_rev);
    assert_eq!(seeded_events.len(), 1);
    let Event::Transaction {
        changes: seeded_changes,
        revision: rev_after_seed,
        ..
    } = &seeded_events[0]
    else {
        panic!("expected transaction");
    };
    assert!(seeded_changes.iter().any(|ch| matches!(
        ch,
        Change::Upsert { entry }
            if entry.id == inst && matches!(entry.resource, Resource::Analysis { .. })
    )));
    for active in [&cam1, &cam2] {
        assert!(seeded_changes.iter().any(|ch| matches!(
            ch,
            Change::Upsert { entry }
                if entry.id == *active
                    && matches!(&entry.resource, Resource::CameraAnalysis { data } if data.0.is_empty())
        )));
    }
    assert!(!seeded_changes.iter().any(|ch| matches!(
        ch,
        Change::Upsert { entry } if entry.id == retired
    )));

    // Reopening a database that needs no seeding writes nothing.
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    let rev_on_reopen = c
        .read(Credential::Owner, "local", |a| a.revision())
        .unwrap();
    assert_eq!(rev_on_reopen, u64::from(*rev_after_seed));

    let analysis = c
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap();
    assert_eq!(u64::from(analysis.version), 1);

    for active in [&cam1, &cam2] {
        let ca = c
            .read(Credential::Owner, "local", |a| {
                a.resource(ResourceKind::CameraAnalysis, active)
            })
            .unwrap();
        assert_eq!(ca.value, json!({}));
        assert_eq!(u64::from(ca.version), 1);
    }

    assert!(matches!(
        c.read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::CameraAnalysis, &retired)
        }),
        Err(Error::Rule("not_found"))
    ));

    // Creating a third camera seeds its empty camera_analysis in the same commit.
    let (generation, rev_before) = c
        .read(Credential::Owner, "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    let cam3 = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam3,
            Condition::Create,
            camera_json("Three"),
        )
    })
    .unwrap();

    let ca3 = c
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::CameraAnalysis, &cam3)
        })
        .unwrap();
    assert_eq!(ca3.value, json!({}));
    assert_eq!(u64::from(ca3.version), 1);

    let events = collect_events(&mut c, Credential::Owner, &generation, rev_before);
    assert_eq!(events.len(), 1);
    let Event::Transaction { changes, .. } = &events[0] else {
        panic!("expected transaction");
    };
    assert!(changes.iter().any(|ch| matches!(
        ch,
        Change::Upsert { entry }
            if entry.id == cam3 && matches!(entry.resource, Resource::Camera { .. })
    )));
    assert!(changes.iter().any(|ch| matches!(
        ch,
        Change::Upsert { entry }
            if entry.id == cam3
                && matches!(&entry.resource, Resource::CameraAnalysis { data } if data.0.is_empty())
    )));
}

#[test]
fn camera_analysis_one_stored_form() {
    let dir1 = tempfile::tempdir().unwrap();
    let mut c1 = Control::open(dir1.path()).unwrap();
    let cam = id().unwrap();
    c1.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    let (generation, rev_before) = c1
        .read(Credential::Owner, "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    c1.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam,
            Condition::Match(1),
            json!({"schedule": "gate"}),
        )
    })
    .unwrap();

    let expected_map: BTreeMap<String, Value> =
        BTreeMap::from([("schedule".into(), json!("gate"))]);

    // 1. Stored verbatim in control_items.value.
    let raw: String = c1
        .db
        .query_row(
            "SELECT value FROM control_items WHERE kind='camera_analysis' AND id=?",
            [cam.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, r#"{"schedule":"gate"}"#);

    // 2. Mirror entry deserializes as Resource::CameraAnalysis { data } with that map.
    let events = collect_events(&mut c1, Credential::Owner, &generation, rev_before);
    assert_eq!(events.len(), 1);
    let Event::Transaction { changes, .. } = &events[0] else {
        panic!("expected transaction");
    };
    let mirrored = changes.iter().find_map(|ch| match ch {
        Change::Upsert { entry } if entry.id == cam => match &entry.resource {
            Resource::CameraAnalysis { data } => Some(data.0.clone()),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(mirrored, Some(expected_map.clone()));

    // 3. Exported backup has camera_analysis[A] equal to that map.
    let (_, exported) = c1
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    let parsed: sw_api::PutBackup = toml::from_str(&exported).unwrap();
    assert_eq!(
        parsed.camera_analysis.get(&cam).map(|c| &c.0),
        Some(&expected_map)
    );

    // 4. Import into empty installation and read back.
    let dir2 = tempfile::tempdir().unwrap();
    let mut c2 = Control::open(dir2.path()).unwrap();
    let (ver2, _) = c2
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    c2.authorized(Credential::Owner, "local", |a| {
        a.import_config(Condition::Match(u64::from(ver2)), &exported)
    })
    .unwrap();
    let read_back = c2
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::CameraAnalysis, &cam)
        })
        .unwrap();
    let read_map: BTreeMap<String, Value> = serde_json::from_value(read_back.value).unwrap();
    assert_eq!(read_map, expected_map);
}

#[test]
fn zone_update_keeps_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    let mut zone_ids = Vec::new();
    for i in 0..32 {
        let zid = id().unwrap();
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &zid,
                Condition::Create,
                zone_json(
                    &cam,
                    &format!("Zone {i}"),
                    json!(square_points()),
                    json!([]),
                ),
            )
        })
        .unwrap();
        zone_ids.push(zid);
    }

    let moved = vec![
        Point { x: 0.2, y: 0.2 },
        Point { x: 0.8, y: 0.2 },
        Point { x: 0.8, y: 0.8 },
        Point { x: 0.2, y: 0.8 },
    ];
    let updated = c
        .authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &zone_ids[0],
                Condition::Match(1),
                zone_json(&cam, "Zone 0", json!(moved), json!([])),
            )
        })
        .unwrap();
    assert_eq!(u64::from(updated.version), 2);

    // Same check on validate_mask at 32 masks.
    let mut existing_masks = Vec::new();
    for i in 0..32 {
        existing_masks.push((
            id().unwrap(),
            Mask {
                camera_id: cam.clone(),
                name: format!("Mask {i}"),
                polygon: square_points(),
                applies_to: MaskAppliesTo::Motion,
            },
        ));
    }
    let put_mask = PutMask {
        camera_id: cam.clone(),
        name: "Mask 0".into(),
        polygon: moved,
        applies_to: MaskAppliesTo::Motion,
    };
    validate_mask(&existing_masks[0].0, &put_mask, &existing_masks, &[cam]).unwrap();
}

#[test]
fn zone_create_over_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    let mut existing_zones = Vec::new();
    for i in 0..32 {
        let zid = id().unwrap();
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &zid,
                Condition::Create,
                zone_json(
                    &cam,
                    &format!("Zone {i}"),
                    json!(square_points()),
                    json!([]),
                ),
            )
        })
        .unwrap();
        existing_zones.push((
            zid,
            Zone {
                camera_id: cam.clone(),
                name: format!("Zone {i}"),
                polygon: square_points(),
                classes: vec![],
                left_objects: false,
            },
        ));
    }

    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, "Zone 32", json!(square_points()), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    let fresh_zone = PutZone {
        camera_id: cam.clone(),
        name: "Zone 32".into(),
        polygon: square_points(),
        classes: vec![],
        left_objects: false,
    };
    assert!(matches!(
        validate_zone(
            &id().unwrap(),
            &fresh_zone,
            &existing_zones,
            std::slice::from_ref(&cam)
        ),
        Err(Error::Invalid { .. })
    ));

    // Same check on validate_mask at 32 masks.
    let existing_masks: Vec<(Id, Mask)> = (0..32)
        .map(|i| {
            (
                id().unwrap(),
                Mask {
                    camera_id: cam.clone(),
                    name: format!("Mask {i}"),
                    polygon: square_points(),
                    applies_to: MaskAppliesTo::Motion,
                },
            )
        })
        .collect();
    let fresh_mask = PutMask {
        camera_id: cam.clone(),
        name: "Mask 32".into(),
        polygon: square_points(),
        applies_to: MaskAppliesTo::Motion,
    };
    assert!(matches!(
        validate_mask(&id().unwrap(), &fresh_mask, &existing_masks, &[cam]),
        Err(Error::Invalid { .. })
    ));
}

#[test]
fn zone_camera_cannot_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (cam_a, cam_b) = (id().unwrap(), id().unwrap());
    let zid = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_a,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &cam_b,
            Condition::Create,
            camera_json("B"),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            zone_json(&cam_a, "Driveway", json!(square_points()), json!([])),
        )
    })
    .unwrap();

    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &zid,
                Condition::Match(1),
                zone_json(&cam_b, "Driveway", json!(square_points()), json!([])),
            )
        }),
        Err(Error::Invalid { .. })
    ));

    // Same check on validate_mask.
    let mid = id().unwrap();
    let existing_masks = vec![(
        mid.clone(),
        Mask {
            camera_id: cam_a.clone(),
            name: "Trees".into(),
            polygon: square_points(),
            applies_to: MaskAppliesTo::Motion,
        },
    )];
    let moved_mask = PutMask {
        camera_id: cam_b.clone(),
        name: "Trees".into(),
        polygon: square_points(),
        applies_to: MaskAppliesTo::Motion,
    };
    assert!(matches!(
        validate_mask(&mid, &moved_mask, &existing_masks, &[cam_a, cam_b]),
        Err(Error::Invalid { .. })
    ));
}

#[test]
fn retiring_a_camera_erases_its_analysis_items() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    let (zid, mid) = (id().unwrap(), id().unwrap());
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            zone_json(&cam, "Driveway", json!(square_points()), json!([1])),
        )?;
        a.put_resource(
            ResourceKind::Mask,
            &mid,
            Condition::Create,
            mask_json(&cam, "Trees", json!(square_points()), "motion"),
        )?;
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam,
            Condition::Match(1),
            json!({"schedule": "gate"}),
        )
    })
    .unwrap();

    let (generation, rev_before) = c
        .read(Credential::Owner, "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        crate::removal_tests::removed(a, &cam, Condition::Match(1))
    })
    .unwrap();

    let events = collect_events(&mut c, Credential::Owner, &generation, rev_before);
    assert_eq!(events.len(), 1);
    let Event::Transaction { changes, .. } = &events[0] else {
        panic!("expected transaction");
    };
    let has_remove = |kind: &str, target: &Id| {
        changes
            .iter()
            .any(|ch| matches!(ch, Change::Remove { kind: k, id } if k == kind && id == target))
    };
    assert!(has_remove("zone", &zid));
    assert!(has_remove("mask", &mid));
    assert!(has_remove("camera_analysis", &cam));

    let (_, exported) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    let parsed: sw_api::PutBackup = toml::from_str(&exported).unwrap();
    assert!(parsed.zones.is_empty());
    assert!(parsed.masks.is_empty());
    assert!(parsed.camera_analysis.is_empty());
}

#[test]
fn installed_models_seen_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let inst = c.installation().clone();
    let model = sample_model();

    let changed = c
        .authorized(Credential::Owner, "local", |a| {
            a.set_installed_models(vec![model.clone()])
        })
        .unwrap();
    assert!(changed);

    // 1. Read on a Control::reader() clone.
    let mut reader = c.reader().unwrap();
    let from_reader: AnalysisSettings = serde_json::from_value(
        reader
            .read(Credential::Owner, "local", |a| {
                a.resource(ResourceKind::Analysis, &inst)
            })
            .unwrap()
            .value,
    )
    .unwrap();
    assert_eq!(from_reader.models.len(), 1);
    assert_eq!(from_reader.models[0].name, "rf-detr-small");
    assert_eq!(from_reader.models[0].version, "2026.12.1");

    // 2. Read on a newly opened Control.
    let mut reopened = Control::open(dir.path()).unwrap();
    let from_reopened: AnalysisSettings = serde_json::from_value(
        reopened
            .read(Credential::Owner, "local", |a| {
                a.resource(ResourceKind::Analysis, &inst)
            })
            .unwrap()
            .value,
    )
    .unwrap();
    assert_eq!(from_reopened.models.len(), 1);
    assert_eq!(from_reopened.models[0].name, "rf-detr-small");

    // 3. PUT analysis naming the model -> accepted, and stored models list is kept.
    let put_body = serde_json::to_value(PutAnalysisSettings {
        detector: DetectorSetting {
            model: Some("rf-detr-small@2026.12.1".into()),
            compute: Compute::Gpu,
        },
        defaults: CameraAnalysisValues::default(),
        preview_max_bytes: None,
        timed_stills_max_bytes: None,
        search: None,
    })
    .unwrap();
    let updated = c
        .authorized(Credential::Owner, "local", |a| {
            a.put_resource(ResourceKind::Analysis, &inst, Condition::Match(2), put_body)
        })
        .unwrap();
    assert_eq!(u64::from(updated.version), 3);
    let after_put: AnalysisSettings = serde_json::from_value(updated.value).unwrap();
    assert_eq!(
        after_put.detector.model.as_deref(),
        Some("rf-detr-small@2026.12.1")
    );
    assert_eq!(after_put.models.len(), 1);

    // 4. Backup's analysis has no models field.
    let (_, exported) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    let table: toml::Table = toml::from_str(&exported).unwrap();
    let analysis_table = table["analysis"].as_table().unwrap();
    assert!(!analysis_table.contains_key("models"));

    // 5. Second call with the same list returns false and writes nothing.
    let rev_before = c
        .read(Credential::Owner, "local", |a| a.revision())
        .unwrap();
    let changed_again = c
        .authorized(Credential::Owner, "local", |a| {
            a.set_installed_models(vec![model])
        })
        .unwrap();
    assert!(!changed_again);
    let rev_after = c
        .read(Credential::Owner, "local", |a| a.revision())
        .unwrap();
    assert_eq!(rev_after, rev_before);
    let item_after = c
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap();
    assert_eq!(u64::from(item_after.version), 3);

    // 6. Removing the selected model leaves detector.model as chosen, allows re-import and an
    // identical PUT, and still refuses changing detector.model to another uninstalled model or
    // a malformed model id.
    let cleared = c
        .authorized(Credential::Owner, "local", |a| {
            a.set_installed_models(vec![])
        })
        .unwrap();
    assert!(cleared);
    let after_clear: AnalysisSettings = serde_json::from_value(
        c.read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap()
        .value,
    )
    .unwrap();
    assert_eq!(
        after_clear.detector.model.as_deref(),
        Some("rf-detr-small@2026.12.1")
    );
    assert!(after_clear.models.is_empty());

    let (cfg_ver, fresh_export) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.import_config(Condition::Match(u64::from(cfg_ver)), &fresh_export)
    })
    .unwrap();

    // Identical PUT keeping the stored (now uninstalled) model is accepted.
    let same_model_put = serde_json::to_value(PutAnalysisSettings {
        detector: DetectorSetting {
            model: Some("rf-detr-small@2026.12.1".into()),
            compute: Compute::Ane,
        },
        defaults: CameraAnalysisValues::default(),
        preview_max_bytes: None,
        timed_stills_max_bytes: None,
        search: None,
    })
    .unwrap();
    let kept = c
        .authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(4),
                same_model_put,
            )
        })
        .unwrap();
    assert_eq!(u64::from(kept.version), 5);

    // PUT naming a different uninstalled model is refused.
    let other_uninstalled = serde_json::to_value(PutAnalysisSettings {
        detector: DetectorSetting {
            model: Some("other-model@1".into()),
            compute: Compute::Gpu,
        },
        defaults: CameraAnalysisValues::default(),
        preview_max_bytes: None,
        timed_stills_max_bytes: None,
        search: None,
    })
    .unwrap();
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(5),
                other_uninstalled,
            )
        }),
        Err(Error::Rule("invalid_value"))
    ));

    // Malformed model id (not name@version) is refused on import too.
    let mut bad_table: toml::Table = toml::from_str(&fresh_export).unwrap();
    bad_table["analysis"]["detector"]["model"] = toml::Value::String("not-a-valid-id".into());
    let (cfg_ver2, _) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.import_config(
                Condition::Match(u64::from(cfg_ver2)),
                &toml::to_string_pretty(&bad_table).unwrap(),
            )
        }),
        Err(Error::Rule("invalid_value"))
    ));
}

#[test]
fn camera_items_filters_by_camera_and_grants() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let (cam_a, cam_b) = (id().unwrap(), id().unwrap());
    let (za, zb, ma) = (id().unwrap(), id().unwrap(), id().unwrap());
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_a,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &cam_b,
            Condition::Create,
            camera_json("B"),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &za,
            Condition::Create,
            zone_json(&cam_a, "ZA", json!(square_points()), json!([])),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &zb,
            Condition::Create,
            zone_json(&cam_b, "ZB", json!(square_points()), json!([])),
        )?;
        a.put_resource(
            ResourceKind::Mask,
            &ma,
            Condition::Create,
            mask_json(&cam_a, "MA", json!(square_points()), "motion"),
        )
    })
    .unwrap();

    let viewer_a = issue_viewer(&mut c, &admin, &[(&cam_a, true, false)]);

    // Admin sees both zones when camera is None, or one when filtered.
    let all_zones = c
        .read(bearer(&admin), "local", |a| {
            a.camera_items(ResourceKind::Zone, None, 50, None)
        })
        .unwrap();
    assert_eq!(all_zones.items.len(), 2);

    let only_a = c
        .read(bearer(&admin), "local", |a| {
            a.camera_items(ResourceKind::Zone, Some(&cam_a), 50, None)
        })
        .unwrap();
    assert_eq!(only_a.items.len(), 1);
    assert_eq!(only_a.items[0]["id"], za.as_str());

    // Viewer of A sees only A's zone when camera is None, and gets not_found for B.
    let viewer_zones = c
        .read(bearer(&viewer_a), "local", |a| {
            a.camera_items(ResourceKind::Zone, None, 50, None)
        })
        .unwrap();
    assert_eq!(viewer_zones.items.len(), 1);
    assert_eq!(viewer_zones.items[0]["id"], za.as_str());

    let viewer_masks = c
        .read(bearer(&viewer_a), "local", |a| {
            a.camera_items(ResourceKind::Mask, Some(&cam_a), 50, None)
        })
        .unwrap();
    assert_eq!(viewer_masks.items.len(), 1);
    assert_eq!(viewer_masks.items[0]["id"], ma.as_str());

    assert!(matches!(
        c.read(bearer(&viewer_a), "local", |a| {
            a.camera_items(ResourceKind::Zone, Some(&cam_b), 50, None)
        }),
        Err(Error::Rule("not_found"))
    ));

    // Invalid kind is refused.
    assert!(matches!(
        c.read(bearer(&admin), "local", |a| {
            a.camera_items(ResourceKind::Camera, None, 50, None)
        }),
        Err(Error::Rule("invalid_value"))
    ));

    // Cursor from one camera filter cannot be reused on another camera filter.
    let z2 = id().unwrap();
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &z2,
            Condition::Create,
            zone_json(&cam_a, "ZA2", json!(square_points()), json!([])),
        )
    })
    .unwrap();
    let page1 = c
        .read(bearer(&admin), "local", |a| {
            a.camera_items(ResourceKind::Zone, Some(&cam_a), 1, None)
        })
        .unwrap();
    let cursor = page1.next_cursor.as_deref().unwrap();
    assert!(matches!(
        c.read(bearer(&admin), "local", |a| {
            a.camera_items(ResourceKind::Zone, Some(&cam_b), 1, Some(cursor))
        }),
        Err(Error::Rule("invalid_cursor"))
    ));
}

#[test]
fn extra_validation_and_access_edge_cases() {
    // validate_camera_analysis edge cases across every field.
    for valid in [
        json!({}),
        json!({"enabled": false, "source": "main", "schedule": "always-10", "display_aspect": "16:9", "mask_overlays": false, "overlay_view": "separate", "motion_records": true, "motion_notifies": true, "duplicate_iou": 0.5, "duplicate_contained": 1.0, "min_confidence": 0.1, "strong_confidence": 0.95, "detail_tiles": 4, "detected_by": "camera", "preview": false}),
        json!({"detail_tiles": 0}),
        json!({"min_confidence": 0.5, "strong_confidence": 0.5}),
        json!({"display_aspect": "1:64"}),
        json!({"schedule": "gate-floor-1"}),
        json!({"schedule": "steady-1-gate"}),
        json!({"schedule": "steady-2-gate"}),
    ] {
        let map: BTreeMap<String, Value> = serde_json::from_value(valid).unwrap();
        validate_camera_analysis(&map).unwrap();
    }
    for invalid in [
        json!({"display_aspect": null}),
        json!({"enabled": null}),
        json!({"source": null}),
        json!({"schedule": null}),
        json!({"source": "other"}),
        json!({"schedule": "fast"}),
        json!({"display_aspect": "0:9"}),
        json!({"display_aspect": "65:9"}),
        json!({"display_aspect": "04:3"}),
        json!({"display_aspect": "16:9:1"}),
        json!({"overlay_view": "both"}),
        json!({"duplicate_iou": 0.49}),
        json!({"duplicate_iou": 1.01}),
        json!({"duplicate_contained": 0.4}),
        json!({"min_confidence": 0.09}),
        json!({"min_confidence": 0.91}),
        json!({"min_confidence": null}),
        json!({"min_confidence": "0.3"}),
        json!({"strong_confidence": 0.14}),
        json!({"strong_confidence": 0.96}),
        json!({"strong_confidence": null}),
        json!({"detail_tiles": 5}),
        json!({"detail_tiles": -1}),
        json!({"detail_tiles": 1.5}),
        json!({"detail_tiles": null}),
        json!({"detail_tiles": "2"}),
        json!({"detected_by": "both"}),
        json!({"detected_by": null}),
        json!({"enabled": "yes"}),
        json!({"preview": 1}),
    ] {
        let map: BTreeMap<String, Value> = serde_json::from_value(invalid).unwrap();
        assert!(
            matches!(validate_camera_analysis(&map), Err(Error::Rule(_))),
            "expected Rule error for {map:?}"
        );
    }

    // One map that sets both is held to the order (the other side of a lone key is the server's defaults, which the
    // write checks once the camera has them).
    let map: BTreeMap<String, Value> =
        serde_json::from_value(json!({"min_confidence": 0.9, "strong_confidence": 0.15})).unwrap();
    assert!(
        matches!(
            validate_camera_analysis(&map),
            Err(Error::Invalid {
                reason: "confidence_order",
                ..
            })
        ),
        "{:?}",
        validate_camera_analysis(&map)
    );

    // set_installed_models is owner-only (a bearer admin device gets forbidden),
    // and direct zone/mask removal carries _camera so only viewers of that camera see it.
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    assert!(matches!(
        c.authorized(bearer(&admin), "local", |a| {
            a.set_installed_models(vec![sample_model()])
        }),
        Err(Error::Rule("forbidden"))
    ));

    let (cam_a, cam_b) = (id().unwrap(), id().unwrap());
    let zid = id().unwrap();
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam_a,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::Camera,
            &cam_b,
            Condition::Create,
            camera_json("B"),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            zone_json(
                &cam_a,
                "Driveway",
                json!(square_points()),
                json!([0, 1, 2, 3]),
            ),
        )
    })
    .unwrap();

    // Deleting Analysis or CameraAnalysis directly is refused.
    let inst = c.installation().clone();
    assert!(matches!(
        c.authorized(bearer(&admin), "local", |a| {
            a.delete_resource(ResourceKind::Analysis, &inst, Condition::Match(1))
        }),
        Err(Error::Rule("invalid_value"))
    ));
    assert!(matches!(
        c.authorized(bearer(&admin), "local", |a| {
            a.delete_resource(ResourceKind::CameraAnalysis, &cam_a, Condition::Match(1))
        }),
        Err(Error::Rule("invalid_value"))
    ));

    // Clearing camera_analysis back to {} reverts effective_analysis to server defaults.
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam_a,
            Condition::Match(1),
            json!({"schedule": "gate"}),
        )?;
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam_a,
            Condition::Match(2),
            json!({}),
        )
    })
    .unwrap();
    let eff = c
        .read(bearer(&admin), "local", |a| a.effective_analysis(&cam_a))
        .unwrap();
    assert_eq!(eff.values.schedule, "steady-1");
    assert_eq!(eff.sources["schedule"], "server");

    // Viewer of A sees zone deletion; viewer of B does not.
    let viewer_a = issue_viewer(&mut c, &admin, &[(&cam_a, false, true)]);
    let viewer_b = issue_viewer(&mut c, &admin, &[(&cam_b, true, true)]);
    let (gen_a, rev_before) = c
        .read(bearer(&viewer_a), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    let gen_b = c
        .read(bearer(&viewer_b), "local", |a| a.generation())
        .unwrap();

    c.authorized(bearer(&admin), "local", |a| {
        a.delete_resource(ResourceKind::Zone, &zid, Condition::Match(1))
    })
    .unwrap();

    let events_a = collect_events(&mut c, bearer(&viewer_a), &gen_a, rev_before);
    assert_eq!(events_a.len(), 1);
    let Event::Transaction { changes, .. } = &events_a[0] else {
        panic!("expected transaction");
    };
    assert!(changes.iter().any(|ch| matches!(
        ch,
        Change::Remove { kind, id } if kind == "zone" && id == &zid
    )));

    let events_b = collect_events(&mut c, bearer(&viewer_b), &gen_b, rev_before);
    assert!(events_b.is_empty());
}

#[test]
fn camera_analysis_all_keys_export_and_null_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    // Null override for display_aspect is refused so backups can never fail to serialize.
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::CameraAnalysis,
                &cam,
                Condition::Match(1),
                json!({"display_aspect": null}),
            )
        }),
        Err(Error::Rule("invalid_value"))
    ));

    // Overriding every key (including display_aspect as "16:9") exports cleanly through both APIs.
    let all_overrides = json!({
        "enabled": false,
        "source": "main",
        "schedule": "gate",
        "display_aspect": "16:9",
        "mask_overlays": false,
        "overlay_view": "separate",
        "motion_records": true,
        "motion_notifies": true,
        "duplicate_iou": 0.6,
        "duplicate_contained": 0.85,
        "min_confidence": 0.3,
        "strong_confidence": 0.5,
        "detail_tiles": 2,
        "detected_by": "camera",
        "preview": false
    });
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam,
            Condition::Match(1),
            all_overrides.clone(),
        )
    })
    .unwrap();

    let (_, exported) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    let parsed: sw_api::PutBackup = toml::from_str(&exported).unwrap();
    let expected_map: BTreeMap<String, Value> = serde_json::from_value(all_overrides).unwrap();
    assert_eq!(
        parsed.camera_analysis.get(&cam).map(|m| &m.0),
        Some(&expected_map)
    );

    let local_exported = c
        .read(Credential::Owner, "local", |a| a.export_local_config())
        .unwrap();
    let local_table: toml::Table = toml::from_str(&local_exported).unwrap();
    assert!(
        local_table["camera_analysis"]
            .as_table()
            .unwrap()
            .contains_key(cam.as_str())
    );
}

#[test]
fn backup_import_applies_non_default_analysis() {
    let dir1 = tempfile::tempdir().unwrap();
    let mut c1 = Control::open(dir1.path()).unwrap();
    let inst1 = c1.installation().clone();
    let custom = PutAnalysisSettings {
        detector: DetectorSetting {
            model: None,
            compute: Compute::Gpu,
        },
        defaults: CameraAnalysisValues {
            enabled: true,
            source: "main".into(),
            schedule: "gate".into(),
            display_aspect: Some("4:3".into()),
            mask_overlays: false,
            overlay_view: "separate".into(),
            motion_records: true,
            record_classes: None,
            motion_notifies: false,
            duplicate_iou: 0.65,
            duplicate_contained: 0.85,
            min_confidence: 0.3,
            strong_confidence: 0.5,
            detail_tiles: 3,
            detected_by: sw_api::BY_CAMERA.into(),
            preview: false,
            preview_every_us: sw_api::DEFAULT_PREVIEW_EVERY_US,
        },
        preview_max_bytes: None,
        timed_stills_max_bytes: None,
        search: None,
    };
    c1.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Analysis,
            &inst1,
            Condition::Match(1),
            serde_json::to_value(&custom).unwrap(),
        )
    })
    .unwrap();

    let (_, exported) = c1
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();

    let dir2 = tempfile::tempdir().unwrap();
    let mut c2 = Control::open(dir2.path()).unwrap();
    let inst2 = c2.installation().clone();
    let (ver2, _) = c2
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    c2.authorized(Credential::Owner, "local", |a| {
        a.import_config(Condition::Match(u64::from(ver2)), &exported)
    })
    .unwrap();

    let imported = c2
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Analysis, &inst2)
        })
        .unwrap();
    assert_eq!(u64::from(imported.version), 2);
    let settings: AnalysisSettings = serde_json::from_value(imported.value).unwrap();
    assert_eq!(settings.detector.compute, Compute::Gpu);
    assert_eq!(settings.defaults.source, "main");
    assert_eq!(settings.defaults.schedule, "gate");
    assert_eq!(settings.defaults.display_aspect.as_deref(), Some("4:3"));
    assert!(!settings.defaults.mask_overlays);
    assert_eq!(settings.defaults.overlay_view, "separate");
    assert!(settings.defaults.motion_records);
    assert_eq!(settings.defaults.min_confidence, 0.3);
    assert_eq!(settings.defaults.strong_confidence, 0.5);
    assert_eq!(settings.defaults.detail_tiles, 3);
    assert_eq!(settings.defaults.detected_by, "camera");
    assert!(!settings.defaults.preview);
}

/// A backup or stored settings written before `min_confidence` and `strong_confidence` existed read as the
/// defaults, and a camera's own values come through the effective view with their source.
#[test]
fn the_confidence_settings_default_when_absent_and_reach_the_effective_view() {
    let old: CameraAnalysisValues = serde_json::from_value(json!({
        "enabled": true, "source": "sub", "schedule": "steady-1", "display_aspect": null,
        "mask_overlays": true, "overlay_view": "same", "motion_records": false,
        "motion_notifies": false, "duplicate_iou": 0.7, "duplicate_contained": 0.9, "preview": true
    }))
    .unwrap();
    assert_eq!(old.min_confidence, 0.15);
    assert_eq!(old.strong_confidence, 0.35);
    let old_toml: CameraAnalysisValues = toml::from_str(
        "enabled = true\nsource = \"sub\"\nschedule = \"steady-1\"\nmask_overlays = true\noverlay_view = \"same\"\nmotion_records = false\nmotion_notifies = false\nduplicate_iou = 0.7\nduplicate_contained = 0.9\npreview = true\n",
    )
    .unwrap();
    assert_eq!(old_toml.min_confidence, 0.15);
    assert_eq!(old_toml.strong_confidence, 0.35);

    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )?;
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &cam,
            Condition::Match(1),
            json!({"min_confidence": 0.3}),
        )
    })
    .unwrap();
    let eff = c
        .read(Credential::Owner, "local", |a| a.effective_analysis(&cam))
        .unwrap();
    assert_eq!(eff.values.min_confidence, 0.3);
    assert_eq!(eff.values.strong_confidence, 0.35);
    assert_eq!(eff.sources["min_confidence"], "camera");
    assert_eq!(eff.sources["strong_confidence"], "server");
}

/// A write that leaves a camera's `strong_confidence` below its `min_confidence` is refused, whichever of the two
/// (or the server's defaults) the write changes, and the refusal names both values.
#[test]
fn strong_confidence_may_not_be_below_min_confidence() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let inst = c.installation().clone();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();
    let refused = |result: Result<Item<Value>>| match result {
        Err(Error::Invalid {
            reason: "confidence_order",
            message,
            ..
        }) => message,
        other => panic!("expected a confidence_order refusal, got {other:?}"),
    };
    let put_camera = |c: &mut Control, version, body: Value| {
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::CameraAnalysis,
                &cam,
                Condition::Match(version),
                body,
            )
        })
    };
    // The camera's own minimum above the server's strong confidence (0.35).
    let message = refused(put_camera(&mut c, 1, json!({"min_confidence": 0.5})));
    assert!(
        message.contains("0.35") && message.contains("0.5"),
        "{message}"
    );
    // The camera's own strong confidence below its own minimum.
    refused(put_camera(
        &mut c,
        1,
        json!({"min_confidence": 0.3, "strong_confidence": 0.2}),
    ));
    // Equal is allowed, and so is a pair that leaves the server's values alone.
    put_camera(
        &mut c,
        1,
        json!({"min_confidence": 0.5, "strong_confidence": 0.5}),
    )
    .unwrap();
    put_camera(&mut c, 2, json!({"strong_confidence": 0.5})).unwrap();
    // The server's defaults may not be moved under a camera's own strong confidence.
    let mut defaults = CameraAnalysisValues {
        min_confidence: 0.6,
        ..Default::default()
    };
    let body = |defaults: &CameraAnalysisValues| json!({"detector": {"model": null, "compute": "all"}, "defaults": defaults});
    let result = c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Analysis,
            &inst,
            Condition::Match(1),
            body(&defaults),
        )
    });
    // Defaults on their own: strong 0.35 is below min 0.6.
    let message = refused(result);
    assert!(
        message.contains("0.35") && message.contains("0.6"),
        "{message}"
    );
    // Both moved together is fine for the defaults, but the camera's own strong 0.5 is then below 0.6.
    defaults.strong_confidence = 0.7;
    let result = c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Analysis,
            &inst,
            Condition::Match(1),
            body(&defaults),
        )
    });
    let message = refused(result);
    assert!(message.contains(cam.as_str()), "{message}");
}

/// An import is held to the same order: a file whose defaults start boxes below the minimum is refused whole.
#[test]
fn backup_import_refuses_a_strong_confidence_below_the_minimum() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (ver, exported) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();
    assert!(exported.contains("min_confidence = 0.15"), "{exported}");
    let bad = exported.replace("min_confidence = 0.15", "min_confidence = 0.5");
    let result = c.authorized(Credential::Owner, "local", |a| {
        a.import_config(Condition::Match(u64::from(ver)), &bad)
    });
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                reason: "confidence_order",
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn backup_import_refuses_unknown_analysis_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (ver, exported) = c
        .read(Credential::Owner, "local", |a| a.export_config())
        .unwrap();

    let mut bad_defaults: toml::Table = toml::from_str(&exported).unwrap();
    bad_defaults["analysis"]["defaults"]
        .as_table_mut()
        .unwrap()
        .insert("unknown_flag".into(), toml::Value::Boolean(true));
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.import_config(
                Condition::Match(u64::from(ver)),
                &toml::to_string_pretty(&bad_defaults).unwrap(),
            )
        }),
        Err(Error::Rule("invalid_value"))
    ));

    let mut bad_detector: toml::Table = toml::from_str(&exported).unwrap();
    bad_detector["analysis"]["detector"]
        .as_table_mut()
        .unwrap()
        .insert("extra".into(), toml::Value::Integer(1));
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| {
            a.import_config(
                Condition::Match(u64::from(ver)),
                &toml::to_string_pretty(&bad_detector).unwrap(),
            )
        }),
        Err(Error::Rule("invalid_value"))
    ));
}

#[test]
fn zone_and_mask_names_are_trimmed_and_reject_unprintable() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    // Padded name (40 spaces + "Gate" + 40 spaces) is accepted and stored trimmed as "Gate".
    let padded = format!("{}Gate{}", " ".repeat(40), " ".repeat(40));
    let zid = id().unwrap();
    let mid = id().unwrap();
    let z_item = c
        .authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &zid,
                Condition::Create,
                zone_json(&cam, &padded, json!(square_points()), json!([])),
            )
        })
        .unwrap();
    assert_eq!(z_item.value["name"], "Gate");
    let z_read = c
        .read(Credential::Owner, "local", |a| {
            a.resource(ResourceKind::Zone, &zid)
        })
        .unwrap();
    assert_eq!(z_read.value["name"], "Gate");

    let m_item = c
        .authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Mask,
                &mid,
                Condition::Create,
                mask_json(&cam, &padded, json!(square_points()), "motion"),
            )
        })
        .unwrap();
    assert_eq!(m_item.value["name"], "Gate");

    // Unprintable / invisible characters (U+200B zero-width space) are refused on both zones and masks.
    for bad in ["\u{200B}", "Gate\u{200B}", "Line\nbreak"] {
        assert!(matches!(
            c.authorized(Credential::Owner, "local", |a| {
                a.put_resource(
                    ResourceKind::Zone,
                    &id().unwrap(),
                    Condition::Create,
                    zone_json(&cam, bad, json!(square_points()), json!([])),
                )
            }),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            c.authorized(Credential::Owner, "local", |a| {
                a.put_resource(
                    ResourceKind::Mask,
                    &id().unwrap(),
                    Condition::Create,
                    mask_json(&cam, bad, json!(square_points()), "motion"),
                )
            }),
            Err(Error::Invalid { .. })
        ));
    }
}

#[test]
fn set_installed_models_sorts_by_name_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let inst = c.installation().clone();

    let a = InstalledModel {
        name: "dfine-s".into(),
        version: "2026.12.1".into(),
        family: "dfine".into(),
        input: 640u64.try_into().unwrap(),
        licence: "Apache-2.0".into(),
        package_sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        model: None,
    };
    let b = sample_model();

    assert!(
        c.authorized(Credential::Owner, "local", |a_auth| {
            a_auth.set_installed_models(vec![b.clone(), a.clone()])
        })
        .unwrap()
    );
    let rev_after_first = c
        .read(Credential::Owner, "local", |a_auth| a_auth.revision())
        .unwrap();
    let stored: AnalysisSettings = serde_json::from_value(
        c.read(Credential::Owner, "local", |a_auth| {
            a_auth.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap()
        .value,
    )
    .unwrap();
    assert_eq!(
        stored
            .models
            .iter()
            .map(|m| (m.name.as_str(), m.version.as_str()))
            .collect::<Vec<_>>(),
        vec![("dfine-s", "2026.12.1"), ("rf-detr-small", "2026.12.1")]
    );

    // Passing the same models in the opposite order returns false and writes nothing.
    assert!(
        !c.authorized(Credential::Owner, "local", |a_auth| {
            a_auth.set_installed_models(vec![a, b])
        })
        .unwrap()
    );
    let rev_after_second = c
        .read(Credential::Owner, "local", |a_auth| a_auth.revision())
        .unwrap();
    assert_eq!(rev_after_second, rev_after_first);
    let item = c
        .read(Credential::Owner, "local", |a_auth| {
            a_auth.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap();
    assert_eq!(u64::from(item.version), 2);
}

#[test]
fn camera_items_of_a_removed_camera_are_not_found_for_every_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = id().unwrap();
    c.authorized(bearer(&admin), "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json("A"),
        )
    })
    .unwrap();

    let live_only = issue_viewer(&mut c, &admin, &[(&cam, true, false)]);
    let playback = issue_viewer(&mut c, &admin, &[(&cam, false, true)]);

    // Active camera: live-only viewer can list its zones and masks.
    assert!(
        c.read(bearer(&live_only), "local", |a| {
            a.camera_items(ResourceKind::Zone, Some(&cam), 50, None)
        })
        .unwrap()
        .items
        .is_empty()
    );

    // Removed: every viewer gets not_found, as for an unknown camera.
    c.authorized(bearer(&admin), "local", |a| {
        crate::removal_tests::removed(a, &cam, Condition::Match(1))
    })
    .unwrap();

    for kind in [ResourceKind::Zone, ResourceKind::Mask] {
        assert!(matches!(
            c.read(bearer(&live_only), "local", |a| {
                a.camera_items(kind, Some(&cam), 50, None)
            }),
            Err(Error::Rule("not_found"))
        ));
        assert!(matches!(
            c.read(bearer(&playback), "local", |a| {
                a.camera_items(kind, Some(&cam), 50, None)
            }),
            Err(Error::Rule("not_found"))
        ));
    }
}

#[test]
fn import_local_recorder_leaving_a_camera_out_is_refused_and_keeps_its_analysis_items() {
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();

    let mut cfg = db.load().unwrap();
    cfg.server.footage = footage.clone();
    let mut db = db;
    db.import(&toml::to_string(&cfg).unwrap()).unwrap();

    let mut c = Control::open(dir.path()).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();

    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    let (front_id, yard_id) = c
        .authorized(Credential::Owner, "unix", |a| {
            let f = a.add_local_camera("front", None, main, sub, None)?;
            let y = a.add_local_camera("yard", None, main, sub, None)?;
            Ok((f, y))
        })
        .unwrap();

    let (zid, mid) = (id().unwrap(), id().unwrap());
    c.authorized(Credential::Owner, "unix", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            zone_json(&yard_id, "Lawn", json!(square_points()), json!([1])),
        )?;
        a.put_resource(
            ResourceKind::Mask,
            &mid,
            Condition::Create,
            mask_json(&yard_id, "Bushes", json!(square_points()), "motion"),
        )?;
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &yard_id,
            Condition::Match(1),
            json!({"schedule": "gate"}),
        )
    })
    .unwrap();

    // Legacy recorder TOML keeping only `front`, leaving `yard` out: refused even with `replace`, since an import
    // never removes a camera, and yard keeps its zone, mask and analysis settings.
    let mut legacy = db.load().unwrap();
    legacy.cameras = vec![recorder::Camera {
        id: "front".into(),
        main: recorder::Stream {
            url: main.into(),
            policy: Default::default(),
        },
        sub: recorder::Stream {
            url: sub.into(),
            policy: Default::default(),
        },
        policy: Default::default(),
    }];
    let legacy_toml = toml::to_string(&legacy).unwrap();

    let outcome = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&legacy_toml, true, 0)
        })
        .unwrap();
    assert_eq!(
        outcome,
        LocalImport::WouldRemoveCameras(vec!["yard".into()])
    );

    let remaining = c
        .read(Credential::Owner, "unix", |a| a.local_cameras())
        .unwrap();
    assert_eq!(remaining, vec!["front".to_owned(), "yard".to_owned()]);
    c.read(Credential::Owner, "unix", |a| {
        a.resource(ResourceKind::Camera, &front_id)?;
        a.resource(ResourceKind::Zone, &zid)?;
        a.resource(ResourceKind::Mask, &mid)?;
        a.resource(ResourceKind::CameraAnalysis, &yard_id)
    })
    .unwrap();
}

/// Each zone and mask check refuses with `invalid_value` and its own reason, through the real write.
#[test]
fn each_zone_and_mask_check_refuses_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (cam, other) = (id().unwrap(), id().unwrap());
    for (camera, name) in [(&cam, "Front"), (&other, "Back")] {
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Camera,
                camera,
                Condition::Create,
                camera_json(name),
            )
        })
        .unwrap();
    }
    let existing = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &existing,
            Condition::Create,
            zone_json(&cam, "Driveway", json!(square_points()), json!([1])),
        )
    })
    .unwrap();
    let square = json!(square_points());
    let refused =
        |c: &mut Control, kind: ResourceKind, item: &Id, condition: Condition, body: Value| match c
            .authorized(Credential::Owner, "local", |a| {
                a.put_resource(kind, item, condition, body.clone())
            }) {
            Err(e @ Error::Invalid { .. }) => {
                assert_eq!(e.code(), Some("invalid_value"));
                let Error::Invalid {
                    reason,
                    message,
                    field,
                } = e
                else {
                    unreachable!()
                };
                assert!(
                    !message.is_empty() && !message.contains("Driveway"),
                    "{message}"
                );
                (reason, field)
            }
            other => panic!("{body}: {other:?}"),
        };
    let polygon = |points: &[(f64, f64)]| {
        json!(
            points
                .iter()
                .map(|(x, y)| json!({"x": x, "y": y}))
                .collect::<Vec<_>>()
        )
    };
    let bowtie = polygon(&[(0.0, 0.0), (1.0, 1.0), (1.0, 0.0), (0.0, 1.0)]);
    let zone_cases = [
        (
            zone_json(&cam, "Bow", bowtie.clone(), json!([])),
            "crossing_edges",
            "polygon",
        ),
        (
            zone_json(&cam, "Two", polygon(&[(0.1, 0.1), (0.5, 0.5)]), json!([])),
            "too_few_points",
            "polygon",
        ),
        (
            zone_json(
                &cam,
                "Tiny",
                polygon(&[(0.5, 0.5), (0.505, 0.5), (0.5, 0.505)]),
                json!([]),
            ),
            "too_small",
            "polygon",
        ),
        (
            zone_json(
                &cam,
                "Out",
                polygon(&[(0.1, 0.1), (1.2, 0.1), (0.1, 0.9)]),
                json!([]),
            ),
            "out_of_range",
            "polygon",
        ),
        (
            zone_json(
                &cam,
                "Round",
                json!(
                    (0..65)
                        .map(|i| {
                            let t = i as f64 / 65.0 * std::f64::consts::TAU;
                            json!({"x": 0.5 + 0.4 * t.cos(), "y": 0.5 + 0.4 * t.sin()})
                        })
                        .collect::<Vec<_>>()
                ),
                json!([]),
            ),
            "too_many_points",
            "polygon",
        ),
        (
            zone_json(&cam, "   ", square.clone(), json!([])),
            "name_empty",
            "name",
        ),
        (
            zone_json(&cam, &"z".repeat(65), square.clone(), json!([])),
            "name_too_long",
            "name",
        ),
        (
            zone_json(&cam, "Drive\u{200B}way", square.clone(), json!([])),
            "name_unprintable",
            "name",
        ),
        (
            zone_json(&cam, " Driveway ", square.clone(), json!([])),
            "name_taken",
            "name",
        ),
        (
            zone_json(&cam, "Classes", square.clone(), json!([100])),
            "unknown_class",
            "classes",
        ),
        (
            zone_json(&cam, "Twice", square.clone(), json!([1, 1])),
            "duplicate_class",
            "classes",
        ),
        (
            zone_json(&id().unwrap(), "Nowhere", square.clone(), json!([])),
            "unknown_camera",
            "camera_id",
        ),
    ];
    for (body, reason, field) in zone_cases {
        let got = refused(
            &mut c,
            ResourceKind::Zone,
            &id().unwrap(),
            Condition::Create,
            body,
        );
        assert_eq!(got, (reason, Some(field.to_owned())), "{reason}");
    }
    // A zone never moves to another camera.
    let moved = zone_json(&other, "Driveway", square.clone(), json!([1]));
    assert_eq!(
        refused(
            &mut c,
            ResourceKind::Zone,
            &existing,
            Condition::Match(1),
            moved
        ),
        ("camera_changed", Some("camera_id".to_owned()))
    );
    // The crossing edges are named, numbered from 1 as the request's points.
    let Err(Error::Invalid { message, .. }) = c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &id().unwrap(),
            Condition::Create,
            zone_json(&cam, "Bow", bowtie.clone(), json!([])),
        )
    }) else {
        panic!("the bowtie was accepted")
    };
    assert!(
        message.contains("point 1 to point 2") && message.contains("point 3 to point 4"),
        "{message}"
    );
    // The closing point and repeats are dropped first, and the numbers still name the request's own points.
    let repeated = polygon(&[
        (0.1, 0.1),
        (0.1, 0.1),
        (0.5, 0.1),
        (0.5, 0.9),
        (0.9, 0.5),
        (0.1, 0.1),
    ]);
    let Err(Error::Invalid { message, .. }) = c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Zone,
            &id().unwrap(),
            Condition::Create,
            zone_json(&cam, "Repeat", repeated.clone(), json!([])),
        )
    }) else {
        panic!("the crossing outline was accepted")
    };
    assert!(
        message.contains("point 3 to point 4") && message.contains("point 5 to point 1"),
        "{message}"
    );

    // Masks take the same name and outline checks.
    let mask_cases = [
        (
            mask_json(&cam, "Bow", bowtie, "motion"),
            "crossing_edges",
            "polygon",
        ),
        (
            mask_json(&cam, "", square.clone(), "motion"),
            "name_empty",
            "name",
        ),
        (
            mask_json(&id().unwrap(), "Nowhere", square.clone(), "motion"),
            "unknown_camera",
            "camera_id",
        ),
    ];
    for (body, reason, field) in mask_cases {
        let got = refused(
            &mut c,
            ResourceKind::Mask,
            &id().unwrap(),
            Condition::Create,
            body,
        );
        assert_eq!(got, (reason, Some(field.to_owned())), "{reason}");
    }
    let mask = id().unwrap();
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(
            ResourceKind::Mask,
            &mask,
            Condition::Create,
            mask_json(&cam, "Tree", square.clone(), "motion"),
        )
    })
    .unwrap();
    assert_eq!(
        refused(
            &mut c,
            ResourceKind::Mask,
            &id().unwrap(),
            Condition::Create,
            mask_json(&cam, "Tree", square.clone(), "motion")
        ),
        ("name_taken", Some("name".to_owned()))
    );
    assert_eq!(
        refused(
            &mut c,
            ResourceKind::Mask,
            &mask,
            Condition::Match(1),
            mask_json(&other, "Tree", square.clone(), "motion")
        ),
        ("camera_changed", Some("camera_id".to_owned()))
    );

    // The cap per camera: 32 zones, then the 33rd is refused.
    for i in 1..32 {
        c.authorized(Credential::Owner, "local", |a| {
            a.put_resource(
                ResourceKind::Zone,
                &id().unwrap(),
                Condition::Create,
                zone_json(&cam, &format!("Zone {i}"), square.clone(), json!([])),
            )
        })
        .unwrap();
    }
    assert_eq!(
        refused(
            &mut c,
            ResourceKind::Zone,
            &id().unwrap(),
            Condition::Create,
            zone_json(&cam, "One more", square, json!([]))
        ),
        ("too_many_areas", None)
    );
}

/// An outline over the point limit is refused for its count without the pairwise crossing
/// scan, which runs only once the count and range checks have passed; a crossing outline still names its edges.
#[test]
fn the_crossing_scan_runs_only_after_the_point_limits() {
    let n = sw_geom::Polygon::MAX_POINTS + 1;
    // A convex outline of 65 points on a circle: nothing crosses.
    let round: Vec<sw_api::Point> = (0..n)
        .map(|i| {
            let a = i as f64 / n as f64 * std::f64::consts::TAU;
            sw_api::Point {
                x: 0.5 + 0.4 * a.cos(),
                y: 0.5 + 0.4 * a.sin(),
            }
        })
        .collect();
    let mut scans = 0;
    let refused = crate::policy::clean_polygon_with(&round, |points| {
        scans += 1;
        sw_geom::first_crossing(points)
    });
    assert!(
        matches!(
            refused,
            Err(Error::Invalid {
                reason: "too_many_points",
                ..
            })
        ),
        "{refused:?}"
    );
    assert_eq!(
        scans, 0,
        "the crossing scan ran on an outline over the limit"
    );

    let bowtie =
        [(0.1, 0.1), (0.9, 0.9), (0.9, 0.1), (0.1, 0.9)].map(|(x, y)| sw_api::Point { x, y });
    let mut scans = 0;
    let refused = crate::policy::clean_polygon_with(&bowtie, |points| {
        scans += 1;
        sw_geom::first_crossing(points)
    });
    let Err(Error::Invalid {
        reason: "crossing_edges",
        message,
        ..
    }) = refused
    else {
        panic!("{refused:?}");
    };
    assert_eq!(
        message,
        "The outline's edges cross or touch: the edge from point 1 to point 2 meets the edge from point 3 to point 4."
    );
    assert_eq!(scans, 1);
}

/// Settings from before the Neural Engine packages: the first start on a Mac with a Neural Engine moves them to it,
/// once, and a GPU chosen after that stays.
#[test]
fn a_stored_compute_moves_to_the_neural_engine_once() {
    for before in ["gpu", "all"] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Control::open(dir.path()).unwrap();
        let inst = c.installation().clone();
        // As an earlier version left it: the words it stored, and nothing recorded as done.
        let db = rusqlite::Connection::open(dir.path().join("config.db")).unwrap();
        let changed = db
            .execute(
                "UPDATE control_items SET value=json_set(value,'$.detector.compute',?1) WHERE kind='analysis'",
                [before],
            )
            .unwrap();
        assert_eq!(changed, 1);
        drop(db);
        let stored = |c: &mut Control| {
            c.authorized(Credential::Owner, "local", |a| {
                a.resource(ResourceKind::Analysis, &inst)
            })
            .unwrap()
        };
        let old = stored(&mut c);
        assert_eq!(old.value["detector"]["compute"], before);
        let adopt = |c: &mut Control| {
            c.authorized(Credential::Owner, "local", |a| a.settle_compute(true))
                .unwrap()
        };
        assert!(adopt(&mut c));
        let new = stored(&mut c);
        assert_eq!(new.value["detector"]["compute"], "ane");
        assert_eq!(u64::from(new.version), u64::from(old.version) + 1);
        assert_eq!(new.value["defaults"], old.value["defaults"]);

        c.authorized(Credential::Owner, "local", |a| {
            let mut put = new.value.clone();
            put.as_object_mut().unwrap().remove("models");
            put["detector"]["compute"] = json!("gpu");
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(u64::from(new.version)),
                put,
            )
        })
        .unwrap();
        assert!(!adopt(&mut c));
        assert_eq!(stored(&mut c).value["detector"]["compute"], "gpu");
    }
}

/// Without a Neural Engine nothing is chosen for the owner, but `all` is stored as the word clients know, whenever it
/// turns up.
#[test]
fn without_a_neural_engine_only_all_changes() {
    for (before, after) in [("all", "ane"), ("gpu", "gpu"), ("ane", "ane")] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Control::open(dir.path()).unwrap();
        let inst = c.installation().clone();
        for _ in 0..2 {
            let db = rusqlite::Connection::open(dir.path().join("config.db")).unwrap();
            db.execute(
                "UPDATE control_items SET value=json_set(value,'$.detector.compute',?1) WHERE kind='analysis'",
                [before],
            )
            .unwrap();
            drop(db);
            let (changed, now) = c
                .authorized(Credential::Owner, "local", |a| {
                    Ok((
                        a.settle_compute(false)?,
                        a.resource(ResourceKind::Analysis, &inst)?.value,
                    ))
                })
                .unwrap();
            assert_eq!(
                (changed, now["detector"]["compute"].as_str()),
                (before != after, Some(after))
            );
        }
        // The disk moved to a Mac that has one: its first start there still adopts it.
        c.authorized(Credential::Owner, "local", |a| {
            assert_eq!(a.settle_compute(true)?, after == "gpu");
            Ok(())
        })
        .unwrap();
    }
}

/// A new database has the Neural Engine already: nothing changes, and a GPU chosen afterwards stays at the next start.
#[test]
fn a_new_database_starts_on_the_neural_engine_and_a_client_may_still_send_all() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let inst = c.installation().clone();
    let first = c
        .authorized(Credential::Owner, "local", |a| {
            assert!(!a.settle_compute(true)?);
            a.resource(ResourceKind::Analysis, &inst)
        })
        .unwrap();
    assert_eq!(first.value["detector"]["compute"], "ane");
    for (sent, kept) in [("gpu", "gpu"), ("all", "ane")] {
        c.authorized(Credential::Owner, "local", |a| {
            let now = a.resource(ResourceKind::Analysis, &inst)?;
            let mut put = now.value.clone();
            put.as_object_mut().unwrap().remove("models");
            put["detector"]["compute"] = json!(sent);
            a.put_resource(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(u64::from(now.version)),
                put,
            )?;
            assert!(!a.settle_compute(true)?);
            assert_eq!(
                a.resource(ResourceKind::Analysis, &inst)?.value["detector"]["compute"],
                kept
            );
            Ok(())
        })
        .unwrap();
    }
}

/// The server's own move to another version replaces the chosen one only while it is still that one, and only the server
/// may do it.
#[test]
fn the_chosen_model_follows_the_version_that_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let inst = c.installation().clone();
    let follow = |c: &mut Control, from: &str, to: &str| {
        c.authorized(Credential::Owner, "local", |a| {
            let before = u64::from(a.resource(ResourceKind::Analysis, &inst)?.version);
            let changed = a.follow_model(from, to)?;
            let now = a.resource(ResourceKind::Analysis, &inst)?;
            assert_eq!(u64::from(now.version), before + u64::from(changed));
            Ok((changed, now.value["detector"]["model"].clone()))
        })
        .unwrap()
    };
    // Unset stays unset.
    assert_eq!(follow(&mut c, "m@1", "m@2"), (false, Value::Null));
    let db = rusqlite::Connection::open(dir.path().join("config.db")).unwrap();
    db.execute(
        "UPDATE control_items SET value=json_set(value,'$.detector.model','m@1') WHERE kind='analysis'",
        [],
    )
    .unwrap();
    drop(db);
    assert_eq!(follow(&mut c, "m@1", "m@2"), (true, json!("m@2")));
    assert_eq!(follow(&mut c, "m@1", "m@3"), (false, json!("m@2")));
    assert_eq!(follow(&mut c, "m@2", "m@2"), (false, json!("m@2")));
    let refused = c.authorized(bearer(&admin), "local", |a| a.follow_model("m@2", "m@3"));
    assert!(matches!(refused, Err(Error::Rule("forbidden"))));
}
