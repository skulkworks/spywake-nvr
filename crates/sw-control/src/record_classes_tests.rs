//! Which recognised things start a recording in the control database: the value and its validation, the
//! `?fields=record_classes` opt-in and what a PUT without it keeps, the effective view, and backups of every schema.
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

const OPTED: AnalysisFields = AnalysisFields {
    preview: false,
    record_classes: true,
    timed_stills: false,
    search: false,
};
const NOT_OPTED: AnalysisFields = AnalysisFields {
    preview: false,
    record_classes: false,
    timed_stills: false,
    search: false,
};

/// PUT /analysis with `body` at the item's current version.
fn put_analysis(c: &mut Control, body: Value, fields: AnalysisFields) -> Result<Item<Value>> {
    let current = analysis(c);
    let installation = c.installation().clone();
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::Analysis,
            &installation,
            Condition::Match(current.version.into()),
            body,
            fields,
        )
    })
}

/// PUT /cameras/{id}/analysis with `body` at the item's current version.
fn put_camera(
    c: &mut Control,
    camera: &Id,
    body: Value,
    fields: AnalysisFields,
) -> Result<Item<Value>> {
    let current = item(c, ResourceKind::CameraAnalysis, camera);
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::CameraAnalysis,
            camera,
            Condition::Match(current.version.into()),
            body,
            fields,
        )
    })
}

/// The body of a PUT /analysis echoing what GET gives, with the defaults' `record_classes` set to `record`.
fn defaults_with(c: &mut Control, record: Value) -> Value {
    let mut body = analysis(c).value;
    body.as_object_mut().unwrap().remove("models");
    body["defaults"]["record_classes"] = record;
    body
}

/// The defaults' value and the camera's own (absent as `"absent"`).
fn record(c: &mut Control, camera: &Id) -> (Value, Value) {
    let a = analysis(c).value;
    let own = item(c, ResourceKind::CameraAnalysis, camera).value;
    (
        a["defaults"]
            .get("record_classes")
            .cloned()
            .unwrap_or(Value::Null),
        own.get("record_classes")
            .cloned()
            .unwrap_or(json!("absent")),
    )
}

/// People and vehicles by default; anything recognised on `camera`, which also looks only when something moves.
fn set_record(c: &mut Control, camera: &Id) {
    let body = defaults_with(c, json!([1, 2]));
    put_analysis(c, body, OPTED).unwrap();
    put_camera(
        c,
        camera,
        json!({"schedule": "gate", "record_classes": null}),
        OPTED,
    )
    .unwrap();
}

#[test]
fn the_opt_in_parses_each_field_once_in_any_order() {
    let parse = AnalysisFields::parse;
    assert_eq!(parse(None).unwrap(), AnalysisFields::default());
    assert_eq!(parse(Some("record_classes")).unwrap(), OPTED);
    let both = AnalysisFields {
        preview: true,
        record_classes: true,
        timed_stills: false,
        search: false,
    };
    assert_eq!(parse(Some("preview,record_classes")).unwrap(), both);
    assert_eq!(parse(Some("record_classes,preview")).unwrap(), both);
    for bad in [
        "",
        "record",
        "preview,",
        "preview record_classes",
        "Preview",
    ] {
        assert!(
            matches!(parse(Some(bad)), Err(Error::Rule("malformed"))),
            "{bad:?}"
        );
    }
}

#[test]
fn a_new_server_records_anything_recognised_and_the_effective_view_says_where_it_comes_from() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let eff = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert_eq!(eff.values.record_classes, None);
    assert_eq!(eff.sources["record_classes"], "server");

    set_record(&mut c, &camera);
    assert_eq!(record(&mut c, &camera), (json!([1, 2]), Value::Null));
    let eff = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert_eq!(eff.values.record_classes, None, "the camera's own null");
    assert_eq!(eff.sources["record_classes"], "camera");
    // Use default: the camera's PUT with the opt-in, leaving it out.
    put_camera(&mut c, &camera, json!({"schedule": "gate"}), OPTED).unwrap();
    let eff = owner(&mut c, |x| x.effective_analysis(&camera)).unwrap();
    assert_eq!(eff.values.record_classes, Some(vec![1, 2]));
    assert_eq!(eff.sources["record_classes"], "server");
}

#[test]
fn a_put_without_the_opt_in_keeps_the_value_and_ignores_an_echoed_one() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_record(&mut c, &camera);
    let set = record(&mut c, &camera);
    // Echoed with another value: ignored, while the rest is written.
    let mut body = defaults_with(&mut c, json!([3]));
    body["detector"]["compute"] = json!("gpu");
    let written = put_analysis(&mut c, body, NOT_OPTED).unwrap();
    assert_eq!(written.value["detector"]["compute"], "gpu");
    assert_eq!(record(&mut c, &camera), set);
    // Left out (an older client's body): kept.
    let mut body = defaults_with(&mut c, Value::Null);
    body["defaults"]
        .as_object_mut()
        .unwrap()
        .remove("record_classes");
    put_analysis(&mut c, body, NOT_OPTED).unwrap();
    assert_eq!(record(&mut c, &camera), set);
    // A camera's PUT without the opt-in keeps its own whether it leaves it out or echoes another.
    put_camera(&mut c, &camera, json!({"schedule": "always-10"}), NOT_OPTED).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"schedule": "always-10", "record_classes": null})
    );
    put_camera(&mut c, &camera, json!({"record_classes": [302]}), NOT_OPTED).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({"record_classes": null})
    );
    // A camera without its own gets none from a PUT that sends one without the opt-in.
    put_camera(&mut c, &camera, json!({}), OPTED).unwrap();
    put_camera(&mut c, &camera, json!({"record_classes": []}), NOT_OPTED).unwrap();
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
        json!({})
    );
}

#[test]
fn a_put_with_the_opt_in_writes_it_and_needs_the_defaults_value() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    for value in [json!([302]), json!([]), Value::Null, json!([1, 2, 303])] {
        let body = defaults_with(&mut c, value.clone());
        put_analysis(&mut c, body, OPTED).unwrap();
        assert_eq!(analysis(&mut c).value["defaults"]["record_classes"], value);
        put_camera(&mut c, &camera, json!({"record_classes": value}), OPTED).unwrap();
        assert_eq!(record(&mut c, &camera).1, value);
    }
    // With the opt-in, PUT /analysis must carry it.
    let mut body = defaults_with(&mut c, Value::Null);
    body["defaults"]
        .as_object_mut()
        .unwrap()
        .remove("record_classes");
    match put_analysis(&mut c, body, OPTED) {
        Err(Error::Detail { code, field, .. }) => {
            assert_eq!(code, "malformed");
            assert_eq!(field.as_deref(), Some("defaults.record_classes"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_known_codes_without_repeats_are_taken() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    for bad in [
        json!([0]),
        json!([4]),
        json!([103]),
        json!([206]),
        json!([400]),
        json!([3000]),
        json!([309]),
        json!([1, 1]),
        json!([-1]),
        json!([70000]),
        json!(["person"]),
        json!("any"),
        json!(1),
        json!({}),
    ] {
        // A body that doesn't deserialise is malformed, a value outside the rules invalid.
        let body = defaults_with(&mut c, bad.clone());
        assert!(
            matches!(
                put_analysis(&mut c, body, OPTED),
                Err(Error::Rule("invalid_value" | "malformed"))
                    | Err(Error::Detail {
                        code: "malformed",
                        ..
                    })
            ),
            "defaults {bad}"
        );
        assert!(
            matches!(
                put_camera(&mut c, &camera, json!({"record_classes": bad}), OPTED),
                Err(Error::Rule("invalid_value"))
            ),
            "camera {bad}"
        );
    }
    // Every class `/info` gives but unknown, top-level and species, is taken at once.
    let every: Vec<u16> = sw_geom::builtin_classes()
        .into_iter()
        .map(|c| c.code)
        .filter(|&c| c != 0)
        .collect();
    put_camera(&mut c, &camera, json!({"record_classes": every}), OPTED).unwrap();
}

/// 300 is Other animals (an animal with no kind of its own), taken in `record_classes` because
/// Animals has kinds, and so are 100 and 200 since people and vehicles have them.
#[test]
fn a_class_with_no_kind_of_its_own_is_taken() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    for other in [100, 200, 300] {
        put_camera(&mut c, &camera, json!({"record_classes": [other]}), OPTED).unwrap();
    }
    let all_but_cats = json!([1, 2, 300, 301, 303, 304, 305, 306, 307, 308]);
    put_camera(
        &mut c,
        &camera,
        json!({"record_classes": all_but_cats}),
        OPTED,
    )
    .unwrap();
    let body = defaults_with(&mut c, json!([300]));
    put_analysis(&mut c, body, OPTED).unwrap();
}

/// A list holding a top-level class and one of its parts (a kind, or `parent × 100`) is stored with
/// the part dropped, since the class already covers it: by a PUT of the defaults or of a camera, and by an import. A
/// code that is no part of anything stays, for validation to refuse.
#[test]
fn a_class_listed_with_one_of_its_kinds_is_stored_without_the_kind() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    put_camera(
        &mut c,
        &camera,
        json!({"record_classes": [302, 3, 300, 1]}),
        OPTED,
    )
    .unwrap();
    let body = defaults_with(&mut c, json!([3, 302]));
    put_analysis(&mut c, body, OPTED).unwrap();
    assert_eq!(record(&mut c, &camera), (json!([3]), json!([3, 1])));
    // A kind with no parent listed stays.
    put_camera(
        &mut c,
        &camera,
        json!({"record_classes": [1, 302, 300]}),
        OPTED,
    )
    .unwrap();
    assert_eq!(record(&mut c, &camera).1, json!([1, 302, 300]));
    // An unknown code under a listed class is still refused, not dropped.
    assert!(matches!(
        put_camera(&mut c, &camera, json!({"record_classes": [3, 399]}), OPTED),
        Err(Error::Rule("invalid_value"))
    ));
    // An import folds the same way, in the defaults and in a camera's entry.
    let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    let codes = |codes: &[i64]| {
        toml::Value::Array(codes.iter().map(|&n| toml::Value::Integer(n)).collect())
    };
    table["analysis"]["defaults"]
        .as_table_mut()
        .unwrap()
        .insert("record_classes".into(), codes(&[2, 3, 305]));
    table["camera_analysis"][camera.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("record_classes".into(), codes(&[300, 3]));
    import(&mut c, &toml::to_string(&table).unwrap()).unwrap();
    assert_eq!(record(&mut c, &camera), (json!([2, 3]), json!([3])));
}

fn export(c: &mut Control, schema: u8) -> String {
    owner(c, |a| a.export_config_schema(schema)).unwrap().1
}

fn import(c: &mut Control, text: &str) -> Result<(sw_api::Version, String)> {
    owner(c, |a| {
        let version = a.config_version()?;
        a.import_config(Condition::Match(version), text)
    })
}

/// The list is checked as it was sent (its length, known codes, no repeats) before a class beside
/// one of its kinds is folded, so a covered repeat or a list over 32 codes is refused, by an opted PUT of the
/// defaults or of a camera and by a schema 2 import, and nothing changes.
#[test]
fn a_list_is_checked_as_sent_before_it_is_folded() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_record(&mut c, &camera);
    let before = record(&mut c, &camera);
    let oversized: Vec<u16> = std::iter::once(3)
        .chain(std::iter::repeat_n(302, 32))
        .collect();
    for bad in [json!([3, 302, 302]), json!(oversized)] {
        assert!(
            matches!(
                put_camera(&mut c, &camera, json!({"record_classes": bad}), OPTED),
                Err(Error::Rule("invalid_value"))
            ),
            "camera {bad}"
        );
        let body = defaults_with(&mut c, bad.clone());
        assert!(
            matches!(
                put_analysis(&mut c, body, OPTED),
                Err(Error::Rule("invalid_value"))
            ),
            "defaults {bad}"
        );
        let codes: Vec<toml::Value> = serde_json::from_value::<Vec<i64>>(bad.clone())
            .unwrap()
            .into_iter()
            .map(toml::Value::Integer)
            .collect();
        for in_defaults in [true, false] {
            let mut doc: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
            let entry = if in_defaults {
                doc["analysis"]["defaults"].as_table_mut().unwrap()
            } else {
                doc["camera_analysis"][camera.as_str()]
                    .as_table_mut()
                    .unwrap()
            };
            entry.insert("record_classes".into(), toml::Value::Array(codes.clone()));
            assert!(
                matches!(
                    import(&mut c, &toml::to_string(&doc).unwrap()),
                    Err(Error::Rule("invalid_value"))
                ),
                "import {bad}, in the defaults: {in_defaults}"
            );
        }
    }
    assert_eq!(record(&mut c, &camera), before);
    // A valid class beside its kind is still taken, and folded.
    put_camera(&mut c, &camera, json!({"record_classes": [3, 302]}), OPTED).unwrap();
    assert_eq!(record(&mut c, &camera).1, json!([3]));
}

/// `spywake config import` reads a schema 2 export through the shared decoder, so the default's
/// and a camera's null, written `"any"`, import as null rather than being refused as malformed.
#[test]
fn the_cli_imports_an_api_export_with_anything_recognised() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    put_camera(
        &mut c,
        &camera,
        json!({"schedule": "gate", "record_classes": null}),
        OPTED,
    )
    .unwrap();
    let text = export(&mut c, 2);
    assert!(text.contains("record_classes = \"any\""), "{text}");
    // Changed since, so the import has something to put back.
    put_camera(&mut c, &camera, json!({"record_classes": [302]}), OPTED).unwrap();
    let outcome = owner(&mut c, |a| a.import_local_config(&text, false, 0)).unwrap();
    assert!(matches!(outcome, LocalImport::Applied(_)), "{outcome:?}");
    assert_eq!(record(&mut c, &camera), (Value::Null, Value::Null));
}

#[test]
fn schema_2_writes_null_as_any_and_schemas_0_and_1_leave_it_out() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    assert_eq!(
        table["analysis"]["defaults"]["record_classes"].as_str(),
        Some("any")
    );
    set_record(&mut c, &camera);
    let table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    assert_eq!(
        table["analysis"]["defaults"]["record_classes"],
        toml::Value::Array(vec![toml::Value::Integer(1), toml::Value::Integer(2)])
    );
    assert_eq!(
        table["camera_analysis"][camera.as_str()]["record_classes"].as_str(),
        Some("any")
    );
    for schema in [0, 1] {
        let text = export(&mut c, schema);
        assert!(!text.contains("record_classes"), "{schema}: {text}");
        let table: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(
            table["camera_analysis"][camera.as_str()]["schedule"].as_str(),
            Some("gate")
        );
    }
    // A camera whose only override is this one has no entry in a schema 0 export, nor in the CLI's file.
    put_camera(&mut c, &camera, json!({"record_classes": [302]}), OPTED).unwrap();
    let table: toml::Table = toml::from_str(&export(&mut c, 0)).unwrap();
    assert!(table.get("camera_analysis").is_none());
    let local = owner(&mut c, |a| a.export_local_config()).unwrap();
    assert!(!local.contains("record_classes"), "{local}");
}

#[test]
fn a_schema_2_file_round_trips_it_and_one_that_leaves_it_out_keeps_it() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_record(&mut c, &camera);
    let set = record(&mut c, &camera);
    let with = export(&mut c, 2);
    let schema_0 = export(&mut c, 0);
    // An export imported into the server it came from changes nothing.
    let before = (
        analysis(&mut c).version,
        item(&mut c, ResourceKind::CameraAnalysis, &camera).version,
    );
    import(&mut c, &with).unwrap();
    assert_eq!(record(&mut c, &camera), set);
    assert_eq!(analysis(&mut c).version, before.0);
    assert_eq!(
        item(&mut c, ResourceKind::CameraAnalysis, &camera).version,
        before.1
    );
    // Changed since: the file puts it back, null ("any") included.
    let body = defaults_with(&mut c, Value::Null);
    put_analysis(&mut c, body, OPTED).unwrap();
    put_camera(&mut c, &camera, json!({"record_classes": [303]}), OPTED).unwrap();
    import(&mut c, &with).unwrap();
    assert_eq!(record(&mut c, &camera), set);
    // A file that leaves it out (schema 0, or schema 2 without it) keeps the server's, and applies the rest.
    let mut without: toml::Table = toml::from_str(&with).unwrap();
    super::record_classes::strip(&mut without);
    let without = toml::to_string(&without).unwrap();
    for (name, file) in [("schema 0", &schema_0), ("schema 2 without it", &without)] {
        put_camera(
            &mut c,
            &camera,
            json!({"schedule": "always-10", "record_classes": [303]}),
            OPTED,
        )
        .unwrap();
        import(&mut c, file).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            item(&mut c, ResourceKind::CameraAnalysis, &camera).value,
            json!({"schedule": "gate", "record_classes": [303]}),
            "{name}"
        );
        assert_eq!(record(&mut c, &camera).0, json!([1, 2]), "{name}");
    }
}

#[test]
fn schemas_0_and_1_refuse_it_and_schema_2_refuses_a_bad_value() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    set_record(&mut c, &camera);
    let with = export(&mut c, 2);
    for schema in [0, 1] {
        let mut doc: toml::Table = toml::from_str(&with).unwrap();
        if schema == 0 {
            doc.remove("schema_version");
            doc.remove("viewing");
            doc.remove("camera_order");
            for (_, entry) in doc["cameras"].as_table_mut().unwrap().iter_mut() {
                entry.as_table_mut().unwrap().remove("state");
            }
        } else {
            doc.insert("schema_version".into(), toml::Value::Integer(1));
            doc.remove("viewing");
            doc.remove("camera_order");
        }
        super::stills::strip(&mut doc);
        match import(&mut c, &toml::to_string(&doc).unwrap()) {
            Err(Error::Detail { code, field, .. }) => {
                assert_eq!(code, "malformed", "{schema}");
                assert_eq!(
                    field.as_deref(),
                    Some("analysis.defaults.record_classes"),
                    "{schema}"
                );
            }
            other => panic!("{schema}: {other:?}"),
        }
    }
    let mut doc: toml::Table = toml::from_str(&with).unwrap();
    doc["camera_analysis"][camera.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("record_classes".into(), toml::Value::String("all".into()));
    assert!(matches!(
        import(&mut c, &toml::to_string(&doc).unwrap()),
        Err(Error::Rule("invalid_value"))
    ));
    assert_eq!(record(&mut c, &camera), (json!([1, 2]), Value::Null));
}
