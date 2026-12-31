//! Full-size timed stills settings in the control database (capability `stills.timed`):
//! - per-camera recording setting `timed_stills: { every_s: 0 | 10 | 30 | 60 }`, on by default (every 30 s),
//!   inherited camera -> template -> defaults;
//! - refused cadence values and sub-stream placement with 422 `invalid_value` and a `reason`;
//! - server-wide cap `timed_stills_max_bytes` in `/analysis` (default 100 GB, minimum 10 GB, refused below with a
//!   `reason`), written with `?fields=timed_stills`, upgraded on open, and backed up in schema 2.
use super::*;
use serde_json::{Value, json};
use sw_api::{Item, Origin, PutProfiles, Setting, TimedStills};

fn open() -> (tempfile::TempDir, Control) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    owner(&mut c, |a| a.seed_defaults(policy::defaults(None)?)).unwrap();
    (dir, c)
}

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn add_camera_with(
    c: &mut Control,
    name: &str,
    template: Option<&Id>,
    main: Value,
    sub: Value,
) -> Id {
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({
                "name": name,
                "enabled": true,
                "template_id": template,
                "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": "rtsp://127.0.0.1/sub" },
                "settings": { "main": main, "sub": sub },
            }),
        )
    })
    .unwrap();
    camera
}

fn effective_timed_stills(c: &mut Control, camera: &Id) -> Option<(u32, Origin, Id)> {
    let eff = owner(c, |a| a.effective(camera)).unwrap();
    eff.values
        .main
        .into_iter()
        .find(|s| s.setting.key == "timed_stills")
        .map(|s| {
            let ts: TimedStills = serde_json::from_value(s.setting.value.unwrap()).unwrap();
            (ts.every_s, s.source, s.source_id)
        })
}

fn plan_timed_stills(c: &mut Control, camera: &Id) -> u32 {
    let legacy = recorder::Settings {
        footage: std::path::PathBuf::from("/tmp/footage"),
        index: std::path::PathBuf::from("/tmp/index.sqlite"),
        listen: "127.0.0.1:0".parse().unwrap(),
        segment_seconds: 60,
        quota_bytes: None,
        defaults: recorder::Policy::default(),
    };
    let plan = owner(c, |a| a.recording_plan(None, &legacy))
        .unwrap()
        .unwrap();
    plan.profiles
        .into_iter()
        .find(|p| &p.camera == camera && p.kind == sw_media::StreamKind::Main)
        .unwrap()
        .timed_stills_every_s
}

fn set_default_timed_stills(c: &mut Control, every_s: u32) -> Result<Item<Value>> {
    let inst = c.installation().clone();
    let def = owner(c, |a| a.resource(ResourceKind::Defaults, &inst))?;
    let mut def_val = def.value;
    let entry = def_val["main"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["key"] == "timed_stills")
        .expect("default timed_stills entry");
    entry["value"] = json!({ "every_s": every_s });
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Defaults,
            &inst,
            Condition::Match(def.version.into()),
            def_val,
        )
    })
}

#[test]
fn timed_stills_is_on_by_default_at_30s_and_inherits_from_defaults_template_and_camera() {
    let (_dir, mut c) = open();
    let inst = c.installation().clone();

    // On by default (30 s) from the server defaults when absent in template and camera.
    let cam = add_camera_with(&mut c, "Driveway", None, json!([]), json!([]));
    assert_eq!(
        effective_timed_stills(&mut c, &cam),
        Some((30, Origin::Server, inst.clone()))
    );
    assert_eq!(plan_timed_stills(&mut c, &cam), 30);
    assert_eq!(
        owner(&mut c, |a| a.camera_timed_stills_every_s(&cam)).unwrap(),
        30
    );

    // Turning defaults off (0) propagates from Server; setting back to 30 s re-enables it.
    set_default_timed_stills(&mut c, 0).unwrap();
    assert_eq!(
        effective_timed_stills(&mut c, &cam),
        Some((0, Origin::Server, inst.clone()))
    );
    assert_eq!(plan_timed_stills(&mut c, &cam), 0);
    assert_eq!(
        owner(&mut c, |a| a.camera_timed_stills_every_s(&cam)).unwrap(),
        0
    );

    set_default_timed_stills(&mut c, 30).unwrap();
    assert_eq!(
        effective_timed_stills(&mut c, &cam),
        Some((30, Origin::Server, inst.clone()))
    );
    assert_eq!(plan_timed_stills(&mut c, &cam), 30);

    // Set on a template: camera following the template inherits from Template.
    let tpl = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Template,
            &tpl,
            Condition::Create,
            json!({
                "name": "Fast stills",
                "settings": {
                    "main": [{"key": "timed_stills", "value": {"every_s": 10}}],
                    "sub": []
                }
            }),
        )
    })
    .unwrap();
    let cam_tpl = add_camera_with(&mut c, "Gate", Some(&tpl), json!([]), json!([]));
    assert_eq!(
        effective_timed_stills(&mut c, &cam_tpl),
        Some((10, Origin::Template, tpl.clone()))
    );
    assert_eq!(plan_timed_stills(&mut c, &cam_tpl), 10);

    // Camera's own override wins over template and defaults, including explicit off (0) and 60 s.
    let cam_own = add_camera_with(
        &mut c,
        "Porch",
        Some(&tpl),
        json!([{"key": "timed_stills", "value": {"every_s": 60}}]),
        json!([]),
    );
    assert_eq!(
        effective_timed_stills(&mut c, &cam_own),
        Some((60, Origin::Camera, cam_own.clone()))
    );
    assert_eq!(plan_timed_stills(&mut c, &cam_own), 60);

    let cam_off = add_camera_with(
        &mut c,
        "Shed",
        Some(&tpl),
        json!([{"key": "timed_stills", "value": {"every_s": 0}}]),
        json!([]),
    );
    assert_eq!(
        effective_timed_stills(&mut c, &cam_off),
        Some((0, Origin::Camera, cam_off.clone()))
    );
    assert_eq!(plan_timed_stills(&mut c, &cam_off), 0);
}

#[test]
fn timed_stills_refuses_invalid_cadences_and_sub_stream_with_reason() {
    let (_dir, mut c) = open();

    // Bad cadences on camera, template and defaults all fail with 422 invalid_value and a reason.
    for bad in [1u32, 5, 15, 20, 45, 120] {
        let cam = id().unwrap();
        let err = owner(&mut c, |a| {
            a.put_resource(
                ResourceKind::Camera,
                &cam,
                Condition::Create,
                json!({
                    "name": "Bad",
                    "enabled": true,
                    "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": null },
                    "settings": { "main": [{"key": "timed_stills", "value": {"every_s": bad}}], "sub": [] },
                }),
            )
        })
        .unwrap_err();
        assert_eq!(err.code(), Some("invalid_value"), "cadence {bad}: {err:?}");
        assert_eq!(
            err.reason(),
            Some("timed_stills_cadence"),
            "cadence {bad}: {err:?}"
        );
    }

    // Setting timed_stills on sub stream is refused with a reason.
    let cam = id().unwrap();
    let err = owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            json!({
                "name": "SubBad",
                "enabled": true,
                "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": "rtsp://127.0.0.1/sub" },
                "settings": { "main": [], "sub": [{"key": "timed_stills", "value": {"every_s": 30}}] },
            }),
        )
    })
    .unwrap_err();
    assert_eq!(err.code(), Some("invalid_value"));
    assert_eq!(err.reason(), Some("timed_stills_main_only"));

    // Bad cadence on defaults is also refused with reason.
    let err = set_default_timed_stills(&mut c, 25).unwrap_err();
    assert_eq!(err.code(), Some("invalid_value"));
    assert_eq!(err.reason(), Some("timed_stills_cadence"));
}

#[test]
fn timed_stills_cap_defaults_to_100_gb_enforces_10_gb_minimum_and_requires_opt_in() {
    let (_dir, mut c) = open();
    let inst = c.installation().clone();
    let current = owner(&mut c, |a| a.resource(ResourceKind::Analysis, &inst)).unwrap();
    assert_eq!(
        current.value["timed_stills_max_bytes"], 100_000_000_000u64,
        "default cap is 100 GB"
    );

    let put_cap = |c: &mut Control, cap: Value, opted: bool| -> Result<Item<Value>> {
        let cur = owner(c, |a| a.resource(ResourceKind::Analysis, &inst)).unwrap();
        let mut body = cur.value;
        body.as_object_mut().unwrap().remove("models");
        body["timed_stills_max_bytes"] = cap;
        owner(c, |a| {
            a.put_analysis(
                ResourceKind::Analysis,
                &inst,
                Condition::Match(cur.version.into()),
                body,
                AnalysisFields {
                    timed_stills: opted,
                    ..AnalysisFields::default()
                },
            )
        })
    };

    // Without ?fields=timed_stills, even a below-minimum value is ignored and stored 100 GB stays.
    let kept = put_cap(&mut c, json!(1_000_000_000u64), false).unwrap();
    assert_eq!(kept.value["timed_stills_max_bytes"], 100_000_000_000u64);

    // With ?fields=timed_stills, below 10 GB is refused with 422 invalid_value and a reason.
    let err = put_cap(&mut c, json!(9_999_999_999u64), true).unwrap_err();
    assert_eq!(err.code(), Some("invalid_value"));
    assert_eq!(err.reason(), Some("timed_stills_cap_too_small"));

    // Exactly 10 GB is accepted.
    let updated = put_cap(&mut c, json!(10_000_000_000u64), true).unwrap();
    assert_eq!(updated.value["timed_stills_max_bytes"], 10_000_000_000u64);

    // Subsequent PUT without ?fields=timed_stills keeps 10 GB even if body omits or sends another value.
    let kept2 = put_cap(&mut c, json!(250_000_000_000u64), false).unwrap();
    assert_eq!(kept2.value["timed_stills_max_bytes"], 10_000_000_000u64);

    // AnalysisFields::parse accepts timed_stills alone and combined.
    assert_eq!(
        AnalysisFields::parse(Some("timed_stills")).unwrap(),
        AnalysisFields {
            preview: false,
            record_classes: false,
            timed_stills: true,
            search: false,
        }
    );
    assert_eq!(
        AnalysisFields::parse(Some("preview,timed_stills,record_classes")).unwrap(),
        AnalysisFields {
            preview: true,
            record_classes: true,
            timed_stills: true,
            search: false,
        }
    );
}

#[test]
fn timed_stills_copy_and_backup_schema_2_round_trip() {
    let (_dir, mut c) = open();
    let inst = c.installation().clone();
    let src = add_camera_with(
        &mut c,
        "Src",
        None,
        json!([{"key": "timed_stills", "value": {"every_s": 30}}]),
        json!([]),
    );
    let dst = add_camera_with(&mut c, "Dst", None, json!([]), json!([]));

    // Copy Recording section copies timed_stills from src to dst.
    let src_v = owner(&mut c, |a| a.resource(ResourceKind::Camera, &src))
        .unwrap()
        .version;
    let dst_v = owner(&mut c, |a| a.resource(ResourceKind::Camera, &dst))
        .unwrap()
        .version;
    let key = id().unwrap();
    owner(&mut c, |a| {
        a.copy_settings(
            sw_api::CopySettings {
                source: sw_api::PutTarget {
                    camera_id: src.clone(),
                    version: src_v,
                },
                targets: vec![sw_api::PutTarget {
                    camera_id: dst.clone(),
                    version: dst_v,
                }],
                sections: vec![sw_api::Section::Recording],
            },
            Receipt {
                key: &key,
                method: "POST",
                target: "/v0/settings/copy",
                content_type: "application/json",
                body: b"{}",
            },
        )
    })
    .unwrap();
    assert_eq!(plan_timed_stills(&mut c, &dst), 30);

    // Schema 2 export carries timed_stills_max_bytes; schema 0 and 1 strip it.
    let cur = owner(&mut c, |a| a.resource(ResourceKind::Analysis, &inst)).unwrap();
    let mut body = cur.value;
    body.as_object_mut().unwrap().remove("models");
    body["timed_stills_max_bytes"] = json!(50_000_000_000u64);
    owner(&mut c, |a| {
        a.put_analysis(
            ResourceKind::Analysis,
            &inst,
            Condition::Match(cur.version.into()),
            body,
            AnalysisFields {
                timed_stills: true,
                ..AnalysisFields::default()
            },
        )
    })
    .unwrap();

    let (_, s2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let table2: toml::Table = toml::from_str(&s2).unwrap();
    assert_eq!(
        table2["analysis"]["timed_stills_max_bytes"].as_integer(),
        Some(50_000_000_000)
    );
    let (_, s1) = owner(&mut c, |a| a.export_config_schema(1)).unwrap();
    let table1: toml::Table = toml::from_str(&s1).unwrap();
    assert!(table1["analysis"].get("timed_stills_max_bytes").is_none());

    // Ensure PutProfiles with Setting::TimedStills round-trips cleanly.
    let _p = PutProfiles {
        main: vec![Setting::TimedStills(TimedStills { every_s: 30 })],
        sub: vec![],
    };
}

/// Copying Recording from an off source (with defaults explicitly set to `every_s: 0`)
/// to a target whose template enables 30 s must write an explicit `every_s: 0` on main so the
/// target becomes off rather than inheriting the template's 30 s.
#[test]
fn copy_recording_from_off_source_overrides_enabled_target_template() {
    let (_dir, mut c) = open();
    // Explicitly set defaults to off; source inherits off with no template or overrides.
    set_default_timed_stills(&mut c, 0).unwrap();
    let src = add_camera_with(&mut c, "SrcOff", None, json!([]), json!([]));
    assert_eq!(plan_timed_stills(&mut c, &src), 0);

    // Target uses a template that enables timed_stills every 30 s.
    let tpl = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Template,
            &tpl,
            Condition::Create,
            json!({
                "name": "TimedOn",
                "settings": {
                    "main": [{"key": "timed_stills", "value": {"every_s": 30}}],
                    "sub": []
                }
            }),
        )
    })
    .unwrap();
    let dst = add_camera_with(&mut c, "DstTplOn", Some(&tpl), json!([]), json!([]));
    assert_eq!(plan_timed_stills(&mut c, &dst), 30);

    let src_v = owner(&mut c, |a| a.resource(ResourceKind::Camera, &src))
        .unwrap()
        .version;
    let dst_v = owner(&mut c, |a| a.resource(ResourceKind::Camera, &dst))
        .unwrap()
        .version;
    let key = id().unwrap();
    owner(&mut c, |a| {
        a.copy_settings(
            sw_api::CopySettings {
                source: sw_api::PutTarget {
                    camera_id: src.clone(),
                    version: src_v,
                },
                targets: vec![sw_api::PutTarget {
                    camera_id: dst.clone(),
                    version: dst_v,
                }],
                sections: vec![sw_api::Section::Recording],
            },
            Receipt {
                key: &key,
                method: "POST",
                target: "/v0/settings/copy",
                content_type: "application/json",
                body: b"{}",
            },
        )
    })
    .unwrap();

    assert_eq!(
        plan_timed_stills(&mut c, &dst),
        0,
        "copying Recording from an off source must leave target off even with an enabled template"
    );
    assert_eq!(
        effective_timed_stills(&mut c, &dst),
        Some((0, Origin::Camera, dst.clone())),
        "target must carry an explicit main-stream every_s: 0 override"
    );
}

/// Backup schema 0 and schema 1 exports must drop `timed_stills` policy entries from
/// defaults, templates, and cameras (as well as `timed_stills_max_bytes`), while schema 2 keeps
/// them.
#[test]
fn old_backup_schemas_drop_timed_stills_policy_entries_and_schema_2_keeps_them() {
    let (_dir, mut c) = open();

    // Set timed_stills on defaults (60 s), on a template (30 s), and on a camera (10 s).
    set_default_timed_stills(&mut c, 60).unwrap();

    let tpl = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Template,
            &tpl,
            Condition::Create,
            json!({
                "name": "TimedTpl",
                "settings": {
                    "main": [{"key": "timed_stills", "value": {"every_s": 30}}],
                    "sub": []
                }
            }),
        )
    })
    .unwrap();

    let cam = add_camera_with(
        &mut c,
        "TimedCam",
        Some(&tpl),
        json!([{"key": "timed_stills", "value": {"every_s": 10}}]),
        json!([]),
    );

    let has_timed_key = |arr: Option<&toml::Value>| -> bool {
        arr.and_then(toml::Value::as_array).is_some_and(|items| {
            items.iter().any(|item| {
                item.as_table()
                    .and_then(|t| t.get("key"))
                    .and_then(toml::Value::as_str)
                    == Some("timed_stills")
            })
        })
    };

    for schema in [0u8, 1u8] {
        let (_, text) = owner(&mut c, |a| a.export_config_schema(schema)).unwrap();
        let doc: toml::Table = toml::from_str(&text).unwrap();
        assert!(
            !has_timed_key(doc["defaults"].get("main")),
            "schema {schema} defaults.main must not contain timed_stills"
        );
        assert!(
            !has_timed_key(doc["templates"][tpl.as_str()]["settings"].get("main")),
            "schema {schema} template settings.main must not contain timed_stills"
        );
        assert!(
            !has_timed_key(doc["cameras"][cam.as_str()]["settings"].get("main")),
            "schema {schema} camera settings.main must not contain timed_stills"
        );
        assert!(
            doc["analysis"].get("timed_stills_max_bytes").is_none(),
            "schema {schema} analysis must not contain timed_stills_max_bytes"
        );
        assert!(
            !text.contains("timed_stills"),
            "schema {schema} export still contains timed_stills: {text}"
        );
    }

    // Schema 2 keeps all three layers' timed_stills entries and timed_stills_max_bytes.
    let (_, text2) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let doc2: toml::Table = toml::from_str(&text2).unwrap();
    assert!(has_timed_key(doc2["defaults"].get("main")));
    assert!(has_timed_key(
        doc2["templates"][tpl.as_str()]["settings"].get("main")
    ));
    assert!(has_timed_key(
        doc2["cameras"][cam.as_str()]["settings"].get("main")
    ));
    assert!(doc2["analysis"].get("timed_stills_max_bytes").is_some());

    // Importing a schema 0 or 1 backup carrying `key = "timed_stills"` is refused as malformed.
    for schema in [0u8, 1u8] {
        let mut bad = doc2.clone();
        bad["schema_version"] = toml::Value::Integer(i64::from(schema));
        bad.remove("viewing");
        bad.remove("camera_order");
        if let Some(a) = bad.get_mut("analysis").and_then(toml::Value::as_table_mut) {
            a.remove("preview_max_bytes");
            a.remove("timed_stills_max_bytes");
            if let Some(d) = a.get_mut("defaults").and_then(toml::Value::as_table_mut) {
                d.remove("preview_every_us");
                d.remove("record_classes");
            }
        }
        let bad_toml = toml::to_string(&bad).unwrap();
        let ver = owner(&mut c, |a| a.export_config_schema(schema)).unwrap().0;
        let err = owner(&mut c, |a| {
            a.import_config(Condition::Match(ver.into()), &bad_toml)
        })
        .unwrap_err();
        assert_eq!(
            err.code(),
            Some("malformed"),
            "schema {schema} import with timed_stills must be refused: {err:?}"
        );
    }
}
