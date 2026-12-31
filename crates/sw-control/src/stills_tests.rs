//! The stills cadence and the stills space cap in the control database: the effective view's
//! sources and versions, the `?fields=preview` opt-in and what a PUT without it keeps, validation, and
//! backups of every schema.
use super::*;
use serde_json::{Value, json};
use sw_api::Item;

fn open() -> (tempfile::TempDir, Control) {
    let dir = tempfile::tempdir().unwrap();
    let c = Control::open(dir.path()).unwrap();
    (dir, c)
}

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn add_camera(c: &mut Control) -> Id {
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({"name":"Porch","enabled":true,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    camera
}

fn item(c: &mut Control, kind: ResourceKind, id: &Id) -> Item<Value> {
    owner(c, |a| a.resource(kind, id)).unwrap()
}

fn analysis(c: &mut Control) -> Item<Value> {
    let installation = c.installation().clone();
    item(c, ResourceKind::Analysis, &installation)
}

/// PUT /analysis with `body` at the item's current version.
fn put_analysis(c: &mut Control, body: Value, preview: bool) -> Result<Item<Value>> {
    let current = analysis(c);
    let installation = c.installation().clone();
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::Analysis,
            &installation,
            Condition::Match(current.version.into()),
            body,
            AnalysisFields {
                preview,
                ..AnalysisFields::default()
            },
        )
    })
}

/// PUT /cameras/{id}/analysis with `body` at the item's current version.
fn put_camera(c: &mut Control, camera: &Id, body: Value, preview: bool) -> Result<Item<Value>> {
    let current = item(c, ResourceKind::CameraAnalysis, camera);
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::CameraAnalysis,
            camera,
            Condition::Match(current.version.into()),
            body,
            AnalysisFields {
                preview,
                ..AnalysisFields::default()
            },
        )
    })
}

/// The body of a PUT /analysis echoing what GET gives, with `edit` applied.
fn echoed(c: &mut Control, edit: impl FnOnce(&mut Value)) -> Value {
    let mut body = analysis(c).value;
    body.as_object_mut().unwrap().remove("models");
    edit(&mut body);
    body
}

/// Every 30 s by default, 5 GB, and every 5 s on `camera`, written with the opt-in.
fn set_stills(c: &mut Control, camera: &Id) {
    let body = echoed(c, |b| {
        b["preview_max_bytes"] = json!(5_000_000_000u64);
        b["defaults"]["preview_every_us"] = json!(30_000_000);
    });
    put_analysis(c, body, true).unwrap();
    put_camera(
        c,
        camera,
        json!({"schedule": "gate", "preview_every_us": 5_000_000}),
        true,
    )
    .unwrap();
}

fn stills(c: &mut Control, camera: &Id) -> (Value, Value, Value) {
    let a = analysis(c).value;
    let own = item(c, ResourceKind::CameraAnalysis, camera).value;
    (
        a["preview_max_bytes"].clone(),
        a["defaults"]["preview_every_us"].clone(),
        own.get("preview_every_us").cloned().unwrap_or(Value::Null),
    )
}

#[test]
fn a_new_server_has_the_stills_fields_at_their_defaults() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let a = analysis(&mut c);
    assert_eq!(a.value["preview_max_bytes"], 20_000_000_000u64);
    assert_eq!(a.value["defaults"]["preview_every_us"], 10_000_000);
    let eff = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert_eq!(u64::from(eff.values.preview_every_us), 10_000_000);
    assert!(eff.values.preview);
}

#[test]
fn the_effective_view_gives_each_source_and_the_versions_it_came_from() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_stills(&mut c, &camera);
    let eff = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert_eq!(u64::from(eff.values.preview_every_us), 5_000_000);
    assert_eq!(eff.sources["preview_every_us"], "camera");
    assert_eq!(eff.sources["preview"], "server");
    assert_eq!(eff.sources["schedule"], "camera");
    assert_eq!(eff.analysis_version, analysis(&mut c).version);
    assert_eq!(
        eff.camera_analysis_version,
        item(&mut c, ResourceKind::CameraAnalysis, &camera).version
    );
    // Each version moves with its own item only.
    put_camera(&mut c, &camera, json!({}), true).unwrap();
    let after = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert_eq!(after.analysis_version, eff.analysis_version);
    assert_eq!(
        u64::from(after.camera_analysis_version),
        u64::from(eff.camera_analysis_version) + 1
    );
    assert_eq!(u64::from(after.values.preview_every_us), 30_000_000);
    assert_eq!(after.sources["preview_every_us"], "server");
}

#[test]
fn a_put_without_the_opt_in_keeps_both_values_and_ignores_echoed_ones() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_stills(&mut c, &camera);
    let set = stills(&mut c, &camera);
    // Echoed with other values: ignored, while the rest of the body is written.
    let body = echoed(&mut c, |b| {
        b["preview_max_bytes"] = json!(9_000_000_000u64);
        b["defaults"]["preview_every_us"] = json!(60_000_000);
        b["detector"]["compute"] = json!("gpu");
    });
    let written = put_analysis(&mut c, body, false).unwrap();
    assert_eq!(written.value["detector"]["compute"], "gpu");
    assert_eq!(stills(&mut c, &camera), set);
    // Left out (an older client's body): kept.
    let body = echoed(&mut c, |b| {
        b.as_object_mut().unwrap().remove("preview_max_bytes");
        b["defaults"]
            .as_object_mut()
            .unwrap()
            .remove("preview_every_us");
        b["detector"]["compute"] = json!("all");
    });
    put_analysis(&mut c, body, false).unwrap();
    assert_eq!(stills(&mut c, &camera), set);
    // A camera's PUT without the opt-in keeps its cadence whether it leaves it out or echoes another.
    put_camera(&mut c, &camera, json!({"schedule": "always-10"}), false).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"schedule": "always-10", "preview_every_us": 5_000_000})
    );
    put_camera(
        &mut c,
        &camera,
        json!({"preview_every_us": 60_000_000}),
        false,
    )
    .unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"preview_every_us": 5_000_000})
    );
    // An echoed value is ignored before the body is checked, so one this server would refuse does no harm.
    put_camera(
        &mut c,
        &camera,
        json!({"preview_every_us": 7_000_000}),
        false,
    )
    .unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"preview_every_us": 5_000_000})
    );
    // A camera without its own cadence gets none from an echo.
    let other = add_camera(&mut c);
    put_camera(
        &mut c,
        &other,
        json!({"preview_every_us": 60_000_000, "preview": false}),
        false,
    )
    .unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &other).value,
        json!({"preview": false})
    );
    // put_resource is a write without the opt-in.
    let current = item(&mut c, ResourceKind::CameraAnalysis, &camera);
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::CameraAnalysis,
            &camera,
            Condition::Match(current.version.into()),
            json!({}),
        )
    })
    .unwrap();
    assert_eq!(stills(&mut c, &camera), set);
}

#[test]
fn a_put_with_the_opt_in_writes_both_and_clears_a_left_out_override() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_stills(&mut c, &camera);
    assert_eq!(
        stills(&mut c, &camera),
        (json!(5_000_000_000u64), json!(30_000_000), json!(5_000_000))
    );
    // The camera's PUT is its whole override set: leaving the cadence out clears it.
    put_camera(&mut c, &camera, json!({"schedule": "gate"}), true).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"schedule": "gate"})
    );
    // PUT /analysis with the opt-in must carry both.
    for (pointer, field) in [
        ("preview_max_bytes", "preview_max_bytes"),
        ("defaults", "defaults.preview_every_us"),
    ] {
        let body = echoed(&mut c, |b| {
            if pointer == "defaults" {
                b["defaults"]
                    .as_object_mut()
                    .unwrap()
                    .remove("preview_every_us");
            } else {
                b.as_object_mut().unwrap().remove(pointer);
            }
        });
        match put_analysis(&mut c, body, true) {
            Err(Error::Detail {
                code: "malformed",
                field: f,
                ..
            }) => assert_eq!(f.as_deref(), Some(field)),
            other => panic!("{field}: {other:?}"),
        }
    }
    // Off, then back on: `preview` stays its own switch and the cadence is kept for later.
    put_camera(&mut c, &camera, json!({"preview": false}), false).unwrap();
    let eff = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert!(!eff.values.preview);
    assert_eq!(u64::from(eff.values.preview_every_us), 30_000_000);
}

#[test]
fn the_cadence_and_the_cap_are_checked() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    for every in [
        json!(0),
        json!(7_000_000),
        json!(10_000_000.5),
        json!(-5_000_000),
        json!("10s"),
    ] {
        assert!(
            matches!(
                put_camera(&mut c, &camera, json!({"preview_every_us": every}), true),
                Err(Error::Rule("invalid_value"))
            ),
            "{every}"
        );
        let body = echoed(&mut c, |b| {
            b["defaults"]["preview_every_us"] = every.clone()
        });
        assert!(put_analysis(&mut c, body, true).is_err(), "{every}");
    }
    for every in sw_api::PREVIEW_EVERY_US {
        put_camera(&mut c, &camera, json!({"preview_every_us": every}), true).unwrap();
    }
    let below = echoed(&mut c, |b| b["preview_max_bytes"] = json!(999_999_999));
    assert!(matches!(
        put_analysis(&mut c, below, true),
        Err(Error::Rule("invalid_value"))
    ));
    let least = echoed(&mut c, |b| b["preview_max_bytes"] = json!(1_000_000_000));
    put_analysis(&mut c, least, true).unwrap();
    assert_eq!(analysis(&mut c).value["preview_max_bytes"], 1_000_000_000);
}

/// With the opt-in, `null` is no number: the cap (or the defaults' cadence) is refused as a missing
/// one is, naming the field, and the cap and the item's version stay as they were. A number still works.
#[test]
fn an_opted_put_refuses_null_for_the_stills_fields() {
    let (_dir, mut c) = open();
    let before = analysis(&mut c);
    for (edit, field) in [
        (
            (|b: &mut Value| b["preview_max_bytes"] = Value::Null) as fn(&mut Value),
            "preview_max_bytes",
        ),
        (
            |b: &mut Value| b["defaults"]["preview_every_us"] = Value::Null,
            "defaults.preview_every_us",
        ),
    ] {
        let body = echoed(&mut c, edit);
        match put_analysis(&mut c, body, true) {
            Err(Error::Detail {
                code: "malformed",
                field: Some(named),
                message,
            }) => {
                assert_eq!(named, field);
                assert!(!message.contains("null"), "{message}");
            }
            other => panic!("{field}: {other:?}"),
        }
        let after = analysis(&mut c);
        assert_eq!(after.version, before.version, "{field}");
        assert_eq!(after.value, before.value, "{field}");
    }
    let body = echoed(&mut c, |b| b["preview_max_bytes"] = json!(3_000_000_000u64));
    let written = put_analysis(&mut c, body, true).unwrap();
    assert_eq!(written.value["preview_max_bytes"], 3_000_000_000u64);
    assert_eq!(u64::from(written.version), u64::from(before.version) + 1);
}

fn export(c: &mut Control, schema: u8) -> (u64, String) {
    let (version, text) = owner(c, |a| a.export_config_schema(schema)).unwrap();
    (version.into(), text)
}

fn import(c: &mut Control, text: &str) -> Result<(sw_api::Version, String)> {
    owner(c, |a| {
        let version = a.config_version()?;
        a.import_config(Condition::Match(version), text)
    })
}

#[test]
fn schema_2_exports_the_stills_fields_and_schemas_0_and_1_leave_them_out() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_stills(&mut c, &camera);
    let (_, text) = export(&mut c, 2);
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(
        table["analysis"]["preview_max_bytes"].as_integer(),
        Some(5_000_000_000)
    );
    assert_eq!(
        table["analysis"]["defaults"]["preview_every_us"].as_integer(),
        Some(30_000_000)
    );
    assert_eq!(
        table["camera_analysis"][camera.as_str()]["preview_every_us"].as_integer(),
        Some(5_000_000)
    );
    for schema in [0, 1] {
        let (_, text) = export(&mut c, schema);
        assert!(!text.contains("preview_max_bytes"), "{schema}: {text}");
        assert!(!text.contains("preview_every_us"), "{schema}: {text}");
        let table: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(
            table["camera_analysis"][camera.as_str()]["schedule"].as_str(),
            Some("gate")
        );
    }
    // A camera whose only override is its cadence has no entry in a schema 0 export.
    put_camera(
        &mut c,
        &camera,
        json!({"preview_every_us": 5_000_000}),
        true,
    )
    .unwrap();
    let (_, text) = export(&mut c, 0);
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert!(table.get("camera_analysis").is_none(), "{text}");
    // The CLI's configuration file is a schema 0 document too.
    let local = owner(&mut c, |a| a.export_local_config()).unwrap();
    assert!(!local.contains("preview_"), "{local}");
}

#[test]
fn an_import_that_leaves_the_stills_fields_out_keeps_them() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    // The files have an entry for the camera, so it is the camera's whole override set.
    put_camera(&mut c, &camera, json!({"schedule": "always-10"}), false).unwrap();
    let (_, schema_0) = export(&mut c, 0);
    let (_, schema_1) = export(&mut c, 1);
    let (_, schema_2) = export(&mut c, 2);
    let mut without: toml::Table = toml::from_str(&schema_2).unwrap();
    super::stills::strip(&mut without);
    let schema_2_without = toml::to_string(&without).unwrap();
    set_stills(&mut c, &camera);
    let set = stills(&mut c, &camera);
    for (name, file) in [
        ("schema 0", &schema_0),
        ("schema 1", &schema_1),
        ("schema 2 without them", &schema_2_without),
    ] {
        import(&mut c, file).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(stills(&mut c, &camera), set, "{name}");
        // The rest of the file is applied: the camera's schedule is the file's again.
        assert_eq!(
            item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
            json!({"schedule": "always-10", "preview_every_us": 5_000_000}),
            "{name}"
        );
        put_camera(
            &mut c,
            &camera,
            json!({"schedule": "gate", "preview_every_us": 5_000_000}),
            true,
        )
        .unwrap();
    }
    // A schema 2 file with them sets them: here, back to the defaults it was exported with. Its entry for the camera
    // has no cadence, and an import has no explicit clear, so the camera keeps its own.
    import(&mut c, &schema_2).unwrap();
    assert_eq!(
        stills(&mut c, &camera),
        (
            json!(20_000_000_000u64),
            json!(10_000_000),
            json!(5_000_000)
        )
    );
    // And an export of the server imported into it changes nothing.
    set_stills(&mut c, &camera);
    let before = (
        analysis(&mut c),
        item(&mut c, ResourceKind::CameraAnalysis, &camera),
    );
    let (_, again) = export(&mut c, 2);
    import(&mut c, &again).unwrap();
    assert_eq!(analysis(&mut c).version, before.0.version);
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).version,
        before.1.version
    );
    // An entry holding only the cadence is still the camera's whole override set: it sets the cadence and clears the
    // rest. An empty entry clears every override but the cadence, which it leaves out and so keeps.
    let mut doc: toml::Table = toml::from_str(&again).unwrap();
    let entries = doc["camera_analysis"].as_table_mut().unwrap();
    entries.insert(
        camera.as_str().into(),
        toml::Value::Table(toml::Table::from_iter([(
            "preview_every_us".to_owned(),
            toml::Value::Integer(60_000_000),
        )])),
    );
    import(&mut c, &toml::to_string(&doc).unwrap()).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"preview_every_us": 60_000_000})
    );
    put_camera(
        &mut c,
        &camera,
        json!({"schedule": "gate", "preview_every_us": 5_000_000}),
        true,
    )
    .unwrap();
    let entries = doc["camera_analysis"].as_table_mut().unwrap();
    entries.insert(
        camera.as_str().into(),
        toml::Value::Table(toml::Table::new()),
    );
    import(&mut c, &toml::to_string(&doc).unwrap()).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"preview_every_us": 5_000_000})
    );
}

/// The import preview lists a stills change where it belongs and warns of nothing ignored.
#[test]
fn the_import_preview_lists_the_stills_changes_and_ignores_nothing() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let (version, before) = export(&mut c, 2);
    let mut doc: toml::Table = toml::from_str(&before).unwrap();
    doc["analysis"].as_table_mut().unwrap().insert(
        "preview_max_bytes".into(),
        toml::Value::Integer(3_000_000_000),
    );
    doc.entry("camera_analysis")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .unwrap()
        .insert(
            camera.as_str().into(),
            toml::Value::Table(toml::Table::from_iter([(
                "preview_every_us".to_owned(),
                toml::Value::Integer(60_000_000),
            )])),
        );
    let key = id().unwrap();
    let text = toml::to_string(&doc).unwrap();
    let answer = owner(&mut c, |a| {
        a.import_preview(
            Condition::Match(version),
            &text,
            Receipt {
                key: &key,
                method: "POST",
                target: "/v0/config/import-preview",
                content_type: "application/toml",
                body: text.as_bytes(),
            },
            |_, _| Ok(crate::Dropping::Free),
            None,
        )
    })
    .unwrap();
    assert!(answer.warnings.is_empty(), "{:?}", answer.warnings);
    assert_eq!(
        answer.changes.detection,
        vec![sw_api::ImportPart::StillsSpace]
    );
    assert_eq!(answer.changes.cameras.len(), 1);
    assert_eq!(
        answer.changes.cameras[0].parts,
        vec![sw_api::ImportPart::Detection]
    );
}

/// The preview follows the import: a schema 2 file that leaves the stills fields out (an older server's) keeps them,
/// so it shows no change to them.
#[test]
fn the_import_preview_shows_no_change_for_stills_fields_left_out() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_stills(&mut c, &camera);
    let (version, text) = export(&mut c, 2);
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    super::stills::strip(&mut doc);
    // The camera's entry keeps its schedule, so it stays in the file without its cadence.
    assert!(doc["camera_analysis"].get(camera.as_str()).is_some());
    let text = toml::to_string(&doc).unwrap();
    let key = id().unwrap();
    let answer = owner(&mut c, |a| {
        a.import_preview(
            Condition::Match(version),
            &text,
            Receipt {
                key: &key,
                method: "POST",
                target: "/v0/config/import-preview",
                content_type: "application/toml",
                body: text.as_bytes(),
            },
            |_, _| Ok(crate::Dropping::Free),
            None,
        )
    })
    .unwrap();
    assert!(answer.blockers.is_empty(), "{:?}", answer.blockers);
    assert!(answer.warnings.is_empty(), "{:?}", answer.warnings);
    assert!(
        answer.changes.detection.is_empty(),
        "{:?}",
        answer.changes.detection
    );
    assert!(
        answer.changes.cameras.is_empty(),
        "{:?}",
        answer.changes.cameras
    );
}
