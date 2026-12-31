//! The retention estimate's side in the control database: what each kind of change alters of the
//! streams' limits on each location, the apply through the write the change stands for, and what makes a preview
//! stale and what doesn't.
use super::*;
use serde_json::{Value, json};
use sw_api::{CopySettings, PutTarget, RetentionChange, Section};
use sw_media::StreamKind;

const DAY: u64 = 86_400_000_000;

struct Fixture {
    _dir: tempfile::TempDir,
    _drive: tempfile::TempDir,
    c: Control,
    location: Id,
}

/// A new installation with one footage location, which the defaults record to, keeping footage 30 days.
fn open() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let drive = tempfile::tempdir().unwrap();
    let root = drive.path().canonicalize().unwrap().join("drive");
    std::fs::create_dir(&root).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    owner(&mut c, |a| a.bootstrap()).unwrap();
    let location = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            json!({"name":"Drive","directory":root.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
        )
    })
    .unwrap();
    let mut f = Fixture {
        _dir: dir,
        _drive: drive,
        c,
        location,
    };
    // The defaults' first write is a create: its change has no version.
    let mut value =
        serde_json::to_value(policy::defaults(Some(f.location.clone())).unwrap()).unwrap();
    for profile in ["main", "sub"] {
        set(&mut value[profile], "max_age_us", json!(30 * DAY));
    }
    let change = RetentionChange::Defaults {
        version: None,
        value: value.clone(),
    };
    let p = plan(&mut f.c, &change).unwrap();
    assert!(p.scope.cameras.is_empty());
    assert_eq!(p.written, vec![("defaults", installation(&f.c), 0)]);
    apply(&mut f.c, &change, &p, &id().unwrap()).unwrap();
    assert_eq!(defaults(&mut f.c).0, 1);
    f
}

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn installation(c: &Control) -> Id {
    c.installation.clone()
}

fn item(c: &mut Control, kind: ResourceKind, id: &Id) -> (u64, Value) {
    let item = owner(c, |a| a.resource(kind, id)).unwrap();
    (item.version.into(), item.value)
}

fn defaults(c: &mut Control) -> (u64, Value) {
    let installation = installation(c);
    item(c, ResourceKind::Defaults, &installation)
}

fn put(c: &mut Control, kind: ResourceKind, id: &Id, version: u64, value: Value) {
    owner(c, |a| {
        a.put_resource(kind, id, Condition::Match(version), value)
    })
    .unwrap();
}

/// Sets one leaf in a profile's list of settings, adding it when absent.
fn set(profile: &mut Value, key: &str, value: Value) {
    let list = profile.as_array_mut().unwrap();
    match list.iter_mut().find(|s| s["key"] == key) {
        Some(s) => s["value"] = value,
        None => list.push(json!({"key":key,"value":value})),
    }
}

fn add_camera(c: &mut Control, name: &str, template: Option<&Id>) -> Id {
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({"name":name,"enabled":true,"template_id":template,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":"rtsp://127.0.0.1/sub"},"settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    camera
}

fn add_preset(c: &mut Control, main: Value) -> Id {
    let preset = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Template,
            &preset,
            Condition::Create,
            json!({"name":"Preset","settings":{"main":main,"sub":[]}}),
        )
    })
    .unwrap();
    preset
}

fn plan(c: &mut Control, change: &RetentionChange) -> Result<RetentionPlan> {
    owner(c, |a| a.retention_plan(change))
}

fn apply(
    c: &mut Control,
    change: &RetentionChange,
    plan: &RetentionPlan,
    key: &Id,
) -> Result<Vec<sw_api::Item<Value>>> {
    owner(c, |a| {
        a.retention_apply(
            Some((change, plan)),
            Receipt {
                key,
                method: "POST",
                target: "/v0/retention-previews/x/apply",
                content_type: "",
                body: b"",
            },
        )
    })
}

/// A camera change setting its own main-stream leaves.
fn camera_change(c: &mut Control, camera: &Id, leaves: &[(&str, Value)]) -> RetentionChange {
    let (version, mut value) = item(c, ResourceKind::Camera, camera);
    for (key, leaf) in leaves {
        set(&mut value["settings"]["main"], key, leaf.clone());
    }
    RetentionChange::Camera {
        id: camera.clone(),
        version: version.try_into().unwrap(),
        value,
    }
}

/// A scoped camera as the tests compare it: its ID, its streams that change, and each stream's limits on one
/// location as `(kind, current, proposed)`.
type Scoped = (
    Id,
    Vec<StreamKind>,
    Vec<(StreamKind, StreamLimits, StreamLimits)>,
);

/// Each scoped camera's streams that change, and each one's limits on `location`, as `(kind, current, proposed)`.
fn limits_at(scope: &RetentionScope, location: &Id) -> Vec<Scoped> {
    scope
        .cameras
        .iter()
        .map(|c| {
            (
                c.camera.clone(),
                c.changed.clone(),
                c.limits
                    .iter()
                    .filter(|l| &l.location == location)
                    .map(|l| (l.kind, l.current, l.proposed))
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn a_change_to_the_defaults_reaches_every_camera_that_follows_them_and_no_other() {
    let mut f = open();
    let follows = add_camera(&mut f.c, "Gate", None);
    let own = add_camera(&mut f.c, "Door", None);
    let change = camera_change(&mut f.c, &own, &[("max_age_us", json!(60 * DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    apply(&mut f.c, &change, &p, &id().unwrap()).unwrap();

    let (version, mut value) = defaults(&mut f.c);
    set(&mut value["main"], "max_age_us", json!(7 * DAY));
    let change = RetentionChange::Defaults {
        version: Some(version.try_into().unwrap()),
        value,
    };
    let p = plan(&mut f.c, &change).unwrap();
    assert_eq!(
        limits_at(&p.scope, &f.location),
        vec![(
            follows.clone(),
            vec![StreamKind::Main],
            vec![
                (StreamKind::Main, (30 * DAY, 0), (7 * DAY, 0)),
                (StreamKind::Sub, (30 * DAY, 0), (30 * DAY, 0)),
            ]
        )]
    );
    assert_eq!(p.written, vec![("defaults", installation(&f.c), version)]);
    assert_eq!(p.scope.cameras[0].archive, follows.as_str());
}

#[test]
fn a_change_to_a_preset_reaches_only_the_cameras_that_follow_it() {
    let mut f = open();
    let preset = add_preset(&mut f.c, json!([]));
    let on_preset = add_camera(&mut f.c, "Gate", Some(&preset));
    add_camera(&mut f.c, "Door", None);
    let (version, mut value) = item(&mut f.c, ResourceKind::Template, &preset);
    set(
        &mut value["settings"]["main"],
        "max_bytes",
        json!(1_000_000_000u64),
    );
    let change = RetentionChange::Preset {
        id: preset.clone(),
        version: version.try_into().unwrap(),
        value,
    };
    let p = plan(&mut f.c, &change).unwrap();
    assert_eq!(
        limits_at(&p.scope, &f.location),
        vec![(
            on_preset,
            vec![StreamKind::Main],
            vec![
                (StreamKind::Main, (30 * DAY, 0), (30 * DAY, 1_000_000_000)),
                (StreamKind::Sub, (30 * DAY, 0), (30 * DAY, 0)),
            ]
        )]
    );
    assert_eq!(p.written, vec![("template", preset, version)]);
}

#[test]
fn a_change_that_alters_no_limit_has_nothing_in_scope() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!(30 * DAY))]);
    assert!(plan(&mut f.c, &change).unwrap().scope.cameras.is_empty());
}

#[test]
fn a_camera_moved_to_another_location_keeps_its_limits_on_the_old_one() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let other = id().unwrap();
    let drive = tempfile::tempdir().unwrap();
    let root = drive.path().canonicalize().unwrap();
    owner(&mut f.c, |a| {
        a.put_resource(
            ResourceKind::Storage,
            &other,
            Condition::Create,
            json!({"name":"Other","directory":root.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
        )
    })
    .unwrap();
    let change = camera_change(
        &mut f.c,
        &camera,
        &[("location_id", json!(other)), ("max_age_us", json!(DAY))],
    );
    let p = plan(&mut f.c, &change).unwrap();
    // The footage already on the first location keeps the limits it had; the new one takes the change.
    assert_eq!(
        limits_at(&p.scope, &f.location)[0].2,
        vec![
            (StreamKind::Main, (30 * DAY, 0), (30 * DAY, 0)),
            (StreamKind::Sub, (30 * DAY, 0), (30 * DAY, 0)),
        ]
    );
    assert_eq!(
        limits_at(&p.scope, &other)[0].2,
        vec![(StreamKind::Main, (0, 0), (DAY, 0))]
    );
}

#[test]
fn a_copy_reaches_its_targets_and_checks_its_source() {
    let mut f = open();
    let source = add_camera(&mut f.c, "Gate", None);
    let target = add_camera(&mut f.c, "Door", None);
    let change = camera_change(&mut f.c, &source, &[("max_age_us", json!(DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    apply(&mut f.c, &change, &p, &id().unwrap()).unwrap();
    let version = |c: &mut Control, id: &Id| -> sw_api::Version {
        item(c, ResourceKind::Camera, id).0.try_into().unwrap()
    };
    let change = RetentionChange::Copy {
        value: CopySettings {
            source: PutTarget {
                camera_id: source.clone(),
                version: version(&mut f.c, &source),
            },
            targets: vec![PutTarget {
                camera_id: target.clone(),
                version: version(&mut f.c, &target),
            }],
            sections: vec![Section::Retention],
        },
    };
    let p = plan(&mut f.c, &change).unwrap();
    assert_eq!(
        limits_at(&p.scope, &f.location),
        vec![(
            target.clone(),
            vec![StreamKind::Main],
            vec![
                (StreamKind::Main, (30 * DAY, 0), (DAY, 0)),
                (StreamKind::Sub, (30 * DAY, 0), (30 * DAY, 0)),
            ]
        )]
    );
    assert_eq!(
        p.written,
        vec![("camera", source.clone(), 2), ("camera", target.clone(), 1)]
    );

    // The source changing since (even its name) makes the preview stale; nothing is written.
    let (v, mut value) = item(&mut f.c, ResourceKind::Camera, &source);
    value["name"] = json!("Gate 2");
    put(&mut f.c, ResourceKind::Camera, &source, v, value);
    assert!(matches!(
        apply(&mut f.c, &change, &p, &id().unwrap()),
        Err(Error::Rule("stale_preview"))
    ));
    assert_eq!(item(&mut f.c, ResourceKind::Camera, &target).0, 1);
}

#[test]
fn the_apply_writes_through_the_put_and_a_replay_answers_the_same() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!(DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    let config = owner(&mut f.c, |a| a.config_version()).unwrap();
    let key = id().unwrap();
    let first = apply(&mut f.c, &change, &p, &key).unwrap();
    assert_eq!(u64::from(first[0].version), 2);
    assert_eq!(owner(&mut f.c, |a| a.config_version()).unwrap(), config + 1);
    // The saved limits are the new ones, as after the PUT.
    let saved = owner(&mut f.c, |a| a.saved_retention()).unwrap();
    assert!(saved.iter().any(
        |s| s.stream.to_string() == format!("{}/main", camera.as_str()) && s.limits == (DAY, 0)
    ));
    // The same key answers the same, though the preview is stale by now.
    let again = apply(&mut f.c, &change, &p, &key).unwrap();
    assert_eq!(
        serde_json::to_value(&again).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    assert!(matches!(
        apply(&mut f.c, &change, &p, &id().unwrap()),
        Err(Error::Rule("stale_preview"))
    ));
}

#[test]
fn a_changed_preset_makes_a_preview_stale_and_an_unrelated_write_does_not() {
    let mut f = open();
    let preset = add_preset(&mut f.c, json!([]));
    let on_preset = add_camera(&mut f.c, "Gate", Some(&preset));
    let other = add_camera(&mut f.c, "Door", None);
    let change = camera_change(&mut f.c, &on_preset, &[("max_bytes", json!(5_000_000u64))]);
    let p = plan(&mut f.c, &change).unwrap();

    // Another camera renamed: the change still alters the same, so the apply goes ahead.
    let (v, mut value) = item(&mut f.c, ResourceKind::Camera, &other);
    value["name"] = json!("Door 2");
    put(&mut f.c, ResourceKind::Camera, &other, v, value);
    let (v, mut value) = item(&mut f.c, ResourceKind::Template, &preset);
    value["name"] = json!("Renamed");
    put(&mut f.c, ResourceKind::Template, &preset, v, value.clone());
    let fresh = plan(&mut f.c, &change).unwrap();
    assert_eq!(fresh, p);

    // The preset's age, which the camera follows, changed: the change alters it differently now.
    let (v, mut value) = item(&mut f.c, ResourceKind::Template, &preset);
    set(&mut value["settings"]["main"], "max_age_us", json!(2 * DAY));
    put(&mut f.c, ResourceKind::Template, &preset, v, value);
    assert!(matches!(
        apply(&mut f.c, &change, &p, &id().unwrap()),
        Err(Error::Rule("stale_preview"))
    ));
    let fresh = plan(&mut f.c, &change).unwrap();
    apply(&mut f.c, &change, &fresh, &id().unwrap()).unwrap();
}

#[test]
fn a_preview_of_a_version_that_moved_is_refused_as_the_put_refuses_it() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!(DAY))]);
    let (v, mut value) = item(&mut f.c, ResourceKind::Camera, &camera);
    value["name"] = json!("Gate 2");
    put(&mut f.c, ResourceKind::Camera, &camera, v, value);
    assert!(matches!(
        plan(&mut f.c, &change),
        Err(Error::Stale(Some(2)))
    ));
    // And a change the PUT would refuse is refused alike.
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!("soon"))]);
    assert!(plan(&mut f.c, &change).is_err());
}

#[test]
fn an_import_is_read_with_its_own_plan() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let (version, text) = owner(&mut f.c, |a| a.export_config()).unwrap();
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    let settings = doc["cameras"][camera.as_str()]["settings"]
        .as_table_mut()
        .unwrap();
    settings.insert(
        "sub".into(),
        toml::Value::try_from(json!([{"key":"max_bytes","value":4_000_000u64}])).unwrap(),
    );
    let text = toml::to_string(&doc).unwrap();
    let scope = owner(&mut f.c, |a| {
        a.import_retention_scope(Condition::Match(version.into()), &text)
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        limits_at(&scope, &f.location),
        vec![(
            camera,
            vec![StreamKind::Sub],
            vec![
                (StreamKind::Main, (30 * DAY, 0), (30 * DAY, 0)),
                (StreamKind::Sub, (30 * DAY, 0), (30 * DAY, 4_000_000)),
            ]
        )]
    );
    // At another version the preview answers 412 itself, so there is nothing to estimate.
    let stale = owner(&mut f.c, |a| {
        a.import_retention_scope(Condition::Match(u64::from(version) + 7), &text)
    })
    .unwrap();
    assert!(stale.is_none());
}

#[test]
fn an_apply_whose_preview_is_gone_is_not_found_unless_its_key_has_an_answer() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!(DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    let key = id().unwrap();
    let first = apply(&mut f.c, &change, &p, &key).unwrap();
    let gone = |c: &mut Control, key: &Id| {
        owner(c, |a| {
            a.retention_apply(
                None,
                Receipt {
                    key,
                    method: "POST",
                    target: "/v0/retention-previews/x/apply",
                    content_type: "",
                    body: b"",
                },
            )
        })
    };
    let again = gone(&mut f.c, &key).unwrap();
    assert_eq!(
        serde_json::to_value(&again).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    let other = id().unwrap();
    assert!(matches!(
        gone(&mut f.c, &other),
        Err(Error::Rule("not_found"))
    ));
    // The refusal kept no reservation: the key is free for a preview that exists.
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!(2 * DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    apply(&mut f.c, &change, &p, &other).unwrap();
}

/// A copy's preview holds the values it copies as resolved then. The source follows a preset for
/// its recording mode; the preset's mode changing changes what the copy would write to the target, though no limit
/// and no version the copy names moved, so the apply is stale and writes nothing.
#[test]
fn a_copy_whose_copied_values_resolve_differently_is_stale() {
    let mut f = open();
    let preset = add_preset(&mut f.c, json!([{"key":"mode","value":"continuous"}]));
    let source = add_camera(&mut f.c, "Gate", Some(&preset));
    let target = add_camera(&mut f.c, "Door", None);
    let change = camera_change(&mut f.c, &source, &[("max_age_us", json!(DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    apply(&mut f.c, &change, &p, &id().unwrap()).unwrap();
    let version = |c: &mut Control, id: &Id| -> sw_api::Version {
        item(c, ResourceKind::Camera, id).0.try_into().unwrap()
    };
    let change = RetentionChange::Copy {
        value: CopySettings {
            source: PutTarget {
                camera_id: source.clone(),
                version: version(&mut f.c, &source),
            },
            targets: vec![PutTarget {
                camera_id: target.clone(),
                version: version(&mut f.c, &target),
            }],
            sections: vec![Section::Retention, Section::Recording],
        },
    };
    let p = plan(&mut f.c, &change).unwrap();
    let (v, mut value) = item(&mut f.c, ResourceKind::Template, &preset);
    set(&mut value["settings"]["main"], "mode", json!("off"));
    put(&mut f.c, ResourceKind::Template, &preset, v, value);
    let applied = apply(&mut f.c, &change, &p, &id().unwrap());
    assert!(
        matches!(applied, Err(Error::Rule("stale_preview"))),
        "{:?}",
        applied.err()
    );
    assert_eq!(item(&mut f.c, ResourceKind::Camera, &target).0, 1);
    // Previewed again, it writes the mode as it resolves now.
    let fresh = plan(&mut f.c, &change).unwrap();
    apply(&mut f.c, &change, &fresh, &id().unwrap()).unwrap();
    let (_, written) = item(&mut f.c, ResourceKind::Camera, &target);
    assert!(
        written["settings"]["main"]
            .as_array()
            .unwrap()
            .contains(&json!({"key":"mode","value":"off"})),
        "{written}"
    );
}

/// A preset the change needs that has gone since its preview makes it stale, not invalid.
#[test]
fn a_preset_the_change_needs_deleted_since_makes_it_stale() {
    let mut f = open();
    let preset = add_preset(&mut f.c, json!([{"key":"max_age_us","value":DAY}]));
    let camera = add_camera(&mut f.c, "Gate", None);
    let (version, mut value) = item(&mut f.c, ResourceKind::Camera, &camera);
    value["template_id"] = json!(preset);
    let change = RetentionChange::Camera {
        id: camera.clone(),
        version: version.try_into().unwrap(),
        value,
    };
    let p = plan(&mut f.c, &change).unwrap();
    assert_eq!(p.scope.cameras.len(), 1);
    let (v, _) = item(&mut f.c, ResourceKind::Template, &preset);
    owner(&mut f.c, |a| {
        a.delete_resource(ResourceKind::Template, &preset, Condition::Match(v))
    })
    .unwrap();
    let applied = apply(&mut f.c, &change, &p, &id().unwrap());
    assert!(
        matches!(applied, Err(Error::Rule("stale_preview"))),
        "{:?}",
        applied.err()
    );
    assert_eq!(item(&mut f.c, ResourceKind::Camera, &camera).0, version);
}

/// An import that moves a footage location to another directory, or adds one, leaves locations
/// whose footage isn't known until the server opens them; one that changes nothing leaves none.
#[test]
fn an_import_that_moves_or_adds_a_location_leaves_it_unsettled() {
    let mut f = open();
    add_camera(&mut f.c, "Gate", None);
    let (version, text) = owner(&mut f.c, |a| a.export_config()).unwrap();
    let scope = |c: &mut Control, text: &str| {
        owner(c, |a| {
            a.import_retention_scope(Condition::Match(version.into()), text)
        })
        .unwrap()
        .unwrap()
    };
    let same = scope(&mut f.c, &text);
    assert_eq!(same.proposed, vec![f.location.clone()]);
    assert!(same.unsettled.is_empty());

    let elsewhere = f._drive.path().canonicalize().unwrap().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    doc["storage"][f.location.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("directory".into(), elsewhere.to_str().unwrap().into());
    let moved = scope(&mut f.c, &toml::to_string(&doc).unwrap());
    assert_eq!(moved.unsettled, vec![f.location.clone()]);

    let added = id().unwrap();
    let third = f._drive.path().canonicalize().unwrap().join("third");
    std::fs::create_dir(&third).unwrap();
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    doc["storage"].as_table_mut().unwrap().insert(
        added.as_str().into(),
        toml::Value::try_from(json!({"name":"Third","directory":third.to_str().unwrap(),"purpose":"footage","reserve_bytes":0})).unwrap(),
    );
    let more = scope(&mut f.c, &toml::to_string(&doc).unwrap());
    assert_eq!(more.unsettled, vec![added]);
}

/// The apply compares what the change decides. A footage location registered between the preview
/// and the apply, which no camera uses, changes the configuration's list of locations but nothing the change writes
/// or alters, so the apply goes ahead.
#[test]
fn an_unrelated_location_registered_since_does_not_make_a_preview_stale() {
    let mut f = open();
    let camera = add_camera(&mut f.c, "Gate", None);
    let change = camera_change(&mut f.c, &camera, &[("max_age_us", json!(DAY))]);
    let p = plan(&mut f.c, &change).unwrap();
    let spare = f._drive.path().canonicalize().unwrap().join("spare");
    std::fs::create_dir(&spare).unwrap();
    let location = id().unwrap();
    owner(&mut f.c, |a| {
        a.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            json!({"name":"Spare","directory":spare.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
        )
    })
    .unwrap();
    let applied = apply(&mut f.c, &change, &p, &id().unwrap());
    assert!(applied.is_ok(), "{:?}", applied.err());
    assert_eq!(item(&mut f.c, ResourceKind::Camera, &camera).0, 2);
}
