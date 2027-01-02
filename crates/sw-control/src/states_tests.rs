//! Camera states in the control database: storage, PutCamera's rule, the backup schemas, the list filter and the
//! lifecycle check.
use super::*;
use serde_json::{Value, json};
use sw_api::CameraState;

fn camera_body(enabled: bool) -> Value {
    json!({"name":"Gate","enabled":enabled,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}})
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
            camera_body(true),
        )
    })
    .unwrap();
    camera
}

fn camera(c: &mut Control, camera: &Id) -> sw_api::Item<Value> {
    owner(c, |a| a.resource(ResourceKind::Camera, camera)).unwrap()
}

fn set_state(c: &mut Control, id: &Id, state: CameraState) -> sw_api::Item<Value> {
    let version = camera(c, id).version;
    owner(c, |a| {
        a.put_camera_state(id, Condition::Match(version.into()), state)
    })
    .unwrap()
}

fn put_camera(c: &mut Control, id: &Id, enabled: bool) -> sw_api::Item<Value> {
    let version = camera(c, id).version;
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            id,
            Condition::Match(version.into()),
            camera_body(enabled),
        )
    })
    .unwrap()
}

fn catalog(c: &mut Control, id: &Id) -> Value {
    owner(c, |a| a.resource(ResourceKind::Catalog, id))
        .unwrap()
        .value
}

fn import(c: &mut Control, text: &str) -> Result<(sw_api::Version, String)> {
    owner(c, |a| {
        let version = a.config_version()?;
        a.import_config(Condition::Match(version), text)
    })
}

#[test]
fn a_new_camera_is_active_and_its_catalog_carries_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    assert_eq!(camera(&mut c, &id).value["state"], "active");
    assert_eq!(
        catalog(&mut c, &id),
        json!({"name":"Gate","enabled":true,"retired":false,"state":"active","sound":"off","talk":false,"text_overlays":sw_api::default_text_overlays()})
    );
}

#[test]
fn put_camera_enabled_false_disables_and_enabled_true_keeps_hidden_and_turns_disabled_to_active() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    set_state(&mut c, &id, CameraState::Hidden);
    // An older editor's full replacement with enabled: true keeps Hidden.
    let item = put_camera(&mut c, &id, true);
    assert_eq!(item.value["state"], "hidden");
    assert_eq!(catalog(&mut c, &id)["state"], "hidden");
    // enabled: false sets Disabled, from Hidden too.
    let item = put_camera(&mut c, &id, false);
    assert_eq!(
        (&item.value["state"], &item.value["enabled"]),
        (&json!("disabled"), &json!(false))
    );
    // enabled: true turns Disabled to Active, not back to Hidden.
    let item = put_camera(&mut c, &id, true);
    assert_eq!(
        (&item.value["state"], &item.value["enabled"]),
        (&json!("active"), &json!(true))
    );
}

/// A camera read can be written back as it is. A full replacement carrying `state` is read as a schema-1
/// entry: the state decides, `enabled` must agree, and `removed` is refused. A replacement identical to the stored
/// camera is written as any replacement is, at a new version with the same value.
#[test]
fn a_put_carrying_state_sets_it_and_a_read_value_writes_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let put = |c: &mut Control, body: Value| {
        let version = camera(c, &id).version;
        owner(c, |a| {
            a.put_resource(
                ResourceKind::Camera,
                &id,
                Condition::Match(version.into()),
                body,
            )
        })
    };
    // The value a GET returns, state included, is accepted back without a new version.
    let read = camera(&mut c, &id);
    assert_eq!(read.value["state"], "active");
    let written = put(&mut c, read.value.clone()).unwrap();
    assert_eq!(written.value, read.value);
    assert_eq!(written.version, read.version);
    // A state change through PUT, as the state route makes it.
    let mut body = camera_body(true);
    body["state"] = json!("hidden");
    let item = put(&mut c, body).unwrap();
    assert_eq!(item.value["state"], "hidden");
    assert_eq!(catalog(&mut c, &id)["state"], "hidden");
    let mut body = camera_body(false);
    body["state"] = json!("disabled");
    let item = put(&mut c, body).unwrap();
    assert_eq!(
        (&item.value["state"], &item.value["enabled"]),
        (&json!("disabled"), &json!(false))
    );
    assert_eq!(catalog(&mut c, &id)["state"], "disabled");
    let mut body = camera_body(true);
    body["state"] = json!("active");
    assert_eq!(put(&mut c, body).unwrap().value["state"], "active");
    // A disagreement, `removed` and an unknown state are each 400 malformed naming `state`, and change nothing.
    let before = camera(&mut c, &id);
    for (state, enabled) in [
        ("active", false),
        ("hidden", false),
        ("disabled", true),
        ("removed", false),
        ("removed", true),
        ("paused", true),
    ] {
        let mut body = camera_body(enabled);
        body["state"] = json!(state);
        let refused = put(&mut c, body);
        assert!(
            matches!(&refused, Err(Error::Detail { code: "malformed", field: Some(f), .. }) if f == "state"),
            "{state} {enabled}: {refused:?}"
        );
    }
    let mut body = camera_body(true);
    body["state"] = json!(1);
    assert!(put(&mut c, body).is_err());
    let after = camera(&mut c, &id);
    assert_eq!((after.version, after.value), (before.version, before.value));
}

#[test]
fn put_state_needs_a_strong_current_version_and_a_no_op_answers_the_unchanged_item() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let current = camera(&mut c, &id);
    let v: u64 = current.version.into();
    let put = |c: &mut Control, condition| {
        owner(c, |a| {
            a.put_camera_state(&id, condition, CameraState::Hidden)
        })
    };
    assert!(matches!(
        put(&mut c, Condition::Create),
        Err(Error::Rule("precondition_required"))
    ));
    assert!(matches!(put(&mut c, Condition::Weak), Err(Error::Stale(Some(n))) if n == v));
    assert!(matches!(put(&mut c, Condition::Match(v + 7)), Err(Error::Stale(Some(n))) if n == v));
    // A body naming the current state changes nothing: same version, same value.
    let same = owner(&mut c, |a| {
        a.put_camera_state(&id, Condition::Match(v), CameraState::Active)
    })
    .unwrap();
    assert_eq!(
        (same.version, same.value.clone()),
        (current.version, current.value.clone())
    );
    let hidden = put(&mut c, Condition::Match(v)).unwrap();
    assert_eq!(u64::from(hidden.version), v + 1);
    assert_eq!(hidden.value["state"], "hidden");
    // Disabled sets enabled false with it.
    let disabled = owner(&mut c, |a| {
        a.put_camera_state(&id, Condition::Match(v + 1), CameraState::Disabled)
    })
    .unwrap();
    assert_eq!(disabled.value["enabled"], false);
    assert_eq!(catalog(&mut c, &id)["enabled"], false);
    // An ID no camera has: 412, as for a removed camera.
    let removed = super::id().unwrap();
    assert!(matches!(
        owner(&mut c, |a| a.put_camera_state(
            &removed,
            Condition::Match(1),
            CameraState::Hidden
        )),
        Err(Error::Stale(None))
    ));
}

#[test]
fn backup_schema_0_is_unchanged_byte_for_byte_for_a_camera_with_no_state_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let before = owner(&mut c, |a| a.export_config()).unwrap().1;
    assert!(!before.contains("state"), "{before}");
    // Hidden is not in schema 0, and enabled is unchanged by it.
    set_state(&mut c, &id, CameraState::Hidden);
    let hidden = owner(&mut c, |a| a.export_config()).unwrap().1;
    assert_eq!(hidden, before);
    set_state(&mut c, &id, CameraState::Active);
    assert_eq!(owner(&mut c, |a| a.export_config()).unwrap().1, before);
    assert_eq!(
        owner(&mut c, |a| a.export_config_schema(0)).unwrap().1,
        before
    );
}

#[test]
fn backup_schema_1_round_trips_each_cameras_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (hidden, disabled, active) = (add_camera(&mut c), add_camera(&mut c), add_camera(&mut c));
    set_state(&mut c, &hidden, CameraState::Hidden);
    set_state(&mut c, &disabled, CameraState::Disabled);
    let (_, text) = owner(&mut c, |a| a.export_config_schema(1)).unwrap();
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(table["schema_version"].as_integer(), Some(1));
    let state = |id: &Id| {
        table["cameras"][id.as_str()]["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        [state(&hidden), state(&disabled), state(&active)],
        ["hidden", "disabled", "active"]
    );
    // Change every state, then import the schema-1 backup: each comes back.
    set_state(&mut c, &hidden, CameraState::Active);
    set_state(&mut c, &disabled, CameraState::Active);
    set_state(&mut c, &active, CameraState::Hidden);
    import(&mut c, &text).unwrap();
    assert_eq!(camera(&mut c, &hidden).value["state"], "hidden");
    assert_eq!(camera(&mut c, &disabled).value["state"], "disabled");
    assert_eq!(camera(&mut c, &disabled).value["enabled"], false);
    assert_eq!(camera(&mut c, &active).value["state"], "active");
    assert_eq!(catalog(&mut c, &hidden)["state"], "hidden");
    assert_eq!(
        owner(&mut c, |a| a.export_config_schema(1)).unwrap().1,
        text
    );
}

#[test]
fn a_schema_0_import_over_a_hidden_camera_keeps_it_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (hidden, disabled) = (add_camera(&mut c), add_camera(&mut c));
    let (_, old_backup) = owner(&mut c, |a| a.export_config()).unwrap();
    set_state(&mut c, &hidden, CameraState::Hidden);
    set_state(&mut c, &disabled, CameraState::Disabled);
    import(&mut c, &old_backup).unwrap();
    // Restoring an old backup never unhides a camera; its enabled: true turns Disabled back to Active.
    assert_eq!(camera(&mut c, &hidden).value["state"], "hidden");
    assert_eq!(camera(&mut c, &disabled).value["state"], "active");
    // A schema-0 file with a state key is malformed, as before.
    let mut with_state: toml::Table = toml::from_str(&old_backup).unwrap();
    with_state["cameras"][hidden.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("state".into(), "hidden".into());
    let with_state = toml::to_string(&with_state).unwrap();
    assert!(matches!(
        import(&mut c, &with_state),
        Err(Error::Rule("malformed"))
    ));
}

#[test]
fn a_schema_1_entry_whose_state_and_enabled_disagree_is_malformed_naming_the_camera_in_its_field() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let (_, text) = owner(&mut c, |a| a.export_config_schema(1)).unwrap();
    let before = camera(&mut c, &id);
    for bad in [
        text.replace("state = \"active\"", "state = \"disabled\""),
        text.replace("enabled = true", "enabled = false"),
    ] {
        match import(&mut c, &bad) {
            Err(Error::Detail {
                code: "malformed",
                message,
                field,
            }) => {
                // The camera is named in the field, never in the prose.
                assert!(!message.contains(id.as_str()), "{message}");
                assert_eq!(
                    field.as_deref(),
                    Some(format!("cameras.{}.state", id.as_str()).as_str())
                );
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        (camera(&mut c, &id).version, camera(&mut c, &id).value),
        (before.version, before.value)
    );
}

#[test]
fn the_state_filter_is_normalized_and_bound_into_the_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cameras: Vec<Id> = (0..3).map(|_| add_camera(&mut c)).collect();
    set_state(&mut c, &cameras[0], CameraState::Hidden);
    set_state(&mut c, &cameras[1], CameraState::Disabled);
    let list = |c: &mut Control, kind, filter: Option<&str>, cursor: Option<String>| {
        owner(c, |a| a.camera_list(kind, filter, 1, cursor.as_deref()))
    };
    let ids = |page: &sw_api::Page<Value>| -> Vec<String> {
        page.items
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let hidden = list(&mut c, ResourceKind::Catalog, Some("hidden"), None).unwrap();
    assert_eq!(ids(&hidden), [cameras[0].as_str().to_owned()]);
    // Repeats and order do not matter; both filters list the same two cameras over two pages.
    let first = list(
        &mut c,
        ResourceKind::Camera,
        Some("disabled,hidden,hidden"),
        None,
    )
    .unwrap();
    let cursor = first.next_cursor.clone().unwrap();
    let second = list(
        &mut c,
        ResourceKind::Camera,
        Some("hidden,disabled"),
        Some(cursor.clone()),
    )
    .unwrap();
    let mut both = [ids(&first), ids(&second)].concat();
    both.sort();
    let mut expected = vec![
        cameras[0].as_str().to_owned(),
        cameras[1].as_str().to_owned(),
    ];
    expected.sort();
    assert_eq!(both, expected);
    // The same cursor with another filter, or none, is invalid_cursor.
    assert!(matches!(
        list(
            &mut c,
            ResourceKind::Camera,
            Some("active"),
            Some(cursor.clone())
        ),
        Err(Error::Rule("invalid_cursor"))
    ));
    assert!(matches!(
        list(&mut c, ResourceKind::Camera, None, Some(cursor)),
        Err(Error::Rule("invalid_cursor"))
    ));
    assert!(matches!(
        list(&mut c, ResourceKind::Catalog, Some("retired"), None),
        Err(Error::Rule("invalid_value"))
    ));
    // No filter lists every state.
    let all = owner(&mut c, |a| {
        a.camera_list(ResourceKind::Catalog, None, 10, None)
    })
    .unwrap();
    assert_eq!(all.items.len(), 3);
}

#[test]
fn the_lifecycle_answers_each_state_removed_and_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (a, b, d) = (add_camera(&mut c), add_camera(&mut c), add_camera(&mut c));
    set_state(&mut c, &b, CameraState::Hidden);
    set_state(&mut c, &d, CameraState::Disabled);
    let unknown = id().unwrap();
    let lifecycle = |c: &mut Control, id: &Id| owner(c, |x| x.camera_lifecycle(id)).unwrap();
    assert_eq!(lifecycle(&mut c, &a), Lifecycle::Active);
    assert_eq!(lifecycle(&mut c, &b), Lifecycle::Hidden);
    assert_eq!(lifecycle(&mut c, &d), Lifecycle::Disabled);
    assert_eq!(lifecycle(&mut c, &unknown), Lifecycle::Unknown);
    let video = |c: &mut Control, id: &Id| owner(c, |x| x.camera_video(id));
    assert!(video(&mut c, &a).is_ok() && video(&mut c, &b).is_ok());
    assert!(matches!(
        video(&mut c, &d),
        Err(Error::Rule("camera_disabled"))
    ));
    assert!(matches!(
        video(&mut c, &unknown),
        Err(Error::Rule("not_found"))
    ));
    // Reads of a disabled camera keep answering.
    assert!(owner(&mut c, |x| x.camera_access(&d, false, true)).is_ok());
    assert!(owner(&mut c, |x| x.archive_name(&d)).is_ok());
}

/// The lifecycle generation moves with every change into or out of Disabled, whether by the state
/// route, a full replacement or an import, and with the removal; a change between Active and Hidden, or a rename,
/// leaves it. Video opened under an older generation is `camera_disabled` even once the camera is Active again.
#[test]
fn the_lifecycle_generation_moves_into_and_out_of_disabled_and_on_removal_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let generation = |c: &mut Control| owner(c, |a| a.lifecycle_generation(&id)).unwrap();
    assert_eq!(generation(&mut c), 0);
    set_state(&mut c, &id, CameraState::Hidden);
    set_state(&mut c, &id, CameraState::Active);
    let version = camera(&mut c, &id).version;
    let mut renamed = camera_body(true);
    renamed["name"] = json!("Back gate");
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &id,
            Condition::Match(version.into()),
            renamed,
        )
    })
    .unwrap();
    assert_eq!(
        generation(&mut c),
        0,
        "Hidden, Active and a rename leave it"
    );

    set_state(&mut c, &id, CameraState::Disabled);
    assert_eq!(generation(&mut c), 1);
    let (_, disabled_backup) = owner(&mut c, |a| a.export_config_schema(1)).unwrap();
    assert!(matches!(
        owner(&mut c, |a| a.camera_video_since(&id, 0)),
        Err(Error::Rule("camera_disabled"))
    ));
    set_state(&mut c, &id, CameraState::Hidden);
    assert_eq!(generation(&mut c), 2);
    // Opened before the disable: refused though the camera is Hidden now; opened after it: served.
    assert!(matches!(
        owner(&mut c, |a| a.camera_video_since(&id, 0)),
        Err(Error::Rule("camera_disabled"))
    ));
    owner(&mut c, |a| a.camera_video_since(&id, 2)).unwrap();

    put_camera(&mut c, &id, false);
    put_camera(&mut c, &id, true);
    assert_eq!(generation(&mut c), 4, "a full replacement moves it too");

    import(&mut c, &disabled_backup).unwrap();
    assert_eq!(camera(&mut c, &id).value["state"], "disabled");
    assert_eq!(generation(&mut c), 5, "an import moves it too");

    let version = camera(&mut c, &id).version;
    owner(&mut c, |a| {
        a.remove_camera(
            &id,
            Condition::Match(version.into()),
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
    assert_eq!(generation(&mut c), 6, "the removal moves it");
    assert!(matches!(
        owner(&mut c, |a| a.camera_video_since(&id, 6)),
        Err(Error::Rule("not_found"))
    ));
}

#[test]
fn copying_settings_keeps_each_target_s_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let source = add_camera(&mut c);
    let hidden = add_camera(&mut c);
    let disabled = add_camera(&mut c);
    set_state(&mut c, &hidden, CameraState::Hidden);
    set_state(&mut c, &disabled, CameraState::Disabled);
    let target = |c: &mut Control, id: &Id| sw_api::PutTarget {
        camera_id: id.clone(),
        version: camera(c, id).version,
    };
    let input = sw_api::CopySettings {
        source: target(&mut c, &source),
        targets: vec![target(&mut c, &hidden), target(&mut c, &disabled)],
        sections: vec![sw_api::Section::Retention, sw_api::Section::Recording],
    };
    let key = id().unwrap();
    owner(&mut c, |a| {
        a.copy_settings(
            input,
            Receipt {
                key: &key,
                method: "POST",
                target: "/v0/settings/copy",
                content_type: "application/json",
                body: b"copy",
            },
        )
    })
    .unwrap();
    assert_eq!(camera(&mut c, &hidden).value["state"], "hidden");
    assert_eq!(catalog(&mut c, &hidden)["state"], "hidden");
    assert_eq!(camera(&mut c, &disabled).value["state"], "disabled");
    assert_eq!(catalog(&mut c, &disabled)["state"], "disabled");
    assert_eq!(catalog(&mut c, &disabled)["enabled"], false);
}

#[test]
fn an_ov1_schema_2_import_upgrades_camera_text_and_a_new_export_preserves_the_choice() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let [following, custom, empty] = std::array::from_fn(|_| add_camera(&mut c));
    let seed = sw_api::default_text_overlays();
    let mut custom_rows = seed.clone();
    custom_rows[0].margin_pct = 4;
    let (_, schema2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let mut ov1: toml::Table = toml::from_str(&schema2).unwrap();
    ov1["viewing"]
        .as_table_mut()
        .unwrap()
        .remove("default_text_overlays");
    for (id, rows) in [
        (&following, seed.clone()),
        (&custom, custom_rows.clone()),
        (&empty, vec![]),
    ] {
        let fields = ov1["cameras"][id.as_str()].as_table_mut().unwrap();
        fields.remove("text_overlays_follow_defaults");
        fields.insert("text_overlays".into(), toml::Value::try_from(rows).unwrap());
    }
    ov1["cameras"][following.as_str()]["text_overlays"]
        .as_array_mut()
        .unwrap()[0]
        .as_table_mut()
        .unwrap()
        .insert("style".into(), toml::Value::Table(toml::Table::new()));
    import(&mut c, &toml::to_string(&ov1).unwrap()).unwrap();
    assert_eq!(
        camera(&mut c, &following).value["text_overlays_follow_defaults"],
        true
    );
    assert_eq!(
        camera(&mut c, &custom).value["text_overlays_follow_defaults"],
        false
    );
    assert_eq!(
        catalog(&mut c, &custom)["text_overlays"],
        json!(custom_rows)
    );
    assert_eq!(catalog(&mut c, &empty)["text_overlays"], json!([]));

    let (_, schema2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let mut changed: toml::Table = toml::from_str(&schema2).unwrap();
    let mut defaults = seed.clone();
    defaults[0].margin_pct = 8;
    changed["viewing"]["default_text_overlays"] = toml::Value::try_from(defaults.clone()).unwrap();
    let fields = changed["cameras"][custom.as_str()].as_table_mut().unwrap();
    fields.insert(
        "text_overlays".into(),
        toml::Value::try_from(seed.clone()).unwrap(),
    );
    import(&mut c, &toml::to_string(&changed).unwrap()).unwrap();
    assert_eq!(
        catalog(&mut c, &following)["text_overlays"],
        json!(defaults)
    );
    assert_eq!(catalog(&mut c, &custom)["text_overlays"], json!(seed));
    assert_eq!(catalog(&mut c, &empty)["text_overlays"], json!([]));
    let (_, exported) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    assert_eq!(toml::from_str::<toml::Table>(&exported).unwrap(), changed);
}

#[test]
fn camera_text_put_requires_an_explicit_list_or_reset() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let mut put = |members: Value| {
        let version = camera(&mut c, &id).version;
        let mut body = camera_body(true);
        body.as_object_mut()
            .unwrap()
            .extend(members.as_object().unwrap().clone());
        owner(&mut c, |a| {
            a.put_resource(
                ResourceKind::Camera,
                &id,
                Condition::Match(version.into()),
                body,
            )
        })
    };
    assert!(matches!(
        put(json!({"text_overlays_follow_defaults":false})),
        Err(Error::Detail {
            code: "invalid_value",
            ..
        })
    ));
    assert!(matches!(
        put(json!({"text_overlays_follow_defaults":true,"text_overlays":[]})),
        Err(Error::Detail {
            code: "invalid_value",
            ..
        })
    ));
    let own = put(json!({"text_overlays": sw_api::default_text_overlays()})).unwrap();
    assert_eq!(own.value["text_overlays_follow_defaults"], false);
    let empty = put(json!({"text_overlays":[]})).unwrap();
    assert_eq!(empty.value["text_overlays"], json!([]));
    assert_eq!(put(json!({})).unwrap().value, empty.value);
    let reset = put(json!({"text_overlays_follow_defaults":true})).unwrap();
    assert_eq!(reset.value["text_overlays_follow_defaults"], true);
    assert!(reset.value.get("text_overlays").is_none());
}

#[test]
fn copying_viewing_text_checks_the_viewing_clock_in_the_camera_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let before = camera(&mut c, &id);
    let viewing = owner(&mut c, |a| a.viewing()).unwrap();
    let mut draft = camera_body(true);
    draft["text_overlays"] = json!(viewing.value.default_text_overlays);
    draft["text_overlays_viewing_version"] = json!(viewing.version);

    let mut changed = sw_api::PutViewing::from(viewing.value);
    changed.default_text_overlays = Some(vec![]);
    let current = owner(&mut c, |a| {
        a.put_viewing(Condition::Match(viewing.version.into()), changed)
    })
    .unwrap();
    let save = |c: &mut Control, draft| {
        owner(c, |a| {
            a.put_resource(
                ResourceKind::Camera,
                &id,
                Condition::Match(before.version.into()),
                draft,
            )
        })
    };
    assert!(matches!(save(&mut c, draft.clone()), Err(Error::Detail {
        code: "stale_version", field: Some(field), ..
    }) if field == "text_overlays_viewing_version"));
    assert_eq!(camera(&mut c, &id).version, before.version);
    assert_eq!(catalog(&mut c, &id)["text_overlays"], json!([]));

    draft["text_overlays_viewing_version"] = json!(current.version);
    let saved = save(&mut c, draft.clone()).unwrap();
    assert_eq!(saved.value["text_overlays"], draft["text_overlays"]);
    assert!(saved.value.get("text_overlays_viewing_version").is_none());
}
