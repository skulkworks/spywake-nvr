//! The minimum confidence and the confidence to start a box in the control database: what a write or an import that
//! leaves them out keeps, the order they are held to wherever it is checked, and an analysis item stored before they
//! existed.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::{Item, PutAnalysisSettings};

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

/// PUT /analysis with `body`, no opt-ins, as a client that knows nothing of the confidence settings sends it.
fn put_analysis(c: &mut Control, body: Value) -> Result<Item<Value>> {
    let current = analysis(c);
    let installation = c.installation().clone();
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::Analysis,
            &installation,
            Condition::Match(current.version.into()),
            body,
            AnalysisFields::default(),
        )
    })
}

fn put_camera(c: &mut Control, camera: &Id, body: Value) -> Result<Item<Value>> {
    let current = item(c, ResourceKind::CameraAnalysis, camera);
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::CameraAnalysis,
            camera,
            Condition::Match(current.version.into()),
            body,
            AnalysisFields::default(),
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

/// The server's defaults at `min` and `strong`, a camera with its own minimum of 0.5 (valid: 0.5 is under the 0.6).
fn set_up(c: &mut Control) -> Id {
    let camera = add_camera(c);
    let body = echoed(c, |b| {
        b["defaults"]["min_confidence"] = json!(0.4);
        b["defaults"]["strong_confidence"] = json!(0.6);
    });
    put_analysis(c, body).unwrap();
    put_camera(c, &camera, json!({"min_confidence": 0.5})).unwrap();
    camera
}

fn pair(c: &mut Control) -> (Value, Value) {
    let defaults = analysis(c).value["defaults"].clone();
    (
        defaults["min_confidence"].clone(),
        defaults["strong_confidence"].clone(),
    )
}

fn export(c: &mut Control) -> String {
    owner(c, |a| a.export_config_schema(2)).unwrap().1
}

fn import(c: &mut Control, text: &str) -> Result<(sw_api::Version, String)> {
    owner(c, |a| {
        let version = a.config_version()?;
        a.import_config(Condition::Match(version), text)
    })
}

fn refused_as_order<T: std::fmt::Debug>(result: Result<T>) {
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                reason: "confidence_order",
                ..
            })
        ),
        "expected a confidence_order refusal, got {result:?}"
    );
}

/// An older client's PUT /analysis, which has no confidence settings in its defaults, keeps what the server has
/// rather than resetting them to the defaults (which would also refuse a camera's own minimum above the new 0.35).
#[test]
fn a_put_analysis_that_leaves_the_confidence_settings_out_keeps_them() {
    let (_dir, mut c) = open();
    let camera = set_up(&mut c);
    let body = echoed(&mut c, |b| {
        let defaults = b["defaults"].as_object_mut().unwrap();
        defaults.remove("min_confidence");
        defaults.remove("strong_confidence");
        defaults.insert("schedule".into(), json!("always-10"));
    });
    let written = put_analysis(&mut c, body).unwrap();
    assert_eq!(written.value["defaults"]["schedule"], "always-10");
    assert_eq!(pair(&mut c), (json!(0.4), json!(0.6)));
    let eff = owner(&mut c, |a| a.effective_analysis(&camera)).unwrap();
    assert_eq!(
        (eff.values.min_confidence, eff.values.strong_confidence),
        (0.5, 0.6)
    );
    // Sent, they are written; sent one of two, the other is kept.
    let body = echoed(&mut c, |b| b["defaults"]["min_confidence"] = json!(0.3));
    put_analysis(&mut c, body).unwrap();
    assert_eq!(pair(&mut c), (json!(0.3), json!(0.6)));
    let body = echoed(&mut c, |b| {
        b["defaults"]
            .as_object_mut()
            .unwrap()
            .remove("min_confidence");
        b["defaults"]["strong_confidence"] = json!(0.7);
    });
    put_analysis(&mut c, body).unwrap();
    assert_eq!(pair(&mut c), (json!(0.3), json!(0.7)));
}

/// A backup made before the settings existed has an `[analysis.defaults]` without them and no entry for a camera
/// with no overrides: importing it keeps the server's, rather than resetting them and refusing a kept override.
#[test]
fn an_import_of_a_backup_made_before_the_confidence_settings_keeps_them() {
    let (_dir, mut c) = open();
    let _camera = set_up(&mut c);
    let mut file: toml::Table = toml::from_str(&export(&mut c)).unwrap();
    let defaults = file["analysis"]["defaults"].as_table_mut().unwrap();
    assert!(defaults.remove("min_confidence").is_some());
    assert!(defaults.remove("strong_confidence").is_some());
    file.remove("camera_analysis");
    import(&mut c, &toml::to_string(&file).unwrap()).unwrap();
    assert_eq!(pair(&mut c), (json!(0.4), json!(0.6)));
}

/// An import with no `[analysis]` keeps the server's, so the order is checked against the server's defaults: it
/// refuses a camera entry that is below the stored minimum, and accepts a kept override that suits the stored ones.
#[test]
fn an_import_without_analysis_is_checked_against_the_servers_defaults() {
    let (_dir, mut c) = open();
    let camera = set_up(&mut c);
    let mut file: toml::Table = toml::from_str(&export(&mut c)).unwrap();
    file.remove("analysis");
    // Kept as it is (the camera's minimum 0.5 is under the server's strong 0.6, though over the built-in 0.35).
    let kept = toml::to_string(&file).unwrap();
    import(&mut c, &kept).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(pair(&mut c), (json!(0.4), json!(0.6)));
    // A strong confidence of 0.2 is over the built-in minimum 0.15 but under the server's 0.4.
    let mut bad = file.clone();
    bad.insert(
        "camera_analysis".into(),
        toml::Value::Table(toml::Table::from_iter([(
            camera.as_str().to_owned(),
            toml::Value::Table(toml::Table::from_iter([(
                "strong_confidence".to_owned(),
                toml::Value::Float(0.2),
            )])),
        )])),
    );
    refused_as_order(import(&mut c, &toml::to_string(&bad).unwrap()));
}

/// The two public validators hold the order too, not only the write that goes on to check the whole configuration.
#[test]
fn the_public_validators_check_the_order() {
    let defaults = |min, strong| PutAnalysisSettings {
        detector: sw_api::DetectorSetting {
            model: None,
            compute: sw_api::Compute::Ane,
        },
        defaults: sw_api::CameraAnalysisValues {
            min_confidence: min,
            strong_confidence: strong,
            ..Default::default()
        },
        preview_max_bytes: None,
        timed_stills_max_bytes: None,
        search: None,
    };
    validate_analysis(&defaults(0.5, 0.5), &[]).unwrap();
    refused_as_order(validate_analysis(&defaults(0.8, 0.2), &[]));
    let overrides = |min: f64, strong: f64| -> BTreeMap<String, Value> {
        BTreeMap::from([
            ("min_confidence".to_owned(), json!(min)),
            ("strong_confidence".to_owned(), json!(strong)),
        ])
    };
    validate_camera_analysis(&overrides(0.3, 0.3)).unwrap();
    refused_as_order(validate_camera_analysis(&overrides(0.9, 0.15)));
}
