//! Zone `left_objects` switch, mask refusal, backups (schema 0, 1, 2), import preview, and settings copy.
use super::*;
use serde_json::{Value, json};
use sw_api::{CopySettings, ImportPart, PutTarget, Section, Zone};

fn open() -> (tempfile::TempDir, Control) {
    let dir = tempfile::tempdir().unwrap();
    let c = Control::open(dir.path()).unwrap();
    (dir, c)
}

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn add_camera(c: &mut Control, name: &str) -> Id {
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({
                "name": name,
                "enabled": true,
                "endpoints": {"main": "rtsp://127.0.0.1/main", "sub": null},
                "settings": {"main": [], "sub": []}
            }),
        )
    })
    .unwrap();
    camera
}

fn square() -> Value {
    json!([
        {"x": 0.1, "y": 0.1},
        {"x": 0.5, "y": 0.1},
        {"x": 0.5, "y": 0.5},
        {"x": 0.1, "y": 0.5}
    ])
}

#[test]
fn zone_left_objects_defaults_false_toggles_and_is_refused_on_masks() {
    let (_dir, mut c) = open();
    let cam = add_camera(&mut c, "Porch");
    let zid = id().unwrap();
    let mid = id().unwrap();

    // Omitting left_objects defaults to false.
    let created = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            json!({
                "camera_id": cam,
                "name": "Porch mat",
                "polygon": square(),
                "classes": []
            }),
        )
    })
    .unwrap();
    let z: Zone = serde_json::from_value(created.value).unwrap();
    assert!(!z.left_objects);

    // Turning left_objects on persists and reads back true.
    let updated = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Match(created.version.into()),
            json!({
                "camera_id": cam,
                "name": "Porch mat",
                "polygon": square(),
                "classes": [],
                "left_objects": true
            }),
        )
    })
    .unwrap();
    let z: Zone = serde_json::from_value(updated.value).unwrap();
    assert!(z.left_objects);

    // Mask refuses left_objects with malformed.
    let err = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Mask,
            &mid,
            Condition::Create,
            json!({
                "camera_id": cam,
                "name": "Tree",
                "polygon": square(),
                "applies_to": "motion",
                "left_objects": true
            }),
        )
    })
    .unwrap_err();
    assert!(matches!(err, Error::Rule("malformed")), "got {err:?}");
}

#[test]
fn pre_lo1a_zone_without_left_objects_reads_back_with_false() {
    let (_dir, mut c) = open();
    let cam = add_camera(&mut c, "Porch");
    let zid = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            json!({
                "camera_id": cam,
                "name": "Legacy",
                "polygon": square(),
                "classes": []
            }),
        )
    })
    .unwrap();

    // Simulate a stored JSON row from before left objects, lacking the `left_objects` key.
    c.db.execute(
        "UPDATE control_items SET value = json_remove(value, '$.left_objects') WHERE kind = 'zone' AND id = ?",
        [zid.as_str()],
    )
    .unwrap();

    let item = owner(&mut c, |a| a.resource(ResourceKind::Zone, &zid)).unwrap();
    assert_eq!(item.value["left_objects"], json!(false));

    let snap = owner(&mut c, |a| a.snapshot(200, None)).unwrap();
    let zone_entry = snap
        .items
        .iter()
        .find(|e| e.id == zid)
        .expect("zone in mirror snapshot");
    let data = serde_json::to_value(&zone_entry.resource).unwrap();
    assert_eq!(data["data"]["left_objects"], json!(false));
}

#[test]
fn backups_keep_left_objects_in_schema_2_only_and_refuse_it_in_schemas_0_and_1() {
    let (_dir, mut c) = open();
    let cam = add_camera(&mut c, "Porch");
    let zid = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            json!({
                "camera_id": cam,
                "name": "Porch",
                "polygon": square(),
                "classes": [],
                "left_objects": true
            }),
        )
    })
    .unwrap();

    // Schema 2 export carries left_objects = true.
    let (v2, text2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let doc2: toml::Table = toml::from_str(&text2).unwrap();
    assert_eq!(
        doc2["zones"][zid.as_str()]["left_objects"].as_bool(),
        Some(true),
        "schema 2 export must carry left_objects"
    );

    // Schema 0 and 1 exports drop left_objects.
    for schema in [0u8, 1u8] {
        let (_, text) = owner(&mut c, |a| a.export_config_schema(schema)).unwrap();
        let doc: toml::Table = toml::from_str(&text).unwrap();
        assert!(
            doc["zones"][zid.as_str()].get("left_objects").is_none(),
            "schema {schema} export must omit left_objects"
        );

        // Importing schema 0 or 1 with left_objects is refused as malformed naming the field.
        let mut bad = doc.clone();
        bad["zones"][zid.as_str()]
            .as_table_mut()
            .unwrap()
            .insert("left_objects".into(), toml::Value::Boolean(true));
        let bad_toml = toml::to_string_pretty(&bad).unwrap();
        let err = owner(&mut c, |a| {
            a.import_config(Condition::Match(v2.into()), &bad_toml)
        })
        .unwrap_err();
        match err {
            Error::Detail {
                code: "malformed",
                field: Some(ref f),
                ..
            } if f == &format!("zones.{}.left_objects", zid.as_str()) => {}
            other => panic!(
                "schema {schema} import with left_objects should fail malformed, got {other:?}"
            ),
        }
    }

    // Importing a schema 2 document that omits left_objects on an existing zone keeps its value (true).
    let mut omitted = doc2.clone();
    omitted["zones"][zid.as_str()]
        .as_table_mut()
        .unwrap()
        .remove("left_objects");
    let omitted_toml = toml::to_string_pretty(&omitted).unwrap();
    owner(&mut c, |a| {
        a.import_config(Condition::Match(v2.into()), &omitted_toml)
    })
    .unwrap();
    let kept = owner(&mut c, |a| a.resource(ResourceKind::Zone, &zid)).unwrap();
    assert_eq!(kept.value["left_objects"], json!(true));

    // Import preview reports ImportPart::LeftObjects when only left_objects changes.
    let (v3, text3) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let mut toggled: toml::Table = toml::from_str(&text3).unwrap();
    toggled["zones"][zid.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("left_objects".into(), toml::Value::Boolean(false));
    let toggled_toml = toml::to_string_pretty(&toggled).unwrap();
    let preview = owner(&mut c, |a| {
        a.import_preview(
            Condition::Match(v3.into()),
            &toggled_toml,
            Receipt {
                key: &id().unwrap(),
                method: "POST",
                target: "/v0/config/import-preview",
                content_type: "application/toml",
                body: toggled_toml.as_bytes(),
            },
            |_, _| Ok(Dropping::Free),
            None,
        )
    })
    .unwrap();
    assert!(preview.blockers.is_empty());
    assert_eq!(preview.changes.zones.len(), 1);
    assert_eq!(
        preview.changes.zones[0].parts,
        vec![ImportPart::LeftObjects]
    );

    // Importing the toggled schema 2 file turns left_objects off.
    owner(&mut c, |a| {
        a.import_config(Condition::Match(v3.into()), &toggled_toml)
    })
    .unwrap();
    let after = owner(&mut c, |a| a.resource(ResourceKind::Zone, &zid)).unwrap();
    assert_eq!(after.value["left_objects"], json!(false));
}

#[test]
fn settings_copy_preserves_zone_left_objects() {
    let (_dir, mut c) = open();
    let src = add_camera(&mut c, "Front");
    let dst = add_camera(&mut c, "Back");
    let zid = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zid,
            Condition::Create,
            json!({
                "camera_id": dst,
                "name": "Back porch",
                "polygon": square(),
                "classes": [],
                "left_objects": true
            }),
        )
    })
    .unwrap();

    let src_v = owner(&mut c, |a| a.resource(ResourceKind::Camera, &src))
        .unwrap()
        .version;
    let dst_v = owner(&mut c, |a| a.resource(ResourceKind::Camera, &dst))
        .unwrap()
        .version;
    let key = id().unwrap();
    owner(&mut c, |a| {
        a.copy_settings(
            CopySettings {
                source: PutTarget {
                    camera_id: src.clone(),
                    version: src_v,
                },
                targets: vec![PutTarget {
                    camera_id: dst.clone(),
                    version: dst_v,
                }],
                sections: vec![Section::Recording],
            },
            Receipt {
                key: &key,
                method: "POST",
                target: "/v0/settings/copy",
                content_type: "application/json",
                body: b"copy-lo1a",
            },
        )
    })
    .unwrap();

    let zone = owner(&mut c, |a| a.resource(ResourceKind::Zone, &zid)).unwrap();
    assert_eq!(zone.value["left_objects"], json!(true));
}
