//! `detail_tiles` in the control database: off until set, a camera's own value over the defaults, what a write or an
//! import that leaves it out keeps, and an analysis item stored before it existed.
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
            json!({"name":"Street","enabled":true,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    camera
}

fn analysis(c: &mut Control) -> Item<Value> {
    let installation = c.installation().clone();
    owner(c, |a| a.resource(ResourceKind::Analysis, &installation)).unwrap()
}

fn put(c: &mut Control, kind: ResourceKind, id: &Id, body: Value) -> Result<Item<Value>> {
    let version = owner(c, |a| a.resource(kind, id))?.version;
    owner(c, |a| {
        a.put_analysis(
            kind,
            id,
            Condition::Match(version.into()),
            body,
            AnalysisFields::default(),
        )
    })
}

fn put_defaults(c: &mut Control, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    let mut body = analysis(c).value;
    body.as_object_mut().unwrap().remove("models");
    edit(body["defaults"].as_object_mut().unwrap());
    let installation = c.installation().clone();
    put(c, ResourceKind::Analysis, &installation, body).unwrap();
}

fn effective(c: &mut Control, camera: &Id) -> (u8, String) {
    let eff = owner(c, |a| a.effective_analysis(camera)).unwrap();
    (
        eff.values.detail_tiles,
        eff.sources["detail_tiles"].to_string(),
    )
}

#[test]
fn it_is_off_until_a_camera_or_the_defaults_set_it() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    assert_eq!(effective(&mut c, &camera), (0, "server".into()));
    put(
        &mut c,
        ResourceKind::CameraAnalysis,
        &camera,
        json!({"detail_tiles": 2}),
    )
    .unwrap();
    assert_eq!(effective(&mut c, &camera), (2, "camera".into()));
    // The stream setting is left as it is, so turning the close-up looks off goes back to it.
    let eff = owner(&mut c, |a| a.effective_analysis(&camera)).unwrap();
    assert_eq!(eff.values.source, "sub");
    put(&mut c, ResourceKind::CameraAnalysis, &camera, json!({})).unwrap();
    put_defaults(&mut c, |d| {
        d.insert("detail_tiles".into(), json!(1));
    });
    assert_eq!(effective(&mut c, &camera), (1, "server".into()));
    assert!(matches!(
        put(
            &mut c,
            ResourceKind::CameraAnalysis,
            &camera,
            json!({"detail_tiles": 5})
        ),
        Err(Error::Rule("invalid_value"))
    ));
}

#[test]
fn a_write_or_an_import_that_leaves_it_out_keeps_the_servers() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    put_defaults(&mut c, |d| {
        d.insert("detail_tiles".into(), json!(3));
    });
    put(
        &mut c,
        ResourceKind::CameraAnalysis,
        &camera,
        json!({"detail_tiles": 4}),
    )
    .unwrap();
    // An older client's PUT /analysis.
    put_defaults(&mut c, |d| {
        d.remove("detail_tiles");
        d.insert("schedule".into(), json!("always-10"));
    });
    assert_eq!(analysis(&mut c).value["defaults"]["detail_tiles"], 3);
    // The backup carries both; one made before it existed changes neither, whether or not it has the camera's entry.
    let text = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    let mut file: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(
        file["camera_analysis"][camera.as_str()]["detail_tiles"].as_integer(),
        Some(4)
    );
    assert_eq!(
        file["analysis"]["defaults"]
            .as_table_mut()
            .unwrap()
            .remove("detail_tiles")
            .and_then(|v| v.as_integer()),
        Some(3)
    );
    let entry = file["camera_analysis"][camera.as_str()]
        .as_table_mut()
        .unwrap();
    entry.remove("detail_tiles");
    entry.insert("schedule".into(), "gate".into());
    import(&mut c, &file);
    assert_eq!(analysis(&mut c).value["defaults"]["detail_tiles"], 3);
    assert_eq!(effective(&mut c, &camera), (4, "camera".into()));
    let own = owner(&mut c, |a| {
        a.resource(ResourceKind::CameraAnalysis, &camera)
    })
    .unwrap();
    assert_eq!(own.value, json!({"schedule": "gate", "detail_tiles": 4}));
    file.remove("camera_analysis");
    import(&mut c, &file);
    assert_eq!(effective(&mut c, &camera), (4, "camera".into()));
}

fn import(c: &mut Control, file: &toml::Table) {
    let text = toml::to_string(file).unwrap();
    owner(c, |a| {
        let version = a.config_version()?;
        a.import_config(Condition::Match(version), &text)
    })
    .unwrap();
}

/// A number it can't be is the same refusal in the defaults, in a camera's overrides and in a backup, whether or not it
/// fits the type it is stored as.
#[test]
fn a_number_out_of_range_is_an_invalid_value_everywhere() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let installation = c.installation().clone();
    let text = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    for bad in [json!(5), json!(256), json!(-1), json!(1.5)] {
        let mut body = analysis(&mut c).value;
        body.as_object_mut().unwrap().remove("models");
        body["defaults"]["detail_tiles"] = bad.clone();
        let defaults = put(&mut c, ResourceKind::Analysis, &installation, body);
        let own = put(
            &mut c,
            ResourceKind::CameraAnalysis,
            &camera,
            json!({"detail_tiles": bad}),
        );
        let mut file: toml::Table = toml::from_str(&text).unwrap();
        file["analysis"]["defaults"]["detail_tiles"] = toml::Value::try_from(&bad).unwrap();
        let file = toml::to_string(&file).unwrap();
        let import = owner(&mut c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), &file)
        });
        for refused in [defaults.map(|_| ()), own.map(|_| ()), import.map(|_| ())] {
            assert!(
                matches!(refused, Err(Error::Rule("invalid_value"))),
                "{bad}: {refused:?}"
            );
        }
    }
}

/// A backup from a server that has it says so in its defaults, so a camera's entry without it is a camera with no value
/// of its own, and restoring it takes away one set since. A camera's PUT is likewise its whole override set.
#[test]
fn a_camera_s_own_is_taken_away_by_a_backup_or_a_write_that_knows_it() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let set = |c: &mut Control, value: Value| {
        put(c, ResourceKind::CameraAnalysis, &camera, value).unwrap();
    };
    set(&mut c, json!({"schedule": "gate"}));
    let text = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    let file: toml::Table = toml::from_str(&text).unwrap();
    set(&mut c, json!({"schedule": "gate", "detail_tiles": 4}));
    import(&mut c, &file);
    assert_eq!(effective(&mut c, &camera), (0, "server".into()));
    set(&mut c, json!({"schedule": "gate", "detail_tiles": 4}));
    set(&mut c, json!({"schedule": "always-10"}));
    assert_eq!(effective(&mut c, &camera), (0, "server".into()));
}

/// Whether a backup knows it is read from the backup alone, not from what the server fills in for it: an old one with
/// an entry for one of two cameras changes neither, and a hand-made one without
/// `[analysis]` replaces the entry it has, whatever the other camera is set to.
#[test]
fn another_camera_s_own_says_nothing_about_the_backup() {
    let (_dir, mut c) = open();
    let (a, b) = (add_camera(&mut c), add_camera(&mut c));
    let set = |c: &mut Control, camera: &Id, value: Value| {
        put(c, ResourceKind::CameraAnalysis, camera, value).unwrap();
    };
    set(&mut c, &a, json!({"schedule": "gate"}));
    let text = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    let mut old: toml::Table = toml::from_str(&text).unwrap();
    old["analysis"]["defaults"]
        .as_table_mut()
        .unwrap()
        .remove("detail_tiles");
    assert!(
        old["camera_analysis"]
            .as_table()
            .unwrap()
            .get(b.as_str())
            .is_none()
    );
    let mut by_hand = old.clone();
    by_hand.remove("analysis");
    for others in [json!({"detail_tiles": 2}), json!({})] {
        let other = others["detail_tiles"].as_u64().unwrap_or(0);
        let mut tiles_after = |file: &toml::Table| {
            set(&mut c, &a, json!({"schedule": "gate", "detail_tiles": 4}));
            set(&mut c, &b, others.clone());
            import(&mut c, file);
            [effective(&mut c, &a).0, effective(&mut c, &b).0].map(u64::from)
        };
        assert_eq!(tiles_after(&old), [4, other], "an old backup, {others}");
        assert_eq!(tiles_after(&by_hand), [0, other], "by hand, {others}");
    }
}

/// Who detects is kept the same way: a client or a backup from before it leaves the camera's choice and the defaults', a
/// backup that has it brings it back, and nothing but the two answers is taken.
#[test]
fn who_detects_is_kept_and_restored() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c);
    let who = |c: &mut Control| {
        let eff = owner(c, |a| a.effective_analysis(&camera)).unwrap();
        (
            eff.values.detected_by,
            eff.sources["detected_by"].to_string(),
        )
    };
    assert_eq!(who(&mut c), ("spywake".into(), "server".into()));
    let kind = ResourceKind::CameraAnalysis;
    put(&mut c, kind, &camera, json!({"detected_by": "camera"})).unwrap();
    let text = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    let file: toml::Table = toml::from_str(&text).unwrap();
    let mut old = file.clone();
    old["analysis"]["defaults"]
        .as_table_mut()
        .unwrap()
        .remove("detected_by");
    old["camera_analysis"][camera.as_str()]
        .as_table_mut()
        .unwrap()
        .remove("detected_by");
    import(&mut c, &old);
    assert_eq!(who(&mut c), ("camera".into(), "camera".into()));
    put(&mut c, kind, &camera, json!({})).unwrap();
    assert_eq!(who(&mut c).0, "spywake");
    import(&mut c, &file);
    assert_eq!(who(&mut c), ("camera".into(), "camera".into()));
    assert!(put(&mut c, kind, &camera, json!({"detected_by": "nobody"})).is_err());
}
