//! The import preview in the control database: blockers, warnings, what changes and the
//! passwords to enter again, with nothing written; and omission keeping the server's values in the import as well.
use super::*;
use crate::Dropping;
use serde_json::{Value, json};
use sw_api::{
    Delivery, ImportBlockerCode, ImportChangeKind, ImportItemKind, ImportPart, ImportPreview,
    ImportSection, ImportWarningCode, IssueKey, IssuedToken, PutGrant, PutUser, Redeem, Role,
};

fn open() -> (tempfile::TempDir, Control) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    owner(&mut c, |a| a.bootstrap()).unwrap();
    (dir, c)
}

fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/pairings",
        content_type: "application/json",
        body: b"{}",
    }
}

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn bearer(t: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: t.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

fn camera_body(name: &str) -> Value {
    json!({"name":name,"enabled":true,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}})
}

fn add_camera(c: &mut Control, name: &str) -> Id {
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            camera_body(name),
        )
    })
    .unwrap();
    camera
}

fn add_zone(c: &mut Control, camera: &Id, classes: Value) -> Id {
    let zone = id().unwrap();
    let body = json!({"camera_id":camera,"name":"Drive","polygon":[{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}],"classes":classes});
    owner(c, |a| {
        a.put_resource(ResourceKind::Zone, &zone, Condition::Create, body)
    })
    .unwrap();
    zone
}

fn config_version(c: &mut Control) -> u64 {
    owner(c, |a| a.config_version()).unwrap()
}

fn export(c: &mut Control, schema: u8) -> String {
    owner(c, |a| a.export_config_schema(schema)).unwrap().1
}

fn journal_head(c: &mut Control) -> i64 {
    owner(c, |a| {
        Ok(a.tx.query_row(
            "SELECT coalesce(max(revision),0) FROM control_journal",
            [],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// Every configuration row, to show that a preview leaves them as they were.
fn items(c: &mut Control) -> Vec<(String, String, i64, Option<String>)> {
    owner(c, |a| {
        let mut q =
            a.tx.prepare("SELECT kind,id,version,value FROM control_items ORDER BY kind,id")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

fn preview_as(
    c: &mut Control,
    who: Credential<'_>,
    key: &Id,
    version: u64,
    text: &str,
) -> Result<ImportPreview> {
    preview_with(c, who, key, Condition::Match(version), text, |_| {
        Ok(Dropping::Free)
    })
}

/// A preview whose look at each footage location the file drops answers `dropping`.
fn preview_with(
    c: &mut Control,
    who: Credential<'_>,
    key: &Id,
    condition: Condition,
    text: &str,
    dropping: impl Fn(&Id) -> Result<Dropping>,
) -> Result<ImportPreview> {
    let receipt = Receipt {
        key,
        method: "POST",
        target: "/v0/config/import-preview",
        content_type: "application/toml",
        body: text.as_bytes(),
    };
    c.authorized(who, "local", |a| {
        a.import_preview(condition, text, receipt, |_, id| dropping(id), None)
    })
}

/// Preview `text` against the current configuration, with a new key.
fn preview(c: &mut Control, text: &str) -> Result<ImportPreview> {
    let version = config_version(c);
    preview_as(c, Credential::Owner, &id().unwrap(), version, text)
}

fn import(c: &mut Control, text: &str) -> Result<(sw_api::Version, String)> {
    owner(c, |a| {
        let version = a.config_version()?;
        a.import_config(Condition::Match(version), text)
    })
}

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap()
}

fn text(table: &toml::Table) -> String {
    toml::to_string(table).unwrap()
}

/// Insert `value` at `path` of a TOML document, making the tables on the way.
fn insert(doc: &mut toml::Table, path: &[&str], value: Value) {
    let (last, tables) = path.split_last().unwrap();
    let mut at = doc;
    for name in tables {
        at = at
            .entry(*name)
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .unwrap();
    }
    at.insert((*last).into(), toml::Value::try_from(value).unwrap());
}

#[test]
fn an_omitted_camera_a_retired_id_and_a_changed_images_location_are_blockers() {
    let (_dir, mut c) = open();
    let yard = add_camera(&mut c, "Yard");
    let gone = add_camera(&mut c, "Gone");
    owner(&mut c, |a| {
        crate::removal_tests::removed(a, &gone, Condition::Match(1))
    })
    .unwrap();
    let mut doc = table(&export(&mut c, 1));
    // The file leaves out a camera the server has now.
    let porch = add_camera(&mut c, "Porch");
    // It brings back the removed camera's ID.
    let mut back = camera_body("Gone again");
    back["endpoints"].as_object_mut().unwrap().remove("sub");
    insert(&mut doc, &["cameras", gone.as_str()], back);
    // And it adds an images location, which only the offline move does.
    let images = id().unwrap();
    insert(
        &mut doc,
        &["storage", images.as_str()],
        json!({"name":"Stills","directory":"/Volumes/Nowhere/stills","purpose":"images","reserve_bytes":0}),
    );
    let file = text(&doc);
    let answer = preview(&mut c, &file).unwrap();
    let found: Vec<_> = answer
        .blockers
        .iter()
        .map(|b| (b.code, b.kind, b.id.clone(), b.name.as_str()))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                ImportBlockerCode::ImagesOffline,
                ImportItemKind::Location,
                images.clone(),
                "Stills"
            ),
            (
                ImportBlockerCode::RetiredId,
                ImportItemKind::Camera,
                gone.clone(),
                "Gone again"
            ),
            (
                ImportBlockerCode::UseRemoveAction,
                ImportItemKind::Camera,
                porch.clone(),
                "Porch"
            ),
        ]
    );
    assert!(answer.blockers.iter().all(|b| !b.message.is_empty()));
    // Blocked items are not listed as changes as well.
    assert!(answer.changes.cameras.is_empty(), "{:?}", answer.changes);
    assert!(answer.changes.locations.is_empty(), "{:?}", answer.changes);
    // The import refuses the same file, one blocker at a time, with the codes the preview gave.
    assert!(matches!(
        import(&mut c, &file),
        Err(Error::Rule("images_offline"))
    ));
    doc["storage"]
        .as_table_mut()
        .unwrap()
        .remove(images.as_str());
    assert!(matches!(
        import(&mut c, &text(&doc)),
        Err(Error::Rule("retired_id"))
    ));
    doc["cameras"].as_table_mut().unwrap().remove(gone.as_str());
    let left_out = import(&mut c, &text(&doc));
    assert!(
        matches!(&left_out, Err(Error::Detail { code: "use_remove_action", message, .. }) if message.contains(porch.as_str())),
        "{left_out:?}"
    );
    // Without them, nothing blocks.
    let fine = export(&mut c, 1);
    assert!(preview(&mut c, &fine).unwrap().blockers.is_empty());
    let _ = yard;
}

#[test]
fn a_schema_0_file_keeps_states_viewing_and_the_order() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let file = export(&mut c, 0);
    owner(&mut c, |x| {
        x.put_camera_state(&a, Condition::Match(1), sw_api::CameraState::Hidden)
    })
    .unwrap();
    owner(&mut c, |x| {
        let version = x.camera_order()?.version;
        x.put_camera_order(
            Condition::Match(version.into()),
            sw_api::PutCameraOrder {
                camera_ids: vec![b.clone(), a.clone()],
            },
        )
    })
    .unwrap();
    owner(&mut c, |x| {
        x.put_viewing(
            Condition::Match(1),
            sw_api::PutViewing {
                not_moving: sw_api::NotMoving::Hidden,
                ..Default::default()
            },
        )
    })
    .unwrap();
    let answer = preview(&mut c, &file).unwrap();
    assert_eq!(answer.schema_version, 0);
    assert!(answer.blockers.is_empty());
    assert!(answer.changes.cameras.is_empty(), "{:?}", answer.changes);
    assert!(!answer.changes.viewing && !answer.changes.camera_order);
    assert_eq!(
        answer.changes.kept,
        vec![
            ImportSection::Viewing,
            ImportSection::CameraOrder,
            ImportSection::Notifications,
            ImportSection::People
        ]
    );
    // The import agrees.
    let order = owner(&mut c, |x| x.camera_order()).unwrap();
    let viewing = owner(&mut c, |x| x.viewing()).unwrap();
    import(&mut c, &file).unwrap();
    assert_eq!(
        owner(&mut c, |x| x.camera_states()).unwrap()[&a],
        sw_api::CameraState::Hidden
    );
    assert_eq!(
        owner(&mut c, |x| x.camera_order())
            .unwrap()
            .value
            .camera_ids,
        order.value.camera_ids
    );
    assert_eq!(
        owner(&mut c, |x| x.viewing()).unwrap().version,
        viewing.version
    );
}

/// A file that names an optional Viewing field shows a change only when the value differs from the server's.
/// A file that leaves it out keeps the server's value in the preview and the import.
#[test]
fn the_preview_lists_viewing_for_optional_fields_only_when_the_file_changes_them() {
    let (_dir, mut c) = open();
    add_camera(&mut c, "A");
    owner(&mut c, |x| {
        x.put_viewing(
            Condition::Match(1),
            sw_api::PutViewing {
                plain_motion_tiles: Some(sw_api::PlainMotionTiles::On),
                not_moving_labels: Some(sw_api::NotMovingLabels::On),
                ..Default::default()
            },
        )
    })
    .unwrap();
    let doc = table(&export(&mut c, 2));
    let answer = preview(&mut c, &text(&doc)).unwrap();
    assert!(answer.blockers.is_empty(), "{:?}", answer.blockers);
    assert!(!answer.changes.viewing);
    assert!(!answer.changes.kept.contains(&ImportSection::Viewing));

    for field in ["plain_motion_tiles", "not_moving_labels"] {
        assert_eq!(doc["viewing"][field].as_str(), Some("on"));

        let mut without = doc.clone();
        without["viewing"].as_table_mut().unwrap().remove(field);
        let answer = preview(&mut c, &text(&without)).unwrap();
        assert!(answer.blockers.is_empty(), "{:?}", answer.blockers);
        assert!(!answer.changes.viewing);
        assert!(!answer.changes.kept.contains(&ImportSection::Viewing));
        let before = owner(&mut c, |x| x.viewing()).unwrap();
        import(&mut c, &text(&without)).unwrap();
        let after = owner(&mut c, |x| x.viewing()).unwrap();
        assert_eq!(after.version, before.version);
        assert_eq!(after.value, before.value);

        let mut off = doc.clone();
        insert(&mut off, &["viewing", field], json!("off"));
        assert!(preview(&mut c, &text(&off)).unwrap().changes.viewing);
        import(&mut c, &text(&off)).unwrap();
        assert_eq!(
            table(&export(&mut c, 2))["viewing"][field].as_str(),
            Some("off")
        );
        import(&mut c, &text(&doc)).unwrap();
    }
}

#[test]
fn what_changes_is_listed_per_section() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let zone = add_zone(&mut c, &a, json!([1]));
    let mut doc = table(&export(&mut c, 2));
    // Camera A: renamed, Hidden, with its own retention, and its zone's polygon moved.
    let camera = doc["cameras"][a.as_str()].as_table_mut().unwrap();
    camera.insert("name".into(), "A2".into());
    camera.insert("state".into(), "hidden".into());
    insert(
        &mut doc,
        &["cameras", a.as_str(), "settings", "main"],
        json!([{"key":"max_age_us","value":86_400_000_000u64}]),
    );
    insert(
        &mut doc,
        &["zones", zone.as_str(), "polygon"],
        json!([{"x":0.2,"y":0.2},{"x":0.6,"y":0.2},{"x":0.6,"y":0.6}]),
    );
    // Camera B: only its detection.
    insert(
        &mut doc,
        &["camera_analysis", b.as_str()],
        json!({"enabled": false}),
    );
    // A new preset, the defaults' recording, the order and Viewing.
    let preset = id().unwrap();
    insert(
        &mut doc,
        &["templates", preset.as_str()],
        json!({"name":"Night only","settings":{"main":[{"key":"mode","value":"incidents"}],"sub":[]}}),
    );
    let defaults = doc["defaults"]["main"].as_array_mut().unwrap();
    for setting in defaults.iter_mut() {
        if setting["key"].as_str() == Some("post_roll_us") {
            setting
                .as_table_mut()
                .unwrap()
                .insert("value".into(), toml::Value::Integer(30_000_000));
        }
    }
    insert(&mut doc, &["camera_order"], json!([b.as_str(), a.as_str()]));
    insert(&mut doc, &["viewing", "labels"], json!("class_confidence"));
    // A new location: its directory is checked only by the import.
    let location = id().unwrap();
    insert(
        &mut doc,
        &["storage", location.as_str()],
        json!({"name":"WD","directory":"/Volumes/WD/footage","purpose":"footage","reserve_bytes":0}),
    );
    // The stills space.
    insert(
        &mut doc,
        &["analysis", "preview_max_bytes"],
        json!(5_000_000_000u64),
    );
    let answer = preview(&mut c, &text(&doc)).unwrap();
    assert_eq!(answer.schema_version, 2);
    assert!(answer.blockers.is_empty(), "{:?}", answer.blockers);
    let changes = &answer.changes;
    let cameras: Vec<_> = changes
        .cameras
        .iter()
        .map(|c| (c.id.clone(), c.name.as_str(), c.change, c.parts.clone()))
        .collect();
    let mut expected = vec![
        (
            a.clone(),
            "A2",
            ImportChangeKind::Changed,
            vec![
                ImportPart::Name,
                ImportPart::State,
                ImportPart::Retention,
                ImportPart::Zones,
            ],
        ),
        (
            b.clone(),
            "B",
            ImportChangeKind::Changed,
            vec![ImportPart::Detection],
        ),
    ];
    expected.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(cameras, expected);
    assert_eq!(changes.zones.len(), 1);
    assert_eq!(changes.zones[0].parts, vec![ImportPart::Polygon]);
    assert_eq!(changes.zones[0].camera_id.as_ref(), Some(&a));
    assert_eq!(
        changes
            .presets
            .iter()
            .map(|p| (p.name.as_str(), p.change))
            .collect::<Vec<_>>(),
        vec![("Night only", ImportChangeKind::Added)]
    );
    assert_eq!(changes.defaults, vec![ImportPart::Recording]);
    assert_eq!(changes.detection, vec![ImportPart::StillsSpace]);
    assert!(changes.viewing && changes.camera_order);
    assert_eq!(
        changes.kept,
        vec![ImportSection::Notifications, ImportSection::People]
    );
    assert_eq!(
        changes
            .locations
            .iter()
            .map(|l| (l.id.clone(), l.change))
            .collect::<Vec<_>>(),
        vec![(location.clone(), ImportChangeKind::Added)]
    );
    let warnings: Vec<_> = answer
        .warnings
        .iter()
        .map(|w| (w.code, w.field.as_str()))
        .collect();
    assert_eq!(
        warnings,
        vec![(
            ImportWarningCode::CheckedWhenImported,
            format!("storage.{}.directory", location.as_str()).as_str()
        )]
    );
    // An export of the server compared with itself changes nothing.
    let same = export(&mut c, 2);
    let answer = preview(&mut c, &same).unwrap();
    assert!(
        answer.blockers.is_empty() && answer.warnings.is_empty() && answer.passwords.is_empty()
    );
    let none = sw_api::ImportChanges {
        kept: vec![ImportSection::Notifications, ImportSection::People],
        ..Default::default()
    };
    assert_eq!(answer.changes, none);
}

#[test]
fn a_new_login_and_one_without_a_password_are_listed_for_their_passwords() {
    let (_dir, mut c) = open();
    let saved = id().unwrap();
    let unsaved = id().unwrap();
    owner(&mut c, |a| {
        a.put_credential(
            &saved,
            Condition::Create,
            "Porch login",
            "admin",
            Some("login-saved"),
            None,
        )
    })
    .unwrap();
    let mut doc = table(&export(&mut c, 1));
    // One the server has, with its password; one the server has without (as a legacy import leaves it); one new.
    insert(
        &mut doc,
        &["credentials", unsaved.as_str()],
        json!({"name":"Yard login","username":"viewer"}),
    );
    owner(&mut c, |a| import_raw(a, &text(&doc))).unwrap();
    let mut doc = table(&export(&mut c, 1));
    let barn = id().unwrap();
    insert(
        &mut doc,
        &["credentials", barn.as_str()],
        json!({"name":"Barn login","username":"barn"}),
    );
    let camera = id().unwrap();
    let mut body = camera_body("Barn");
    body["endpoints"].as_object_mut().unwrap().remove("sub");
    body["credential_id"] = json!(barn);
    insert(&mut doc, &["cameras", camera.as_str()], body);
    let answer = preview(&mut c, &text(&doc)).unwrap();
    let passwords: Vec<_> = answer
        .passwords
        .iter()
        .map(|p| {
            (
                p.credential_id.clone(),
                p.name.as_str(),
                p.username.as_str(),
                p.new,
                p.camera_ids.clone(),
            )
        })
        .collect();
    let mut expected = vec![
        (
            barn.clone(),
            "Barn login",
            "barn",
            true,
            vec![camera.clone()],
        ),
        (unsaved.clone(), "Yard login", "viewer", false, vec![]),
    ];
    expected.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(passwords, expected);
    assert_eq!(
        answer
            .changes
            .logins
            .iter()
            .map(|l| (l.id.clone(), l.change))
            .collect::<Vec<_>>(),
        vec![(barn, ImportChangeKind::Added)]
    );
    // A password never appears in the answer.
    let json = serde_json::to_string(&answer).unwrap();
    assert!(!json.contains("login-saved"));
}

/// An import as PUT /configuration runs it, for setting up the server.
fn import_raw(a: &mut Authorized<'_>, text: &str) -> Result<(sw_api::Version, String)> {
    let version = a.config_version()?;
    a.import_config(Condition::Match(version), text)
}

#[test]
fn a_stale_etag_gives_412_with_the_current_version() {
    let (_dir, mut c) = open();
    let file = export(&mut c, 1);
    let version = config_version(&mut c);
    add_camera(&mut c, "Yard");
    let now = config_version(&mut c);
    assert!(matches!(
        preview_as(&mut c, Credential::Owner, &id().unwrap(), version, &file),
        Err(Error::Stale(Some(v))) if v == now
    ));
    // A weak precondition never matches either.
    assert!(matches!(
        preview_with(
            &mut c,
            Credential::Owner,
            &id().unwrap(),
            Condition::Weak,
            &file,
            |_| Ok(Dropping::Free)
        ),
        Err(Error::Stale(Some(_)))
    ));
}

#[test]
fn a_preview_writes_nothing_and_opens_no_drive() {
    let (_dir, mut c) = open();
    let drives = tempfile::tempdir().unwrap();
    let root = drives.path().canonicalize().unwrap();
    let (kept, fresh) = (root.join("kept"), root.join("fresh"));
    std::fs::create_dir(&kept).unwrap();
    std::fs::create_dir(&fresh).unwrap();
    let location = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            json!({"name":"Kept","directory":kept.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
        )
    })
    .unwrap();
    let camera = add_camera(&mut c, "Yard");
    let listing = |dir: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let kept_files = listing(&kept);
    // The file moves the location to a fresh directory, adds another one there, and changes the camera.
    let mut doc = table(&export(&mut c, 2));
    insert(
        &mut doc,
        &["storage", location.as_str(), "directory"],
        json!(fresh.join("moved").to_str().unwrap()),
    );
    insert(
        &mut doc,
        &["storage", id().unwrap().as_str()],
        json!({"name":"Fresh","directory":fresh.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
    );
    insert(
        &mut doc,
        &["cameras", camera.as_str(), "name"],
        json!("Front yard"),
    );
    let (version, rows, journal) = (config_version(&mut c), items(&mut c), journal_head(&mut c));
    let answer = preview(&mut c, &text(&doc)).unwrap();
    assert_eq!(answer.changes.locations.len(), 2);
    assert_eq!(
        answer
            .warnings
            .iter()
            .filter(|w| w.code == ImportWarningCode::CheckedWhenImported)
            .count(),
        2
    );
    assert_eq!(config_version(&mut c), version, "the ETag moved");
    assert_eq!(items(&mut c), rows, "a configuration row changed");
    assert_eq!(journal_head(&mut c), journal, "a change was journalled");
    assert_eq!(listing(&fresh), Vec::<std::ffi::OsString>::new());
    assert_eq!(listing(&kept), kept_files);
    // A preview of a file the import would refuse outright answers the import's error, also writing nothing.
    insert(
        &mut doc,
        &["cameras", camera.as_str(), "endpoints", "main"],
        json!("ftp://nowhere"),
    );
    // The camera's check says which.
    assert!(matches!(
        preview(&mut c, &text(&doc)),
        Err(Error::Invalid { reason: "stream_address", ref field, .. }) if field.as_deref() == Some("endpoints.main")
    ));
    assert!(matches!(
        preview(&mut c, "schema_version = "),
        Err(Error::Rule("malformed"))
    ));
    assert_eq!(items(&mut c), rows);
}

#[test]
fn a_viewer_and_a_key_are_refused() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c, "Yard");
    let file = export(&mut c, 1);
    let user = id().unwrap();
    let grants = vec![PutGrant {
        camera_id: camera.clone(),
        live: true,
        playback: true,
        sound: false,
        talk: false,
    }];
    let (code, _) = owner(&mut c, |a| {
        a.put_user(
            &user,
            Condition::Create,
            PutUser {
                email: None,
                name: "Viewer".into(),
                role: Role::Viewer,
                grants: grants.clone(),
                can_switch_mode: None,
                may_send_links: None,
            },
        )?;
        a.pair(&user, receipt(&id()?))
    })
    .unwrap();
    let device = c
        .redeem(
            Redeem {
                code,
                name: "Phone".into(),
                delivery: Delivery::Bearer,
            },
            receipt(&id().unwrap()),
            "local",
        )
        .unwrap()
        .response;
    let key = owner(&mut c, |a| {
        a.key(
            IssueKey {
                user_id: user.clone(),
                name: "Integration".into(),
                expires_us: None,
                grants,
            },
            receipt(&id()?),
        )
    })
    .unwrap();
    let version = config_version(&mut c);
    for who in [bearer(&device), bearer(&key)] {
        assert!(matches!(
            preview_as(&mut c, who, &id().unwrap(), version, &file),
            Err(Error::Rule("forbidden"))
        ));
    }
}

#[test]
fn the_same_key_replays_the_first_answer() {
    let (_dir, mut c) = open();
    add_camera(&mut c, "Yard");
    let mut doc = table(&export(&mut c, 1));
    let preset = id().unwrap();
    insert(
        &mut doc,
        &["templates", preset.as_str()],
        json!({"name":"Night","settings":{"main":[],"sub":[]}}),
    );
    let file = text(&doc);
    let key = id().unwrap();
    let version = config_version(&mut c);
    let first = preview_as(&mut c, Credential::Owner, &key, version, &file).unwrap();
    // The configuration moves on; the same request with the same key still answers what it answered.
    add_camera(&mut c, "Porch");
    let again = preview_as(&mut c, Credential::Owner, &key, version, &file).unwrap();
    assert_eq!(again, first);
    // The same key with another file is refused.
    let other = export(&mut c, 0);
    assert!(matches!(
        preview_as(&mut c, Credential::Owner, &key, version, &other),
        Err(Error::Rule("idempotency_mismatch"))
    ));
    // A refused preview keeps nothing, so its key can be used again.
    let refused = id().unwrap();
    assert!(matches!(
        preview_as(&mut c, Credential::Owner, &refused, version, &file),
        Err(Error::Stale(_))
    ));
    let now = config_version(&mut c);
    let fresh = preview_as(&mut c, Credential::Owner, &refused, now, &file).unwrap();
    assert_eq!(fresh.blockers.len(), 1, "the file now leaves out Porch");
}

#[test]
fn a_zone_the_file_gives_without_classes_keeps_the_servers() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c, "Yard");
    let zone = add_zone(&mut c, &camera, json!([1, 2]));
    let mut doc = table(&export(&mut c, 1));
    doc["zones"][zone.as_str()]
        .as_table_mut()
        .unwrap()
        .remove("classes");
    // A new zone without classes takes the default, every class.
    let new_zone = id().unwrap();
    insert(
        &mut doc,
        &["zones", new_zone.as_str()],
        json!({"camera_id":camera,"name":"Gate","polygon":[{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}]}),
    );
    let file = text(&doc);
    let answer = preview(&mut c, &file).unwrap();
    assert_eq!(
        answer
            .changes
            .zones
            .iter()
            .map(|z| (z.id.clone(), z.change))
            .collect::<Vec<_>>(),
        vec![(new_zone.clone(), ImportChangeKind::Added)]
    );
    import(&mut c, &file).unwrap();
    let classes = |c: &mut Control, zone: &Id| {
        owner(c, |a| a.resource(ResourceKind::Zone, zone))
            .unwrap()
            .value["classes"]
            .clone()
    };
    assert_eq!(classes(&mut c, &zone), json!([1, 2]));
    assert_eq!(classes(&mut c, &new_zone), json!([]));
}

/// A camera entry as a file has it: TOML has no null, so the missing sub-stream is left out.
fn file_camera(name: &str) -> Value {
    let mut body = camera_body(name);
    body["endpoints"].as_object_mut().unwrap().remove("sub");
    body
}

/// A camera with a preset, a login, a management address, a sub-stream and its own detection override.
fn full_camera(c: &mut Control) -> (Id, Id, Id) {
    let login = id().unwrap();
    owner(c, |a| {
        a.put_credential(
            &login,
            Condition::Create,
            "Porch login",
            "admin",
            Some("porch-ref"),
            None,
        )
    })
    .unwrap();
    let preset = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Template,
            &preset,
            Condition::Create,
            json!({"name":"Night","settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({"name":"Porch","enabled":true,"template_id":preset,"credential_id":login,
                "management":{"url":"http://127.0.0.1/onvif/device_service","driver":"onvif"},
                "endpoints":{"main":"rtsp://127.0.0.1/main","sub":"rtsp://127.0.0.1/sub"},
                "settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    let mut doc = table(&export(c, 2));
    insert(
        &mut doc,
        &["camera_analysis", camera.as_str()],
        json!({"enabled": false}),
    );
    import(c, &text(&doc)).unwrap();
    (camera, login, preset)
}

/// In schemas 0, 1 and 2, every optional member a camera entry leaves out keeps the server's value, as
/// does its detection override entry; an explicit value in the file wins. (Since the stills settings, a schema 2 entry
/// holding only `preview_every_us` is no longer left out but the camera's override set: see `stills_tests`.)
#[test]
fn an_omitted_optional_member_keeps_the_servers_value_in_every_schema() {
    let (_dir, mut c) = open();
    let (camera, login, preset) = full_camera(&mut c);
    let stored = |c: &mut Control| {
        let item = owner(c, |a| a.resource(ResourceKind::Camera, &camera)).unwrap();
        let overrides = owner(c, |a| a.backup())
            .unwrap()
            .camera_analysis
            .get(&camera)
            .map(|o| o.0.clone());
        (item.value, overrides)
    };
    let before = stored(&mut c);
    assert_eq!(before.0["credential_id"], json!(login));
    for schema in [0, 1, 2] {
        let mut doc = table(&export(&mut c, schema));
        let entry = doc["cameras"][camera.as_str()].as_table_mut().unwrap();
        for member in ["template_id", "credential_id", "management"] {
            assert!(entry.remove(member).is_some(), "schema {schema}: {member}");
        }
        entry["endpoints"]
            .as_table_mut()
            .unwrap()
            .remove("sub")
            .unwrap();
        let overrides = doc["camera_analysis"].as_table_mut().unwrap();
        overrides.remove(camera.as_str()).unwrap();
        let file = text(&doc);
        let answer = preview(&mut c, &file).unwrap();
        assert!(
            answer.blockers.is_empty(),
            "schema {schema}: {:?}",
            answer.blockers
        );
        assert!(
            answer.changes.cameras.is_empty(),
            "schema {schema}: {:?}",
            answer.changes.cameras
        );
        import(&mut c, &file).unwrap();
        assert_eq!(stored(&mut c), before, "schema {schema}");
    }
    // Explicit values are applied: another login and sub-stream, and an empty override clears the camera's.
    let other = id().unwrap();
    let mut doc = table(&export(&mut c, 1));
    insert(
        &mut doc,
        &["credentials", other.as_str()],
        json!({"name":"Other","username":"viewer"}),
    );
    insert(
        &mut doc,
        &["cameras", camera.as_str(), "credential_id"],
        json!(other),
    );
    insert(
        &mut doc,
        &["cameras", camera.as_str(), "endpoints", "sub"],
        json!("rtsp://127.0.0.1/other"),
    );
    insert(&mut doc, &["camera_analysis", camera.as_str()], json!({}));
    let file = text(&doc);
    let answer = preview(&mut c, &file).unwrap();
    assert_eq!(
        answer.changes.cameras[0].parts,
        vec![
            ImportPart::Connection,
            ImportPart::Login,
            ImportPart::Detection
        ]
    );
    import(&mut c, &file).unwrap();
    let (value, overrides) = stored(&mut c);
    assert_eq!(value["credential_id"], json!(other));
    assert_eq!(value["endpoints"]["sub"], json!("rtsp://127.0.0.1/other"));
    assert_eq!(value["template_id"], json!(preset));
    assert_eq!(overrides, None);
    // A file that drops a login leaves its cameras without one: a kept reference never points at nothing.
    let mut doc = table(&export(&mut c, 1));
    doc["cameras"][camera.as_str()]
        .as_table_mut()
        .unwrap()
        .remove("credential_id");
    doc["credentials"]
        .as_table_mut()
        .unwrap()
        .remove(other.as_str());
    import(&mut c, &text(&doc)).unwrap();
    assert_eq!(stored(&mut c).0["credential_id"], Value::Null);
}

/// A table of items the file leaves out keeps the server's items; an empty one removes them all, and
/// the preview lists each removal. A schema 2 export always has every table.
#[test]
fn a_file_without_zone_or_mask_tables_keeps_both_and_an_empty_table_removes_them() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c, "Yard");
    let zone = add_zone(&mut c, &camera, json!([]));
    let mask = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Mask,
            &mask,
            Condition::Create,
            json!({"camera_id":camera,"name":"Tree","polygon":[{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}],"applies_to":"motion"}),
        )
    })
    .unwrap();
    let mut doc = table(&export(&mut c, 0));
    doc.remove("zones").unwrap();
    doc.remove("masks").unwrap();
    let old = text(&doc);
    let answer = preview(&mut c, &old).unwrap();
    assert!(
        answer.changes.zones.is_empty() && answer.changes.masks.is_empty(),
        "{:?}",
        answer.changes
    );
    import(&mut c, &old).unwrap();
    let backup = owner(&mut c, |a| a.backup()).unwrap();
    assert!(backup.zones.contains_key(&zone) && backup.masks.contains_key(&mask));
    // Present and empty, they are the whole list: every item goes.
    doc.insert("zones".into(), toml::Value::Table(Default::default()));
    doc.insert("masks".into(), toml::Value::Table(Default::default()));
    let emptied = text(&doc);
    let answer = preview(&mut c, &emptied).unwrap();
    let removed = |list: &[sw_api::ImportItemChange]| {
        list.iter()
            .map(|z| (z.id.clone(), z.change))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        removed(&answer.changes.zones),
        vec![(zone.clone(), ImportChangeKind::Removed)]
    );
    assert_eq!(
        removed(&answer.changes.masks),
        vec![(mask.clone(), ImportChangeKind::Removed)]
    );
    import(&mut c, &emptied).unwrap();
    let backup = owner(&mut c, |a| a.backup()).unwrap();
    assert!(backup.zones.is_empty() && backup.masks.is_empty());
    let exported = table(&export(&mut c, 2));
    for name in [
        "cameras",
        "templates",
        "storage",
        "credentials",
        "zones",
        "masks",
    ] {
        assert!(
            exported.get(name).is_some_and(toml::Value::is_table),
            "{name}"
        );
    }
}

/// A new camera whose ID equals, letter case aside, another camera's footage folder is a `conflict`
/// blocker naming it, and the import's 409; a camera with no archive mapping is `archive_unmapped` in both, where the
/// import's retention update used to answer 404.
#[test]
fn archive_claims_are_checked_by_the_preview_as_the_import_makes_them() {
    let (_dir, mut c) = open();
    let cli = add_camera(&mut c, "Added on the command line");
    // A camera added through the CLI keeps its footage folder under an uppercase UUID of its own.
    let folder = id().unwrap();
    c.db.execute(
        "UPDATE control_archives SET stream_name=? WHERE camera=?",
        [folder.as_str().to_uppercase(), cli.as_str().to_owned()],
    )
    .unwrap();
    let mut doc = table(&export(&mut c, 1));
    insert(&mut doc, &["cameras", folder.as_str()], file_camera("Gate"));
    let file = text(&doc);
    let answer = preview(&mut c, &file).unwrap();
    let found: Vec<_> = answer
        .blockers
        .iter()
        .map(|b| (b.code, b.kind, b.id.clone(), b.name.as_str()))
        .collect();
    assert_eq!(
        found,
        vec![(
            ImportBlockerCode::Conflict,
            ImportItemKind::Camera,
            folder.clone(),
            "Gate"
        )]
    );
    assert!(answer.changes.cameras.is_empty());
    assert!(matches!(
        import(&mut c, &file),
        Err(Error::Detail {
            code: "conflict",
            ..
        })
    ));
    // A camera from before archive names, changed or not.
    let old = add_camera(&mut c, "Old");
    c.db.execute(
        "DELETE FROM control_archives WHERE camera=?",
        [old.as_str()],
    )
    .unwrap();
    let mut doc = table(&export(&mut c, 1));
    for file in [text(&doc), {
        insert(&mut doc, &["cameras", old.as_str(), "name"], json!("Older"));
        text(&doc)
    }] {
        let answer = preview(&mut c, &file).unwrap();
        let found: Vec<_> = answer
            .blockers
            .iter()
            .map(|b| (b.code, b.id.clone()))
            .collect();
        assert_eq!(
            found,
            vec![(ImportBlockerCode::ArchiveUnmapped, old.clone())]
        );
        let refused = import(&mut c, &file);
        assert!(
            matches!(
                &refused,
                Err(Error::Detail {
                    code: "archive_unmapped",
                    ..
                })
            ),
            "{refused:?}"
        );
    }
}

/// A file that moves the images location and a zone to another camera. The import answers 409
/// `images_offline`; the preview answers 200 with that blocker first and the zone's `invalid_value` after it. Alone,
/// the zone's move is the 422 in both.
#[test]
fn a_422_met_after_a_409_is_listed_after_it_and_answered_alone() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let zone = add_zone(&mut c, &a, json!([]));
    let mut doc = table(&export(&mut c, 1));
    insert(&mut doc, &["zones", zone.as_str(), "camera_id"], json!(b));
    let moved_zone = text(&doc);
    // The same reason and field as a direct write that moves it.
    for refused in [
        preview(&mut c, &moved_zone).map(|_| ()),
        import(&mut c, &moved_zone).map(|_| ()),
    ] {
        assert!(
            matches!(
                &refused,
                Err(Error::Invalid { reason: "camera_changed", field: Some(field), .. }) if field == "camera_id"
            ),
            "{refused:?}"
        );
    }
    let images = id().unwrap();
    insert(
        &mut doc,
        &["storage", images.as_str()],
        json!({"name":"Stills","directory":"/Volumes/Nowhere/stills","purpose":"images","reserve_bytes":0}),
    );
    let file = text(&doc);
    assert!(matches!(
        import(&mut c, &file),
        Err(Error::Rule("images_offline"))
    ));
    let answer = preview(&mut c, &file).unwrap();
    let found: Vec<_> = answer
        .blockers
        .iter()
        .map(|b| (b.code, b.kind, b.id.clone()))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                ImportBlockerCode::ImagesOffline,
                ImportItemKind::Location,
                images
            ),
            (ImportBlockerCode::InvalidValue, ImportItemKind::Zone, zone),
        ]
    );
    assert!(answer.changes.zones.is_empty());
}

/// A mask moved to another camera in a file is refused as a direct write moving it is, in the
/// import and its preview.
#[test]
fn a_mask_moved_in_a_file_is_refused_as_camera_changed() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let mask = id().unwrap();
    let body = json!({"camera_id":a,"name":"Tree","applies_to":"motion","polygon":[{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}]});
    owner(&mut c, |x| {
        x.put_resource(ResourceKind::Mask, &mask, Condition::Create, body)
    })
    .unwrap();
    let mut doc = table(&export(&mut c, 1));
    insert(&mut doc, &["masks", mask.as_str(), "camera_id"], json!(b));
    let moved = text(&doc);
    for refused in [
        preview(&mut c, &moved).map(|_| ()),
        import(&mut c, &moved).map(|_| ()),
    ] {
        assert!(
            matches!(
                &refused,
                Err(Error::Invalid { reason: "camera_changed", field: Some(field), .. }) if field == "camera_id"
            ),
            "{refused:?}"
        );
    }
}

/// The directory checks that need no drive are the same 422 in both, met in the import's order (before a
/// retired camera's 409, as before there was a preview); and every registration the import attempts warns, including a
/// rename or a reserve change on the same path.
#[test]
fn a_location_is_checked_without_its_drive_in_the_imports_order() {
    let (_dir, mut c) = open();
    let gone = add_camera(&mut c, "Gone");
    owner(&mut c, |a| {
        crate::removal_tests::removed(a, &gone, Condition::Match(1))
    })
    .unwrap();
    let drives = tempfile::tempdir().unwrap();
    let kept = drives.path().canonicalize().unwrap().join("kept");
    std::fs::create_dir(&kept).unwrap();
    let location = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            json!({"name":"Kept","directory":kept.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
        )
    })
    .unwrap();
    let base = table(&export(&mut c, 1));
    let mut doc = base.clone();
    let relative = id().unwrap();
    insert(
        &mut doc,
        &["storage", relative.as_str()],
        json!({"name":"Here","directory":"footage/here","purpose":"footage","reserve_bytes":0}),
    );
    let file = text(&doc);
    assert!(matches!(
        preview(&mut c, &file),
        Err(Error::Invalid {
            reason: "not_absolute",
            ..
        })
    ));
    assert!(matches!(
        import(&mut c, &file),
        Err(Error::Invalid {
            reason: "not_absolute",
            ..
        })
    ));
    insert(
        &mut doc,
        &["cameras", gone.as_str()],
        file_camera("Gone again"),
    );
    let file = text(&doc);
    assert!(matches!(
        preview(&mut c, &file),
        Err(Error::Invalid {
            reason: "not_absolute",
            ..
        })
    ));
    assert!(matches!(
        import(&mut c, &file),
        Err(Error::Invalid {
            reason: "not_absolute",
            ..
        })
    ));
    for (member, value) in [
        ("name", json!("Renamed")),
        ("reserve_bytes", json!(1_000_000)),
    ] {
        let mut doc = base.clone();
        insert(&mut doc, &["storage", location.as_str(), member], value);
        let answer = preview(&mut c, &text(&doc)).unwrap();
        let warned: Vec<_> = answer
            .warnings
            .iter()
            .map(|w| (w.code, w.field.clone()))
            .collect();
        assert_eq!(
            warned,
            vec![(
                ImportWarningCode::CheckedWhenImported,
                format!("storage.{}.directory", location.as_str())
            )],
            "{member}"
        );
        assert!(!answer.warnings[0].message.contains(kept.to_str().unwrap()));
    }
}

/// A preview needs If-Match, and its receipt is bound to it: the same key and file against another
/// version is `idempotency_mismatch`, and an identical retry replays.
#[test]
fn a_previews_receipt_is_bound_to_its_if_match() {
    let (_dir, mut c) = open();
    add_camera(&mut c, "Yard");
    let file = export(&mut c, 1);
    let key = id().unwrap();
    let free = |_: &Id| Ok(Dropping::Free);
    assert!(matches!(
        preview_with(
            &mut c,
            Credential::Owner,
            &key,
            Condition::Create,
            &file,
            free
        ),
        Err(Error::Rule("precondition_required"))
    ));
    let a = config_version(&mut c);
    let first = preview_as(&mut c, Credential::Owner, &key, a, &file).unwrap();
    add_camera(&mut c, "Porch");
    let b = config_version(&mut c);
    assert!(matches!(
        preview_as(&mut c, Credential::Owner, &key, b, &file),
        Err(Error::Rule("idempotency_mismatch"))
    ));
    assert_eq!(
        preview_as(&mut c, Credential::Owner, &key, a, &file).unwrap(),
        first
    );
}

/// A malformed camera key is never echoed: not in a state's error, nor in an ignored field's path.
#[test]
fn text_from_the_file_is_never_echoed_in_prose() {
    let (_dir, mut c) = open();
    let camera = add_camera(&mut c, "Yard");
    let mut doc = table(&export(&mut c, 2));
    let entry = doc["cameras"][camera.as_str()].clone();
    doc["cameras"]
        .as_table_mut()
        .unwrap()
        .insert("<b>not-an-id</b>".into(), entry);
    insert(
        &mut doc,
        &["cameras", "<b>not-an-id</b>", "state"],
        json!("sleeping"),
    );
    match preview(&mut c, &text(&doc)) {
        Err(Error::Detail {
            code: "malformed",
            message,
            field,
        }) => {
            assert!(!message.contains("not-an-id"), "{message}");
            assert_eq!(field.as_deref(), Some("cameras.<invalid>.state"));
        }
        other => panic!("{other:?}"),
    }
    // A stills settings field in a schema 0 or 1 file is refused, naming its path without the key as written.
    let mut doc = table(&export(&mut c, 1));
    insert(
        &mut doc,
        &["camera_analysis", "<b>not-an-id</b>", "preview_every_us"],
        json!(1_000_000),
    );
    match preview(&mut c, &text(&doc)) {
        Err(Error::Detail {
            code: "malformed",
            message,
            field,
        }) => {
            assert!(!message.contains("not-an-id"), "{message}");
            assert_eq!(
                field.as_deref(),
                Some("camera_analysis.<invalid>.preview_every_us")
            );
        }
        other => panic!("{other:?}"),
    }
}

/// Blockers are kept apart by kind and ID. A login sharing a camera's ID is still listed when the camera
/// is a blocker, and a retired zone and a retired mask with one ID are two blockers.
#[test]
fn blockers_are_told_apart_by_kind_and_id() {
    let (_dir, mut c) = open();
    let shared = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &shared,
            Condition::Create,
            camera_body("Porch"),
        )
    })
    .unwrap();
    let yard = add_camera(&mut c, "Yard");
    let mut doc = table(&export(&mut c, 1));
    doc["cameras"]
        .as_table_mut()
        .unwrap()
        .remove(shared.as_str());
    insert(
        &mut doc,
        &["credentials", shared.as_str()],
        json!({"name":"Porch login","username":"admin"}),
    );
    let answer = preview(&mut c, &text(&doc)).unwrap();
    assert_eq!(answer.blockers.len(), 1);
    assert_eq!(
        (answer.blockers[0].code, answer.blockers[0].kind),
        (ImportBlockerCode::UseRemoveAction, ImportItemKind::Camera)
    );
    assert_eq!(
        answer
            .changes
            .logins
            .iter()
            .map(|l| l.id.clone())
            .collect::<Vec<_>>(),
        vec![shared.clone()]
    );
    assert_eq!(
        answer
            .passwords
            .iter()
            .map(|p| p.credential_id.clone())
            .collect::<Vec<_>>(),
        vec![shared.clone()]
    );
    // A zone and a mask with one ID, both removed.
    let both = id().unwrap();
    let polygon = json!([{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}]);
    let zone = json!({"camera_id":yard,"name":"Drive","polygon":polygon});
    let mask = json!({"camera_id":yard,"name":"Tree","polygon":polygon,"applies_to":"motion"});
    for (kind, body) in [(ResourceKind::Zone, &zone), (ResourceKind::Mask, &mask)] {
        owner(&mut c, |a| {
            a.put_resource(kind, &both, Condition::Create, body.clone())?;
            a.delete_resource(kind, &both, Condition::Match(1))
        })
        .unwrap();
    }
    let mut doc = table(&export(&mut c, 1));
    insert(&mut doc, &["zones", both.as_str()], zone);
    insert(&mut doc, &["masks", both.as_str()], mask);
    let answer = preview(&mut c, &text(&doc)).unwrap();
    let found: Vec<_> = answer
        .blockers
        .iter()
        .map(|b| (b.code, b.kind, b.id.clone()))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                ImportBlockerCode::RetiredId,
                ImportItemKind::Zone,
                both.clone()
            ),
            (
                ImportBlockerCode::RetiredId,
                ImportItemKind::Mask,
                both.clone()
            ),
        ]
    );
}

/// A footage location the file drops that the storage-removal guard would refuse is a `removal_in_progress` blocker,
/// after the import's other 409s; one the guard's look can't settle is a warning instead.
#[test]
fn a_dropped_footage_location_still_holding_a_removal_is_a_blocker_or_a_warning() {
    let (_dir, mut c) = open();
    let drives = tempfile::tempdir().unwrap();
    let root = drives.path().canonicalize().unwrap();
    let mut locations = vec![];
    for name in ["one", "two"] {
        let dir = root.join(name);
        std::fs::create_dir(&dir).unwrap();
        let location = id().unwrap();
        owner(&mut c, |a| {
            a.put_resource(
                ResourceKind::Storage,
                &location,
                Condition::Create,
                json!({"name":name,"directory":dir.to_str().unwrap(),"purpose":"footage","reserve_bytes":0}),
            )
        })
        .unwrap();
        locations.push(location);
    }
    let porch = add_camera(&mut c, "Porch");
    let mut doc = table(&export(&mut c, 1));
    for location in &locations {
        doc["storage"]
            .as_table_mut()
            .unwrap()
            .remove(location.as_str());
    }
    doc["cameras"]
        .as_table_mut()
        .unwrap()
        .remove(porch.as_str());
    let (holds, unsettled) = (locations[0].clone(), locations[1].clone());
    let look = |id: &Id| {
        Ok(if *id == holds {
            Dropping::Holds(Error::Detail {
                code: "removal_in_progress",
                message: "This location still holds footage of Gate, which is being removed."
                    .into(),
                field: None,
            })
        } else {
            Dropping::Unsettled
        })
    };
    let version = config_version(&mut c);
    let answer = preview_with(
        &mut c,
        Credential::Owner,
        &id().unwrap(),
        Condition::Match(version),
        &text(&doc),
        look,
    )
    .unwrap();
    let found: Vec<_> = answer
        .blockers
        .iter()
        .map(|b| (b.code, b.kind, b.id.clone()))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                ImportBlockerCode::UseRemoveAction,
                ImportItemKind::Camera,
                porch
            ),
            (
                ImportBlockerCode::RemovalInProgress,
                ImportItemKind::Location,
                holds.clone()
            ),
        ]
    );
    assert!(answer.blockers[1].message.contains("Gate"));
    let warned: Vec<_> = answer
        .warnings
        .iter()
        .map(|w| (w.code, w.field.clone()))
        .collect();
    assert_eq!(
        warned,
        vec![(
            ImportWarningCode::CheckedWhenImported,
            format!("storage.{}", unsettled.as_str())
        )]
    );
}
