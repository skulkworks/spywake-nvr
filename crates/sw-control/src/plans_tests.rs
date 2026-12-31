//! A verified video plan's values saved as the camera's own by the server: the addresses and the leaves it
//! writes must be as the preview found them; anything else on the camera may have changed.
use super::plans::{OwnBaseline, OwnSaved};
use super::*;
use serde_json::{Value, json};
use sw_api::{Profile, ReadSetting};

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn add_camera(c: &mut Control) -> Id {
    let camera = id().unwrap();
    let body = json!({
        "name": "Gate",
        "enabled": true,
        "management": {"url": "http://127.0.0.1:8080/onvif/device_service", "driver": "onvif"},
        "endpoints": {"main": "rtsp://127.0.0.1/main", "sub": "rtsp://127.0.0.1/sub"},
        "settings": {"main": [{"key": "fps", "value": 15.0}], "sub": []},
    });
    owner(c, |a| {
        a.put_resource(ResourceKind::Camera, &camera, Condition::Create, body)
    })
    .unwrap();
    camera
}

fn camera(c: &mut Control, camera: &Id) -> sw_api::Item<Value> {
    owner(c, |a| a.resource(ResourceKind::Camera, camera)).unwrap()
}

/// Replace the camera at its current version with `edit` applied, as an editor would.
fn edit(c: &mut Control, id: &Id, edit: impl FnOnce(&mut Value)) {
    let item = camera(c, id);
    let mut value = item.value;
    edit(&mut value);
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            id,
            Condition::Match(item.version.into()),
            value,
        )
    })
    .unwrap();
}

/// The camera item as a whole, version included.
fn whole(c: &mut Control, id: &Id) -> Value {
    serde_json::to_value(camera(c, id)).unwrap()
}

fn baseline(c: &mut Control, id: &Id) -> OwnBaseline {
    owner(c, |a| a.own_baseline(id)).unwrap()
}

fn leaves(list: Value) -> Vec<ReadSetting> {
    serde_json::from_value(list).unwrap()
}

fn save(c: &mut Control, id: &Id, base: &OwnBaseline, values: Value) -> Result<OwnSaved> {
    owner(c, |a| {
        a.save_video_own(id, base, &Profile::Main, &leaves(values), None)
    })
}

/// The save after a person reviewed version `version`.
fn save_reviewed(
    c: &mut Control,
    id: &Id,
    base: &OwnBaseline,
    values: Value,
    version: u64,
) -> Result<OwnSaved> {
    owner(c, |a| {
        a.save_video_own(id, base, &Profile::Main, &leaves(values), Some(version))
    })
}

#[test]
fn a_reviewed_save_writes_over_a_changed_leaf_only_at_the_version_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let base = baseline(&mut c, &id);
    edit(&mut c, &id, |v| {
        v["settings"]["main"] = json!([{"key":"bitrate_bps","value":5000000}]);
    });
    let wanted = json!([{"key":"bitrate_bps","value":2048000}]);
    let before = whole(&mut c, &id);
    match save_reviewed(&mut c, &id, &base, wanted.clone(), 1) {
        Err(Error::Stale(Some(2))) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(whole(&mut c, &id), before);
    let saved = save_reviewed(&mut c, &id, &base, wanted, 2).unwrap();
    assert_eq!(saved, OwnSaved::Saved(3));
    assert_eq!(
        camera(&mut c, &id).value["settings"]["main"],
        json!([{"key":"bitrate_bps","value":2048000}])
    );
}

#[test]
fn a_reviewed_save_on_a_moved_sub_address_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let base = baseline(&mut c, &id);
    edit(&mut c, &id, |v| {
        v["endpoints"]["sub"] = json!("rtsp://127.0.0.1/other")
    });
    let before = whole(&mut c, &id);
    let saved = save_reviewed(
        &mut c,
        &id,
        &base,
        json!([{"key":"time_server","value":"ntp.example"}]),
        2,
    )
    .unwrap();
    assert_eq!(saved, OwnSaved::AddressChanged);
    assert_eq!(whole(&mut c, &id), before);
}

#[test]
fn a_verified_plan_s_values_are_saved_on_its_stream_and_its_time_server_on_both() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let base = baseline(&mut c, &id);
    let saved = save(
        &mut c,
        &id,
        &base,
        json!([{"key":"bitrate_bps","value":2048000},{"key":"fps","value":10.0},{"key":"time_server","value":"ntp.example"}]),
    )
    .unwrap();
    assert_eq!(saved, OwnSaved::Saved(2));
    let now = camera(&mut c, &id);
    assert_eq!(u64::from(now.version), 2);
    assert_eq!(
        now.value["settings"],
        json!({
            "main": [{"key":"fps","value":10.0},{"key":"bitrate_bps","value":2048000},{"key":"time_server","value":"ntp.example"}],
            "sub": [{"key":"time_server","value":"ntp.example"}],
        })
    );
}

#[test]
fn a_rename_or_another_leaf_changed_since_the_preview_is_no_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let base = baseline(&mut c, &id);
    edit(&mut c, &id, |v| {
        v["name"] = json!("Renamed");
        v["settings"]["sub"] = json!([{"key":"fps","value":5.0}]);
    });
    let saved = save(
        &mut c,
        &id,
        &base,
        json!([{"key":"bitrate_bps","value":2048000}]),
    )
    .unwrap();
    assert_eq!(saved, OwnSaved::Saved(3));
    let now = camera(&mut c, &id).value;
    assert_eq!(now["name"], "Renamed");
    assert_eq!(now["settings"]["sub"], json!([{"key":"fps","value":5.0}]));
    assert_eq!(
        now["settings"]["main"][1],
        json!({"key":"bitrate_bps","value":2048000})
    );
}

#[test]
fn a_leaf_the_save_writes_changed_since_the_preview_saves_nothing_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let base = baseline(&mut c, &id);
    // Another device set the time server (on both streams, as it must be) and Main's frame rate meanwhile.
    edit(&mut c, &id, |v| {
        v["settings"]["main"] =
            json!([{"key":"fps","value":12.0},{"key":"time_server","value":"old.example"}]);
        v["settings"]["sub"] = json!([{"key":"time_server","value":"old.example"}]);
    });
    let before = whole(&mut c, &id);
    let saved = save(
        &mut c,
        &id,
        &base,
        json!([{"key":"fps","value":10.0},{"key":"time_server","value":"ntp.example"}]),
    )
    .unwrap();
    assert_eq!(
        saved,
        OwnSaved::ChangedSince(vec![
            (Profile::Main, "fps".into()),
            (Profile::Main, "time_server".into()),
            (Profile::Sub, "time_server".into())
        ])
    );
    assert_eq!(whole(&mut c, &id), before, "something was saved");
}

#[test]
fn a_moved_address_saves_nothing() {
    for (what, change) in [
        (
            "management",
            json!(["management", {"url": "http://127.0.0.2:8080/onvif/device_service", "driver": "onvif"}]),
        ),
        (
            "main",
            json!(["endpoints", {"main": "rtsp://127.0.0.2/main", "sub": "rtsp://127.0.0.1/sub"}]),
        ),
        (
            "sub",
            json!(["endpoints", {"main": "rtsp://127.0.0.1/main", "sub": "rtsp://127.0.0.2/sub"}]),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Control::open(dir.path()).unwrap();
        let id = add_camera(&mut c);
        let base = baseline(&mut c, &id);
        edit(&mut c, &id, |v| {
            v[change[0].as_str().unwrap()] = change[1].clone()
        });
        let before = whole(&mut c, &id);
        let saved = save(
            &mut c,
            &id,
            &base,
            json!([{"key":"bitrate_bps","value":2048000}]),
        )
        .unwrap();
        assert_eq!(saved, OwnSaved::AddressChanged, "{what}");
        assert_eq!(whole(&mut c, &id), before, "{what}: something was saved");
    }
}

#[test]
fn a_save_the_camera_checks_refuse_is_that_write_s_error_and_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let id = add_camera(&mut c);
    let base = baseline(&mut c, &id);
    let before = whole(&mut c, &id);
    // A plan takes any time server the camera does; the policy takes letters, digits, dots, colons and dashes.
    let saved = save(
        &mut c,
        &id,
        &base,
        json!([{"key":"time_server","value":"ntp_example"}]),
    );
    assert_eq!(saved.err().and_then(|e| e.code()), Some("invalid_value"));
    assert_eq!(whole(&mut c, &id), before);
}
