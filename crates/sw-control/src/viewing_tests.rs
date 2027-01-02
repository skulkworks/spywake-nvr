//! Viewing and the camera order in the control database: the Viewing item, the stored order
//! and each principal's projection of it in GET, the snapshot and the event stream, the order through camera
//! creation and removal, the first order on upgrade, and backup schema 2.
use super::*;
use serde_json::{Value, json};
use sw_api::{
    BoxLabels, CameraOrder, Change, Delivery, Event, IssueKey, IssuedToken, NotMoving,
    NotMovingLabels, PlainMotion, PlainMotionTiles, PutCameraOrder, PutGrant, PutUser, PutViewing,
    Redeem, Resource, Role, TileBoxes, TimeFormat, Viewing,
};

/// A new installation with its first admin, as setup leaves it.
fn open() -> (tempfile::TempDir, Control) {
    let (dir, c, _) = open_with_admin();
    (dir, c)
}

/// [`open`], with the first admin's device.
fn open_with_admin() -> (tempfile::TempDir, Control, IssuedToken) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (code, _) = owner(&mut c, |a| a.bootstrap()).unwrap();
    let admin = c
        .redeem(
            Redeem {
                code,
                name: "Admin".into(),
                delivery: Delivery::Bearer,
            },
            receipt(&id().unwrap()),
            "local",
        )
        .unwrap()
        .response;
    (dir, c, admin)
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

/// Remove a camera by its own action, with no footage to count.
fn remove(c: &mut Control, camera: &Id) {
    let version = owner(c, |x| x.resource(ResourceKind::Camera, camera))
        .unwrap()
        .version;
    owner(c, |x| {
        x.remove_camera(
            camera,
            Condition::Match(version.into()),
            None,
            sw_api::RemovalFootage {
                segments_left: 0u64.try_into()?,
                bytes_left: 0u64.try_into()?,
                at_least: false,
                quarantined: 0u64.try_into()?,
                locations: vec![],
            },
        )
    })
    .unwrap();
}

/// An order item as comparable values.
fn plain(item: &sw_api::Item<CameraOrder>) -> (u64, Vec<Id>) {
    (u64::from(item.version), item.value.camera_ids.clone())
}

fn grant(camera: &Id, live: bool, playback: bool) -> PutGrant {
    PutGrant {
        camera_id: camera.clone(),
        live,
        playback,
        sound: false,
        talk: false,
    }
}

/// A viewer person with these grants, and a device signed in for them.
fn viewer(c: &mut Control, grants: Vec<PutGrant>) -> (Id, IssuedToken) {
    let user = id().unwrap();
    let (code, _) = owner(c, |a| {
        a.put_user(
            &user,
            Condition::Create,
            PutUser {
                email: None,
                name: "Viewer".into(),
                role: Role::Viewer,
                grants,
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
                name: "Viewer's phone".into(),
                delivery: Delivery::Bearer,
            },
            receipt(&id().unwrap()),
            "local",
        )
        .unwrap()
        .response;
    (user, device)
}

fn key(c: &mut Control, user: &Id, grants: Vec<PutGrant>) -> IssuedToken {
    owner(c, |a| {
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
    .unwrap()
}

fn order_of(c: &mut Control, who: Credential<'_>) -> sw_api::Item<CameraOrder> {
    c.read(who, "local", |a| a.camera_order()).unwrap()
}

fn full(c: &mut Control) -> sw_api::Item<CameraOrder> {
    owner(c, |a| a.camera_order()).unwrap()
}

fn put_order(c: &mut Control, ids: &[&Id]) -> sw_api::Item<CameraOrder> {
    let version = u64::from(full(c).version);
    owner(c, |a| {
        a.put_camera_order(
            Condition::Match(version),
            PutCameraOrder {
                camera_ids: ids.iter().map(|id| (*id).clone()).collect(),
            },
        )
    })
    .unwrap()
}

fn config_version(c: &mut Control) -> u64 {
    owner(c, |a| a.config_version()).unwrap()
}

/// The `camera_order` entry of a principal's snapshot.
fn snapshot_order(c: &mut Control, who: Credential<'_>) -> (u64, Vec<Id>) {
    let snapshot = c.read(who, "local", |a| a.snapshot(200, None)).unwrap();
    let orders: Vec<_> = snapshot
        .items
        .into_iter()
        .filter_map(|e| match e.resource {
            Resource::CameraOrder { data } => Some((u64::from(e.version), data.camera_ids)),
            _ => None,
        })
        .collect();
    assert_eq!(orders.len(), 1, "one camera_order item in the snapshot");
    orders.into_iter().next().unwrap()
}

/// The principal's generation and current revision, as a socket starts.
fn start(c: &mut Control, who: Credential<'_>) -> (Id, u64) {
    c.read(who, "local", |a| Ok((a.generation()?, a.revision()?)))
        .unwrap()
}

/// Every event the principal's socket sends after `sent`, as `next_event` is driven by the socket.
fn events(c: &mut Control, who: &IssuedToken, generation: &Id, mut sent: u64) -> Vec<Event> {
    let mut scanned = sent;
    let mut out = vec![];
    loop {
        let (event, position) = c
            .recheck(bearer(who), "local", |a| {
                a.next_event(generation, sent, scanned)
            })
            .unwrap();
        match event {
            Some(Event::Transaction { revision, .. }) => {
                sent = u64::from(revision);
                scanned = position;
                out.push(event.unwrap());
            }
            Some(other) => {
                out.push(other);
                break;
            }
            None if position > scanned => scanned = position,
            None => break,
        }
    }
    out
}

/// The `camera_order` upserts among events.
fn order_changes(events: &[Event]) -> Vec<(u64, Vec<Id>)> {
    events
        .iter()
        .flat_map(|e| match e {
            Event::Transaction { changes, .. } => changes.clone(),
            Event::Reset { .. } => vec![],
        })
        .filter_map(|c| match c {
            Change::Upsert { entry } => match entry.resource {
                Resource::CameraOrder { data } => Some((u64::from(entry.version), data.camera_ids)),
                _ => None,
            },
            Change::Remove { .. } => None,
        })
        .collect()
}

#[test]
fn viewing_is_seeded_and_round_trips_and_moves_the_configuration_etag() {
    let (dir, mut c) = open();
    let seeded = owner(&mut c, |a| a.viewing()).unwrap();
    assert_eq!(u64::from(seeded.version), 1);
    assert_eq!(
        serde_json::to_value(seeded.value).unwrap(),
        json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","plain_motion_tiles":"off","not_moving_labels":"off","time_format":"24h","text_overlay_style":{"font":"system","weight":"regular","size_pct":3,"color":"#FFFFFF","opacity_pct":100,"edge":"shadow","background":"none"},"date_pattern":"yyyy-MM-dd","time_pattern":"HH:mm:ss","default_text_overlays":sw_api::default_text_overlays()})
    );
    let before = config_version(&mut c);
    let changed = Viewing {
        not_moving: NotMoving::Hidden,
        labels: BoxLabels::ClassConfidence,
        tile_boxes: TileBoxes::Never,
        plain_motion: PlainMotion::Listed,
        plain_motion_tiles: PlainMotionTiles::On,
        not_moving_labels: NotMovingLabels::On,
        ..Viewing::default()
    };
    let item = owner(&mut c, |a| {
        a.put_viewing(Condition::Match(1), changed.clone().into())
    })
    .unwrap();
    assert_eq!((u64::from(item.version), item.value), (2, changed.clone()));
    assert_eq!(owner(&mut c, |a| a.viewing()).unwrap().value, changed);
    assert_eq!(config_version(&mut c), before + 1);
    // Reopening keeps it: the seed fills only a missing item.
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert_eq!(owner(&mut c, |a| a.viewing()).unwrap().value, changed);
}

#[test]
fn optional_viewing_fields_round_trip_and_a_put_without_them_keeps_them() {
    let (_dir, mut c) = open();
    assert_eq!(
        owner(&mut c, |a| a.viewing())
            .unwrap()
            .value
            .plain_motion_tiles,
        PlainMotionTiles::Off
    );
    let on = PutViewing {
        not_moving_labels: Some(NotMovingLabels::On),
        plain_motion_tiles: Some(PlainMotionTiles::On),
        ..PutViewing::default()
    };
    let item = owner(&mut c, |a| a.put_viewing(Condition::Match(1), on)).unwrap();
    assert_eq!(item.value.plain_motion_tiles, PlainMotionTiles::On);
    assert_eq!(item.value.not_moving_labels, NotMovingLabels::On);
    // An older client changes the fields it knows and keeps the others.
    let older: PutViewing = serde_json::from_value(
        json!({"not_moving":"hidden","labels":"class","tile_boxes":"from_320","plain_motion":"listed"}),
    )
    .unwrap();
    let item = owner(&mut c, |a| a.put_viewing(Condition::Match(2), older)).unwrap();
    assert_eq!(
        (item.value.plain_motion, item.value.plain_motion_tiles),
        (PlainMotion::Listed, PlainMotionTiles::On)
    );
    assert_eq!(item.value.not_moving_labels, NotMovingLabels::On);
    let off = PutViewing {
        not_moving_labels: Some(NotMovingLabels::Off),
        plain_motion_tiles: Some(PlainMotionTiles::Off),
        ..PutViewing::default()
    };
    let item = owner(&mut c, |a| a.put_viewing(Condition::Match(3), off)).unwrap();
    assert_eq!(item.value.plain_motion_tiles, PlainMotionTiles::Off);
    assert_eq!(item.value.not_moving_labels, NotMovingLabels::Off);
}

#[test]
fn a_stored_viewing_from_before_optional_fields_reads_them_as_off() {
    let (_dir, mut c) = open();
    c.db
        .execute(
            "UPDATE control_items SET value=? WHERE kind='viewing'",
            [r#"{"not_moving":"shown","labels":"class","tile_boxes":"from_320","plain_motion":"listed"}"#],
        )
        .unwrap();
    let item = owner(&mut c, |a| a.viewing()).unwrap();
    assert_eq!(
        (item.value.not_moving, item.value.plain_motion_tiles),
        (NotMoving::Shown, PlainMotionTiles::Off)
    );
    assert_eq!(item.value.not_moving_labels, NotMovingLabels::Off);
}

#[test]
fn a_schema_2_import_without_plain_motion_tiles_keeps_the_servers() {
    let (_dir, mut c) = open();
    add_camera(&mut c, "A");
    let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    let viewing = table["viewing"].as_table_mut().unwrap();
    assert_eq!(
        viewing
            .remove("plain_motion_tiles")
            .and_then(|v| v.as_str().map(str::to_owned))
            .as_deref(),
        Some("off")
    );
    viewing.insert("plain_motion".into(), toml::Value::String("listed".into()));
    let text = toml::to_string(&table).unwrap();
    owner(&mut c, |x| {
        x.put_viewing(
            Condition::Match(1),
            PutViewing {
                plain_motion_tiles: Some(PlainMotionTiles::On),
                ..PutViewing::default()
            },
        )
    })
    .unwrap();
    import(&mut c, &text).unwrap();
    let after = owner(&mut c, |x| x.viewing()).unwrap().value;
    assert_eq!(
        (after.plain_motion, after.plain_motion_tiles),
        (PlainMotion::Listed, PlainMotionTiles::On)
    );
    // Given, the file's value is taken.
    let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    table["viewing"].as_table_mut().unwrap().insert(
        "plain_motion_tiles".into(),
        toml::Value::String("off".into()),
    );
    import(&mut c, &toml::to_string(&table).unwrap()).unwrap();
    assert_eq!(
        owner(&mut c, |x| x.viewing())
            .unwrap()
            .value
            .plain_motion_tiles,
        PlainMotionTiles::Off
    );
}

#[test]
fn the_time_format_starts_at_24_hours_and_a_write_without_it_keeps_it() {
    let (_dir, mut c) = open();
    assert_eq!(c.time_format().unwrap(), TimeFormat::H24);
    // An item stored before the field existed.
    c.db.execute(
        "UPDATE control_items SET value=json_remove(value,'$.time_format') WHERE kind='viewing'",
        [],
    )
    .unwrap();
    assert_eq!(c.time_format().unwrap(), TimeFormat::H24);
    assert_eq!(
        owner(&mut c, |x| x.viewing()).unwrap().value.time_format,
        TimeFormat::H24
    );
    let put = |c: &mut Control, version, time_format| {
        owner(c, |x| {
            x.put_viewing(
                Condition::Match(version),
                PutViewing {
                    time_format,
                    ..PutViewing::default()
                },
            )
        })
        .unwrap()
    };
    let before = config_version(&mut c);
    let item = put(&mut c, 1, Some(TimeFormat::H12));
    assert_eq!(
        (u64::from(item.version), item.value.time_format),
        (2, TimeFormat::H12)
    );
    assert!(config_version(&mut c) > before);
    assert_eq!(c.time_format().unwrap(), TimeFormat::H12);
    // An older client's write, without the field.
    let item = put(&mut c, 2, None);
    assert_eq!(
        (u64::from(item.version), item.value.time_format),
        (2, TimeFormat::H12)
    );
    put(&mut c, 2, Some(TimeFormat::H24));
    assert_eq!(c.time_format().unwrap(), TimeFormat::H24);
}

#[test]
fn a_backup_from_before_the_time_format_keeps_the_servers() {
    let (_dir, mut c) = open();
    add_camera(&mut c, "A");
    let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    let removed = table["viewing"]
        .as_table_mut()
        .unwrap()
        .remove("time_format");
    assert_eq!(removed.unwrap().as_str(), Some("24h"));
    let older = toml::to_string(&table).unwrap();
    owner(&mut c, |x| {
        x.put_viewing(
            Condition::Match(1),
            PutViewing {
                time_format: Some(TimeFormat::H12),
                ..PutViewing::default()
            },
        )
    })
    .unwrap();
    import(&mut c, &older).unwrap();
    assert_eq!(c.time_format().unwrap(), TimeFormat::H12);
    // Given, the file's value is taken, and one that isn't a format is refused.
    let given = |table: &mut toml::Table, value: &str| {
        table["viewing"]
            .as_table_mut()
            .unwrap()
            .insert("time_format".into(), toml::Value::String(value.into()));
        toml::to_string(table).unwrap()
    };
    let refused = import(&mut c, &given(&mut table, "13h"));
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(c.time_format().unwrap(), TimeFormat::H12);
    import(&mut c, &given(&mut table, "24h")).unwrap();
    assert_eq!(c.time_format().unwrap(), TimeFormat::H24);
}

#[test]
fn a_stale_viewing_put_is_refused_with_the_current_version() {
    let (_dir, mut c) = open();
    owner(&mut c, |a| {
        a.put_viewing(
            Condition::Match(1),
            PutViewing {
                not_moving: NotMoving::Shown,
                ..PutViewing::default()
            },
        )
    })
    .unwrap();
    for condition in [Condition::Match(1), Condition::Create, Condition::Weak] {
        assert!(matches!(
            owner(&mut c, |a| a.put_viewing(condition, PutViewing::default())),
            Err(Error::Stale(Some(2)))
        ));
    }
}

#[test]
fn viewers_and_keys_read_viewing_and_the_order_but_may_not_change_them() {
    let (_dir, mut c) = open();
    let a = add_camera(&mut c, "A");
    let (user, device) = viewer(&mut c, vec![grant(&a, true, true)]);
    let key = key(&mut c, &user, vec![grant(&a, true, false)]);
    for who in [&device, &key] {
        let item = c.read(bearer(who), "local", |x| x.viewing()).unwrap();
        assert_eq!(
            item.value,
            Viewing {
                default_text_overlays: None,
                ..Viewing::default()
            }
        );
        assert_eq!(
            order_of(&mut c, bearer(who)).value.camera_ids,
            vec![a.clone()]
        );
        assert!(matches!(
            c.authorized(bearer(who), "local", |x| x
                .put_viewing(Condition::Match(1), PutViewing::default())),
            Err(Error::Rule("forbidden"))
        ));
        let version = u64::from(order_of(&mut c, bearer(who)).version);
        assert!(matches!(
            c.authorized(bearer(who), "local", |x| x.put_camera_order(
                Condition::Match(version),
                PutCameraOrder {
                    camera_ids: vec![a.clone()]
                }
            )),
            Err(Error::Rule("forbidden"))
        ));
    }
}

#[test]
fn each_principal_with_disjoint_grants_sees_only_its_own_cameras_in_the_one_order() {
    let (_dir, mut c) = open();
    let [a, b, d, e] = ["A", "B", "D", "E"].map(|n| add_camera(&mut c, n));
    let (_, first) = viewer(&mut c, vec![grant(&a, true, false), grant(&d, false, true)]);
    let (_, second) = viewer(&mut c, vec![grant(&b, true, true), grant(&e, true, true)]);
    put_order(&mut c, &[&e, &d, &b, &a]);
    let admin = full(&mut c);
    assert_eq!(
        admin.value.camera_ids,
        vec![e.clone(), d.clone(), b.clone(), a.clone()]
    );
    for (who, expected) in [
        (&first, vec![d.clone(), a.clone()]),
        (&second, vec![e.clone(), b.clone()]),
    ] {
        let item = order_of(&mut c, bearer(who));
        assert_eq!(item.value.camera_ids, expected);
        assert_eq!(u64::from(item.version), viewing::order_version(&expected));
        assert_eq!(item.id, *c.installation());
        assert_eq!(
            snapshot_order(&mut c, bearer(who)),
            (u64::from(item.version), expected)
        );
    }
    // The admin's snapshot has the whole order at the same version as GET.
    let admin_snapshot = c
        .read(Credential::Owner, "unix", |x| x.snapshot(200, None))
        .unwrap();
    let entry = admin_snapshot
        .items
        .iter()
        .find(|e| matches!(e.resource, Resource::CameraOrder { .. }))
        .unwrap();
    assert_eq!(entry.version, admin.version);
}

#[test]
fn a_key_sees_only_the_cameras_its_grants_and_its_persons_have_in_common() {
    let (_dir, mut c) = open();
    let [a, b, d] = ["A", "B", "D"].map(|n| add_camera(&mut c, n));
    let (user, _) = viewer(&mut c, vec![grant(&a, true, true), grant(&b, true, false)]);
    let key = key(
        &mut c,
        &user,
        vec![grant(&b, true, true), grant(&d, true, true)],
    );
    put_order(&mut c, &[&d, &b, &a]);
    assert_eq!(
        order_of(&mut c, bearer(&key)).value.camera_ids,
        vec![b.clone()]
    );
    assert_eq!(snapshot_order(&mut c, bearer(&key)).1, vec![b]);
}

#[test]
fn a_revoked_grant_takes_the_camera_out_of_the_viewers_order_after_a_reset() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let (user, device) = viewer(&mut c, vec![grant(&a, true, true), grant(&b, true, true)]);
    assert_eq!(
        order_of(&mut c, bearer(&device)).value.camera_ids,
        vec![a.clone(), b.clone()]
    );
    let (generation, sent) = start(&mut c, bearer(&device));
    owner(&mut c, |x| {
        x.put_user(
            &user,
            Condition::Match(1),
            PutUser {
                email: None,
                name: "Viewer".into(),
                role: Role::Viewer,
                grants: vec![grant(&a, true, true)],
                can_switch_mode: None,
                may_send_links: None,
            },
        )
    })
    .unwrap();
    let seen = events(&mut c, &device, &generation, sent);
    assert!(
        matches!(seen.as_slice(), [Event::Reset { reason }] if reason == "generation_changed"),
        "{seen:?}"
    );
    let item = order_of(&mut c, bearer(&device));
    assert_eq!(item.value.camera_ids, vec![a.clone()]);
    assert_eq!(
        snapshot_order(&mut c, bearer(&device)),
        (u64::from(item.version), vec![a])
    );
}

#[test]
fn a_change_among_concealed_cameras_gives_the_same_item_and_version_and_sends_nothing() {
    let (_dir, mut c) = open();
    let [a, b, x, y] = ["A", "B", "X", "Y"].map(|n| add_camera(&mut c, n));
    let (_, device) = viewer(&mut c, vec![grant(&a, true, true), grant(&b, true, true)]);
    put_order(&mut c, &[&a, &x, &b, &y]);
    let before = order_of(&mut c, bearer(&device));
    let snapshot_before = snapshot_order(&mut c, bearer(&device));
    let (generation, sent) = start(&mut c, bearer(&device));
    // The admin moves only cameras this viewer can't see, adds one and removes one.
    put_order(&mut c, &[&y, &a, &b, &x]);
    let z = add_camera(&mut c, "Z");
    put_order(&mut c, &[&z, &a, &y, &b, &x]);
    remove(&mut c, &y);
    assert_ne!(
        full(&mut c).version,
        before.version,
        "the whole order moved"
    );
    let after = order_of(&mut c, bearer(&device));
    assert_eq!(plain(&after), plain(&before));
    assert_eq!(snapshot_order(&mut c, bearer(&device)), snapshot_before);
    // Nothing at all on the viewer's stream: no transaction, no camera_order entry.
    let seen = events(&mut c, &device, &generation, sent);
    assert!(seen.is_empty(), "{seen:?}");
}

#[test]
fn a_visible_reorder_sends_the_current_projection_once() {
    let (_dir, mut c) = open();
    let [a, b, x] = ["A", "B", "X"].map(|n| add_camera(&mut c, n));
    let (_, device) = viewer(&mut c, vec![grant(&a, true, true), grant(&b, true, true)]);
    let (generation, sent) = start(&mut c, bearer(&device));
    put_order(&mut c, &[&b, &x, &a]);
    let seen = events(&mut c, &device, &generation, sent);
    let expected = vec![b.clone(), a.clone()];
    assert_eq!(
        order_changes(&seen),
        vec![(viewing::order_version(&expected), expected.clone())]
    );
    assert_eq!(seen.len(), 1);
    // A later concealed-only change sends nothing more.
    let (_, sent) = start(&mut c, bearer(&device));
    put_order(&mut c, &[&x, &b, &a]);
    let seen = events(&mut c, &device, &generation, sent);
    assert!(seen.is_empty(), "{seen:?}");
    // The admin's own stream gets every reorder, as the whole list.
    assert_eq!(order_of(&mut c, bearer(&device)).value.camera_ids, expected);
}

#[test]
fn replay_from_an_old_cursor_ends_equal_to_the_snapshot() {
    let (_dir, mut c) = open();
    let [a, b, x] = ["A", "B", "X"].map(|n| add_camera(&mut c, n));
    let (_, device) = viewer(&mut c, vec![grant(&a, true, true), grant(&b, true, true)]);
    let (generation, sent) = start(&mut c, bearer(&device));
    put_order(&mut c, &[&b, &a, &x]);
    put_order(&mut c, &[&x, &a, &b]);
    put_order(&mut c, &[&a, &x, &b]);
    put_order(&mut c, &[&b, &x, &a]);
    let seen = events(&mut c, &device, &generation, sent);
    // Replay sends the projection as it is now each time, never the history between.
    let now = vec![b.clone(), a.clone()];
    let changes = order_changes(&seen);
    assert!(!changes.is_empty());
    assert!(
        changes
            .iter()
            .all(|(v, ids)| (*v, ids) == (viewing::order_version(&now), &now))
    );
    assert_eq!(
        changes.last().cloned().unwrap(),
        snapshot_order(&mut c, bearer(&device))
    );
}

#[test]
fn put_makes_the_order_canonical_and_an_unchanged_order_writes_nothing() {
    let (_dir, mut c) = open();
    let [a, b, d, gone] = ["A", "B", "D", "Gone"].map(|n| add_camera(&mut c, n));
    remove(&mut c, &gone);
    let unknown = id().unwrap();
    // Unknown and removed IDs and repeats are dropped; B and A, left out, follow in their current order.
    let item = put_order(&mut c, &[&d, &unknown, &gone, &d]);
    assert_eq!(item.value.camera_ids, vec![d.clone(), a.clone(), b.clone()]);
    assert_eq!(
        u64::from(item.version),
        viewing::order_version(&item.value.camera_ids)
    );
    assert_eq!(full(&mut c).value, item.value);
    // The same order again: same version, no journal entry, the configuration ETag where it was.
    let (config, revision) = (
        config_version(&mut c),
        owner(&mut c, |x| x.revision()).unwrap(),
    );
    let again = put_order(&mut c, &[&d, &a, &b]);
    assert_eq!(again.version, item.version);
    assert_eq!(config_version(&mut c), config);
    assert_eq!(owner(&mut c, |x| x.revision()).unwrap(), revision);
    // A different order moves the configuration ETag.
    put_order(&mut c, &[&a, &b, &d]);
    assert_eq!(config_version(&mut c), config + 1);
    // A stale or missing version is refused with the current one.
    let current = u64::from(full(&mut c).version);
    for condition in [
        Condition::Match(u64::from(item.version)),
        Condition::Create,
        Condition::Weak,
    ] {
        assert!(matches!(
            owner(&mut c, |x| x.put_camera_order(condition, PutCameraOrder { camera_ids: vec![] })),
            Err(Error::Stale(Some(v))) if v == current
        ));
    }
}

#[test]
fn creating_a_camera_appends_it_removing_drops_it_and_other_camera_writes_keep_the_order() {
    let (_dir, mut c) = open();
    assert_eq!(full(&mut c).value.camera_ids, vec![]);
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    put_order(&mut c, &[&b, &a]);
    let d = add_camera(&mut c, "A first by name");
    assert_eq!(
        full(&mut c).value.camera_ids,
        vec![b.clone(), a.clone(), d.clone()]
    );
    let order = full(&mut c);
    // Rename, state and copy change the camera, never the order.
    let v = owner(&mut c, |x| x.resource(ResourceKind::Camera, &d))
        .unwrap()
        .version;
    owner(&mut c, |x| {
        x.put_resource(
            ResourceKind::Camera,
            &d,
            Condition::Match(v.into()),
            camera_body("0 renamed"),
        )
    })
    .unwrap();
    let v = owner(&mut c, |x| x.resource(ResourceKind::Camera, &d))
        .unwrap()
        .version;
    owner(&mut c, |x| {
        x.put_camera_state(&d, Condition::Match(v.into()), sw_api::CameraState::Hidden)
    })
    .unwrap();
    let source = owner(&mut c, |x| x.resource(ResourceKind::Camera, &a))
        .unwrap()
        .version;
    let target = owner(&mut c, |x| x.resource(ResourceKind::Camera, &b))
        .unwrap()
        .version;
    owner(&mut c, |x| {
        x.copy_settings(
            sw_api::CopySettings {
                source: sw_api::PutTarget {
                    camera_id: a.clone(),
                    version: source,
                },
                targets: vec![sw_api::PutTarget {
                    camera_id: b.clone(),
                    version: target,
                }],
                sections: vec![sw_api::Section::Recording],
            },
            receipt(&id()?),
        )
    })
    .unwrap();
    assert_eq!(plain(&full(&mut c)), plain(&order));
    remove(&mut c, &a);
    assert_eq!(full(&mut c).value.camera_ids, vec![b, d]);
}

#[test]
fn creation_and_removal_reach_the_mirror_of_everyone_whose_order_they_change() {
    let (_dir, mut c, admin) = open_with_admin();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let (_, device) = viewer(&mut c, vec![grant(&a, true, true), grant(&b, true, true)]);
    let (admin_generation, admin_sent) = start(&mut c, bearer(&admin));
    let (generation, sent) = start(&mut c, bearer(&device));
    let d = add_camera(&mut c, "D");
    let stored = |c: &mut Control| -> Vec<Id> {
        let text: String =
            c.db.query_row(
                "SELECT value FROM control_items WHERE kind='camera_order'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str::<CameraOrder>(&text)
            .unwrap()
            .camera_ids
    };
    assert_eq!(stored(&mut c), vec![a.clone(), b.clone(), d.clone()]);
    remove(&mut c, &a);
    assert_eq!(stored(&mut c), vec![b.clone(), d.clone()]);
    // The admin's stream carries the order after each, the whole order now.
    let now = vec![b.clone(), d.clone()];
    let changes = order_changes(&events(&mut c, &admin, &admin_generation, admin_sent));
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(
        changes
            .iter()
            .all(|(v, ids)| (*v, ids) == (viewing::order_version(&now), &now))
    );
    // The viewer hears nothing of D, and of A's removal its own order without A.
    assert_eq!(
        order_changes(&events(&mut c, &device, &generation, sent)),
        vec![(viewing::order_version(std::slice::from_ref(&b)), vec![b])]
    );
}

#[test]
fn the_first_order_on_upgrade_sorts_by_folded_name_by_code_point_then_by_id() {
    let (dir, mut c) = open();
    let mut made = vec![];
    for name in ["Zed", "apple", "Émile", "Apple", "bob", "émile"] {
        made.push((name, add_camera(&mut c, name)));
    }
    // As a server before camera order had it: cameras, no order and no Viewing.
    c.db.execute(
        "DELETE FROM control_items WHERE kind IN ('camera_order','viewing')",
        [],
    )
    .unwrap();
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    let id_of = |name: &str| made.iter().find(|(n, _)| *n == name).unwrap().1.clone();
    let (apple_1, apple_2) = {
        let (x, y) = (id_of("apple"), id_of("Apple"));
        if x.as_str() < y.as_str() {
            (x, y)
        } else {
            (y, x)
        }
    };
    let (emile_1, emile_2) = {
        let (x, y) = (id_of("Émile"), id_of("émile"));
        if x.as_str() < y.as_str() {
            (x, y)
        } else {
            (y, x)
        }
    };
    // "é" (U+00E9) comes after "z": by code point, not by any locale.
    assert_eq!(
        full(&mut c).value.camera_ids,
        vec![
            apple_1,
            apple_2,
            id_of("bob"),
            id_of("Zed"),
            emile_1,
            emile_2
        ]
    );
    assert_eq!(
        owner(&mut c, |x| x.viewing()).unwrap().value,
        Viewing::default()
    );
    // A socket resumed from before the upgrade receives both new items.
    let journal: String =
        c.db.query_row(
            "SELECT changes FROM control_journal ORDER BY revision DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(journal.contains("\"camera_order\"") && journal.contains("\"viewing\""));
}

#[test]
fn a_mirror_resumed_across_the_upgrade_receives_its_order_even_when_it_is_empty() {
    let (dir, mut c) = open();
    let [_, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    // One viewer sees no camera at all, so its projection is empty; another sees B.
    let (_, none) = viewer(&mut c, vec![]);
    let (_, some) = viewer(&mut c, vec![grant(&b, true, true)]);
    // As a server before camera order had it, with both mirrors caught up there.
    c.db.execute(
        "DELETE FROM control_items WHERE kind IN ('camera_order','viewing')",
        [],
    )
    .unwrap();
    let cursors = [&none, &some].map(|t| start(&mut c, bearer(t)));
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    for (device, (generation, sent)) in [&none, &some].into_iter().zip(cursors) {
        let seen = events(&mut c, device, &generation, sent);
        assert_eq!(
            order_changes(&seen),
            vec![snapshot_order(&mut c, bearer(device))],
            "{seen:?}"
        );
        assert!(seen.iter().any(|e| matches!(e, Event::Transaction { changes, .. }
            if changes.iter().any(|c| matches!(c, Change::Upsert { entry } if matches!(entry.resource, Resource::Viewing { .. }))))));
    }
    assert_eq!(snapshot_order(&mut c, bearer(&none)).1, Vec::<Id>::new());
    assert_eq!(snapshot_order(&mut c, bearer(&some)).1, vec![b]);
}

/// For each transaction a viewer's socket sends, the kind and version of each change.
fn messages(events: &[Event]) -> Vec<Vec<(String, u64)>> {
    events
        .iter()
        .map(|e| match e {
            Event::Transaction { changes, .. } => changes
                .iter()
                .map(|c| match c {
                    Change::Upsert { entry } => {
                        let value = serde_json::to_value(&entry.resource).unwrap();
                        (
                            value["kind"].as_str().unwrap().to_owned(),
                            u64::from(entry.version),
                        )
                    }
                    Change::Remove { kind, .. } => (format!("remove {kind:?}"), 0),
                })
                .collect(),
            Event::Reset { reason } => vec![(format!("reset {reason}"), 0)],
        })
        .collect()
}

/// Two health samples for a camera the viewer sees, queued for its socket, with or without a reorder among cameras
/// it can't see between them; what the socket then sends.
fn samples_around(between: Between) -> Vec<Vec<(String, u64)>> {
    let (_dir, mut c) = open();
    let [a, x, y] = ["A", "X", "Y"].map(|n| add_camera(&mut c, n));
    let (_, device) = viewer(&mut c, vec![grant(&a, true, true)]);
    let fixture: Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let sample = |picture_us: i64| {
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["last_picture_us"] = picture_us.into();
        let health: sw_api::Health = serde_json::from_value(value).unwrap();
        std::collections::BTreeMap::from([(a.clone(), health)])
    };
    owner(&mut c, |x| x.publish_health(sample(1_000))).unwrap();
    let (generation, sent) = start(&mut c, bearer(&device));
    owner(&mut c, |x| x.publish_health(sample(2_000))).unwrap();
    match between {
        Between::Nothing => {}
        Between::ConcealedReorder => {
            put_order(&mut c, &[&y, &a, &x]);
        }
        Between::ConcealedCamera => {
            add_camera(&mut c, "Z");
        }
    }
    owner(&mut c, |x| x.publish_health(sample(3_000))).unwrap();
    messages(&events(&mut c, &device, &generation, sent))
}

#[test]
fn a_concealed_reorder_between_two_samples_leaves_the_viewers_replay_as_it_was() {
    let without = samples_around(Between::Nothing);
    // The two samples are combined into one message.
    assert_eq!(without, vec![vec![("health".to_owned(), 3)]]);
    assert_eq!(samples_around(Between::ConcealedReorder), without);
}

#[test]
fn any_change_a_viewer_cannot_see_between_two_samples_leaves_its_replay_as_it_was() {
    // A camera the viewer has no grant for is created (and appended to the order) between the samples.
    assert_eq!(
        samples_around(Between::ConcealedCamera),
        samples_around(Between::Nothing)
    );
}

enum Between {
    Nothing,
    ConcealedReorder,
    ConcealedCamera,
}

/// The stills settings with the import's rules: the stills fields are optional members of `[analysis]`, and its other
/// members stay required, so a table holding only the stills fields is refused and changes nothing.
#[test]
fn a_schema_2_analysis_table_holding_only_the_stills_fields_is_refused() {
    let (_dir, mut c) = open();
    add_camera(&mut c, "A");
    let analysis = |c: &mut Control| {
        owner(c, |x| x.resource(ResourceKind::Analysis, x.installation())).unwrap()
    };
    for stills in [
        toml::Table::from_iter([(
            "preview_max_bytes".to_owned(),
            toml::Value::Integer(5_000_000_000),
        )]),
        toml::Table::from_iter([(
            "defaults".to_owned(),
            toml::Value::Table(toml::Table::from_iter([(
                "preview_every_us".to_owned(),
                toml::Value::Integer(30_000_000),
            )])),
        )]),
    ] {
        let before = analysis(&mut c);
        let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
        table.insert("analysis".into(), toml::Value::Table(stills.clone()));
        let refused = import(&mut c, &toml::to_string(&table).unwrap());
        assert!(
            matches!(
                refused,
                Err(Error::Rule("malformed")
                    | Error::Detail {
                        code: "malformed",
                        ..
                    })
            ),
            "{stills:?}: {refused:?}"
        );
        let after = analysis(&mut c);
        assert_eq!(after.version, before.version, "{stills:?}");
        assert_eq!(after.value, before.value, "{stills:?}");
    }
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

#[test]
fn schema_2_round_trips_viewing_and_the_order() {
    let (_dir, mut c) = open();
    let [a, b, d] = ["A", "B", "D"].map(|n| add_camera(&mut c, n));
    put_order(&mut c, &[&d, &a, &b]);
    let chosen = Viewing {
        not_moving: NotMoving::Shown,
        labels: BoxLabels::ClassConfidence,
        tile_boxes: TileBoxes::Never,
        plain_motion: PlainMotion::Hidden,
        plain_motion_tiles: PlainMotionTiles::On,
        not_moving_labels: NotMovingLabels::On,
        time_format: TimeFormat::H12,
        ..Viewing::default()
    };
    owner(&mut c, |x| {
        x.put_viewing(Condition::Match(1), chosen.clone().into())
    })
    .unwrap();
    let text = export(&mut c, 2);
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(table["schema_version"].as_integer(), Some(2));
    assert_eq!(
        table["camera_order"],
        toml::Value::Array(
            [&d, &a, &b]
                .map(|id| toml::Value::String(id.as_str().into()))
                .into()
        )
    );
    assert_eq!(table["viewing"]["plain_motion"].as_str(), Some("hidden"));
    assert_eq!(table["viewing"]["plain_motion_tiles"].as_str(), Some("on"));
    assert_eq!(table["viewing"]["not_moving_labels"].as_str(), Some("on"));
    assert_eq!(table["viewing"]["time_format"].as_str(), Some("12h"));
    assert!(
        table["cameras"][a.as_str()].get("state").is_some(),
        "schema 2 keeps schema 1's states"
    );
    // Schemas 0 and 1 leave them out.
    for schema in [0, 1] {
        let older: toml::Table = toml::from_str(&export(&mut c, schema)).unwrap();
        assert!(!older.contains_key("viewing") && !older.contains_key("camera_order"));
    }
    // Change both, then import the export: both come back, and the ETag moves.
    put_order(&mut c, &[&a, &b, &d]);
    owner(&mut c, |x| {
        x.put_viewing(Condition::Match(2), PutViewing::default())
    })
    .unwrap();
    let before = config_version(&mut c);
    import(&mut c, &text).unwrap();
    assert_eq!(
        full(&mut c).value.camera_ids,
        vec![d.clone(), a.clone(), b.clone()]
    );
    assert_eq!(owner(&mut c, |x| x.viewing()).unwrap().value, chosen);
    assert!(config_version(&mut c) > before);
    assert_eq!(export(&mut c, 2), text);
}

#[test]
fn schema_0_and_1_imports_keep_viewing_and_the_order() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    let chosen = Viewing {
        not_moving: NotMoving::Hidden,
        ..Viewing::default()
    };
    for schema in [0, 1] {
        let text = export(&mut c, schema);
        put_order(&mut c, &[&b, &a]);
        let viewing = owner(&mut c, |x| x.viewing()).unwrap();
        owner(&mut c, |x| {
            x.put_viewing(
                Condition::Match(viewing.version.into()),
                chosen.clone().into(),
            )
        })
        .unwrap();
        let (order, viewing) = (full(&mut c), owner(&mut c, |x| x.viewing()).unwrap());
        import(&mut c, &text).unwrap();
        assert_eq!(plain(&full(&mut c)), plain(&order), "schema {schema}");
        assert_eq!(
            owner(&mut c, |x| x.viewing()).unwrap().version,
            viewing.version
        );
        put_order(&mut c, &[&a, &b]);
    }
    // A schema 2 file without either keeps them too.
    put_order(&mut c, &[&b, &a]);
    let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    table.remove("viewing");
    table.remove("camera_order");
    let order = full(&mut c);
    put_order(&mut c, &[&a, &b]);
    let kept = full(&mut c);
    import(&mut c, &toml::to_string(&table).unwrap()).unwrap();
    assert_ne!(plain(&kept), plain(&order));
    assert_eq!(plain(&full(&mut c)), plain(&kept));
}

#[test]
fn schemas_0_and_1_refuse_viewing_order_and_the_stills_fields_and_schema_2_applies_them() {
    let (_dir, mut c) = open();
    let [a, b] = ["A", "B"].map(|n| add_camera(&mut c, n));
    for schema in [0, 1] {
        for (key, value) in [
            (
                "viewing",
                json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint"}),
            ),
            ("camera_order", json!([a.as_str()])),
            ("analysis.preview_max_bytes", json!(5_000_000_000u64)),
            ("analysis.defaults.preview_every_us", json!(30_000_000)),
            (
                &format!("camera_analysis.{}.preview_every_us", a.as_str()),
                json!(5_000_000),
            ),
        ] {
            let mut table: toml::Table = toml::from_str(&export(&mut c, schema)).unwrap();
            let mut path: Vec<&str> = key.split('.').collect();
            let last = path.pop().unwrap();
            let mut at = &mut table;
            for part in path {
                at = at
                    .entry(part)
                    .or_insert_with(|| toml::Value::Table(Default::default()))
                    .as_table_mut()
                    .unwrap();
            }
            at.insert(last.into(), toml::Value::try_from(value).unwrap());
            let refused = import(&mut c, &toml::to_string(&table).unwrap());
            assert!(
                matches!(
                    refused,
                    Err(Error::Rule("malformed")
                        | Error::Detail {
                            code: "malformed",
                            ..
                        })
                ),
                "schema {schema} with {key}: {refused:?}"
            );
            if let Err(Error::Detail { field, .. }) = refused {
                assert_eq!(field.as_deref(), Some(key), "schema {schema}");
            }
        }
    }
    // The stills members are applied, and a new camera in the file is placed where its order says.
    let mut table: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();
    table["analysis"].as_table_mut().unwrap().insert(
        "preview_max_bytes".into(),
        toml::Value::Integer(5_000_000_000),
    );
    table["analysis"]["defaults"]
        .as_table_mut()
        .unwrap()
        .insert("preview_every_us".into(), toml::Value::Integer(30_000_000));
    let d = id().unwrap();
    let mut body = camera_body("D");
    body["endpoints"].as_object_mut().unwrap().remove("sub");
    let mut camera: toml::Table = toml::Value::try_from(body).unwrap().try_into().unwrap();
    camera.insert("state".into(), toml::Value::String("hidden".into()));
    table["cameras"]
        .as_table_mut()
        .unwrap()
        .insert(d.as_str().into(), camera.into());
    table
        .entry("camera_analysis")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .unwrap()
        .insert(
            d.as_str().into(),
            toml::Value::Table(toml::Table::from_iter([(
                "preview_every_us".to_owned(),
                toml::Value::Integer(5_000_000),
            )])),
        );
    table.insert(
        "camera_order".into(),
        toml::Value::Array(vec![
            toml::Value::String(b.as_str().into()),
            toml::Value::String(d.as_str().into()),
        ]),
    );
    import(&mut c, &toml::to_string(&table).unwrap()).unwrap();
    assert_eq!(full(&mut c).value.camera_ids, vec![b, d.clone(), a]);
    let analysis = owner(&mut c, |x| {
        x.resource(ResourceKind::Analysis, x.installation())
    })
    .unwrap();
    assert_eq!(analysis.value["preview_max_bytes"], 5_000_000_000u64);
    assert_eq!(analysis.value["defaults"]["preview_every_us"], 30_000_000);
    assert_eq!(
        owner(&mut c, |x| x.resource(ResourceKind::CameraAnalysis, &d))
            .unwrap()
            .value,
        json!({"preview_every_us": 5_000_000})
    );
}

#[test]
fn a_viewer_granted_an_own_list_camera_never_receives_the_viewing_default_list() {
    let (_dir, mut c) = open();
    let own = add_camera(&mut c, "Own");
    let concealed = add_camera(&mut c, "Concealed");
    let mut edit = camera_body("Own");
    edit["text_overlays"] = json!([]);
    owner(&mut c, |a| {
        a.put_resource(ResourceKind::Camera, &own, Condition::Match(1), edit)
    })
    .unwrap();
    let (_, device) = viewer(&mut c, vec![grant(&own, true, true)]);
    let (generation, revision) = start(&mut c, bearer(&device));
    let mut defaults = sw_api::default_text_overlays();
    defaults[0].template = "Concealed camera text".into();
    owner(&mut c, |a| {
        a.put_viewing(
            Condition::Match(1),
            PutViewing {
                default_text_overlays: Some(defaults),
                ..PutViewing::default()
            },
        )
    })
    .unwrap();

    let (read, snapshot) = c
        .read(bearer(&device), "local", |a| {
            Ok((a.viewing()?, a.snapshot(200, None)?))
        })
        .unwrap();
    let snapshot = serde_json::to_value(snapshot).unwrap();
    let items = snapshot["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .filter(|item| item["resource"]["kind"] == "catalog")
            .map(|item| (&item["id"], &item["resource"]["data"]["text_overlays"]))
            .collect::<Vec<_>>(),
        vec![(&json!(own), &json!([]))]
    );
    let snapshot_viewing = &items
        .iter()
        .find(|i| i["resource"]["kind"] == "viewing")
        .unwrap()["resource"]["data"];
    let events = serde_json::to_value(events(&mut c, &device, &generation, revision)).unwrap();
    let changes = events
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|event| event["changes"].as_array().unwrap());
    let mut viewing_changes =
        changes.filter(|change| change["entry"]["resource"]["kind"] == "viewing");
    let event_viewing = &viewing_changes.next().unwrap()["entry"]["resource"]["data"];
    assert!(viewing_changes.next().is_none());
    assert!(!events.to_string().contains(concealed.as_str()));
    let read = serde_json::to_value(read.value).unwrap();
    let leaks = [
        ("GET", &read),
        ("snapshot", snapshot_viewing),
        ("event", event_viewing),
    ]
    .into_iter()
    .filter_map(|(path, data)| data.get("default_text_overlays").is_some().then_some(path))
    .collect::<Vec<_>>();
    assert!(leaks.is_empty(), "default list leaked in {leaks:?}");
}
