//! Camera removal in the control database: the one transaction, the rules,
//! the deliveries, the receipt's replay, and what is refused after it.
use super::notifications::*;
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::{
    ChannelSettings, ChannelType, Incident, NotificationRule, RemovalFootage, Removed, TimeUs,
    Track,
};

const CHANNEL: &str = "00000000-0000-4000-8000-0000000000e1";
const ONLY: &str = "00000000-0000-4000-8000-0000000000f1";
const BOTH: &str = "00000000-0000-4000-8000-0000000000f2";
const KEY: &str = "00000000-0000-4000-8000-0000000000a9";

fn id_of(raw: &str) -> Id {
    raw.to_owned().try_into().unwrap()
}

fn owner<T>(c: &mut Control, f: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", f)
}

fn ts(us: i64) -> TimeUs {
    us.try_into().unwrap()
}

fn add_camera(c: &mut Control, name: &str) -> Id {
    let camera = id().unwrap();
    owner(c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({"name":name,"enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    camera
}

fn version(c: &mut Control, camera: &Id) -> u64 {
    owner(c, |a| a.resource(ResourceKind::Camera, camera))
        .unwrap()
        .version
        .into()
}

fn no_footage() -> RemovalFootage {
    RemovalFootage {
        segments_left: 0u64.try_into().unwrap(),
        bytes_left: 0u64.try_into().unwrap(),
        at_least: false,
        quarantined: 0u64.try_into().unwrap(),
        locations: vec![],
    }
}

fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/cameras/x/remove",
        content_type: "",
        body: b"",
    }
}

fn remove(c: &mut Control, camera: &Id) -> Result<Removed> {
    let v = version(c, camera);
    let key = id().unwrap();
    owner(c, |a| {
        a.remove_camera(
            camera,
            Condition::Match(v),
            Some(receipt(&key)),
            no_footage(),
        )
    })
}

fn rule(cameras: &[&Id]) -> NotificationRule {
    serde_json::from_value(json!({
        "name": "Rule",
        "enabled": true,
        "channel_ids": [CHANNEL],
        "cameras": cameras,
        "classes": [],
        "zones": [],
        "kinds": [],
        "schedule": null,
        "cooldown_us": 0
    }))
    .unwrap()
}

fn put_channel(c: &mut Control) {
    owner(c, |a| {
        let settings = ChannelSettings {
            url: Some("https://hooks.example.test/in".to_owned().into()),
            ..Default::default()
        };
        let view = channel_view(ChannelType::Webhook, &settings)?;
        a.put_channel(
            &id_of(CHANNEL),
            Condition::Create,
            ChannelWrite {
                name: "Hooks",
                channel_type: ChannelType::Webhook,
                settings: Some(("channel-one", view)),
                same_email_login_as: None,
            },
        )
    })
    .unwrap();
}

fn notice(c: &Control, camera: &Id, incident: u32, rule: &str) -> Admission {
    c.queue_delivery(&NewDelivery {
        rule_id: rule,
        channel_id: CHANNEL,
        incident_id: &format!("00000000-0000-4000-8000-{incident:012x}"),
        phase: "start",
        created_us: 1_000,
        notification: &json!({"title":"t","event":{"camera_id":camera.as_str()}}).to_string(),
        image: None,
    })
    .unwrap()
}

fn deliveries(c: &Control) -> Vec<(i64, String, String)> {
    c.db.prepare("SELECT seq,state,json_extract(notification,'$.event.camera_id') FROM control_deliveries ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn track(camera: &Id) -> Track {
    Track {
        camera_id: camera.clone(),
        analysis_run_id: None,
        model_version: None,
        class: 1,
        start_us: ts(1_000),
        last_us: ts(2_000),
        end_us: None,
        end_reason: None,
        confirmed_us: None,
        moved_us: None,
        stationary_since_us: None,
        zone_ids: vec![],
        max_confidence: 50_000,
        predecessor_id: None,
        successor_id: None,
        attributes: BTreeMap::new(),
    }
}

fn incident(camera: &Id) -> Incident {
    Incident {
        camera_id: camera.clone(),
        kind: "object".into(),
        start_us: ts(1_000),
        end_us: None,
        activity_start_us: ts(1_000),
        activity_end_us: ts(2_000),
        track_ids: vec![],
        classes: vec![1],
        zone_ids: vec![],
        snapshot: None,
        motion_peak: None,
        detector_ran: Some(true),
        camera_kind: None,
        topic: None,
        related: vec![],
        region: None,
        with_person: None,
        found_later: None,
    }
}

fn last_journal(c: &Control) -> Vec<Value> {
    let text: String =
        c.db.query_row(
            "SELECT changes FROM control_journal ORDER BY revision DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str::<Value>(&text)
        .unwrap()
        .as_array()
        .cloned()
        .unwrap()
}

/// Removal: one mirror transaction with every removal (active track and incident entries included), the
/// rule upserts and the `removal` entry; reads answer 404 at once.
#[test]
fn a_removal_is_one_mirror_transaction_and_every_read_answers_404_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = add_camera(&mut c, "Front porch");
    let other = add_camera(&mut c, "Yard");
    put_channel(&mut c);
    let zone = id().unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Zone,
            &zone,
            Condition::Create,
            json!({"camera_id":camera,"name":"Gate","polygon":[{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}],"classes":[]}),
        )?;
        a.put_rule(&id_of(ONLY), Condition::Create, rule(&[&camera]))?;
        a.put_rule(&id_of(BOTH), Condition::Create, rule(&[&camera, &other]))?;
        let fixture: Value =
            serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
        let health: sw_api::Health = serde_json::from_value(fixture["value"].clone()).unwrap();
        a.publish_health(BTreeMap::from([(camera.clone(), health)]))?;
        let footage: sw_api::Footage = serde_json::from_value(json!({
            "main": {"recording_since_us": 1_000, "last_end_us": 500, "earliest_us": 100, "rewrites": 0},
            "sub": null
        }))
        .unwrap();
        a.publish_footage(BTreeMap::from([(camera.clone(), Some(footage))]))?;
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: id_of("00000000-0000-4000-8000-0000000000b1"),
                track: track(&camera),
            },
            AnalysisChange::IncidentUpsert {
                id: id_of("00000000-0000-4000-8000-0000000000b2"),
                incident: incident(&camera),
            },
        ])
    })
    .unwrap();

    let removed = remove(&mut c, &camera).unwrap();
    assert_eq!(removed.camera_id, camera);
    assert_eq!(removed.removal.name, "Front porch");
    assert_eq!(removed.removal.pictures, "deleting");

    let changes = last_journal(&c);
    let removes: Vec<(String, String)> = changes
        .iter()
        .filter(|ch| ch["op"] == "remove")
        .map(|ch| {
            (
                ch["kind"].as_str().unwrap().to_owned(),
                ch["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    for (kind, id) in [
        ("catalog", camera.as_str()),
        ("health", camera.as_str()),
        ("footage", camera.as_str()),
        ("camera_analysis", camera.as_str()),
        ("zone", zone.as_str()),
        ("track", "00000000-0000-4000-8000-0000000000b1"),
        ("incident", "00000000-0000-4000-8000-0000000000b2"),
        ("camera", camera.as_str()),
    ] {
        assert!(
            removes.contains(&(kind.to_owned(), id.to_owned())),
            "{kind} {id} not removed in the removal's transaction: {changes:?}"
        );
    }
    let upserts: Vec<(String, String)> = changes
        .iter()
        .filter(|ch| ch["op"] == "upsert")
        .map(|ch| {
            (
                ch["entry"]["resource"]["kind"].as_str().unwrap().to_owned(),
                ch["entry"]["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    for (kind, id) in [
        ("notification_rule", ONLY),
        ("notification_rule", BOTH),
        ("removal", camera.as_str()),
    ] {
        assert!(
            upserts.contains(&(kind.to_owned(), id.to_owned())),
            "{kind} {id} not upserted in the removal's transaction: {changes:?}"
        );
    }

    // Every read of it answers not_found at once; the other camera is untouched.
    for kind in [ResourceKind::Camera, ResourceKind::Catalog] {
        assert!(matches!(
            c.read(Credential::Owner, "unix", |a| a.resource(kind, &camera)),
            Err(Error::Rule("not_found"))
        ));
    }
    assert!(matches!(
        c.read(Credential::Owner, "unix", |a| a.camera_items(
            ResourceKind::Zone,
            Some(&camera),
            50,
            None
        )),
        Err(Error::Rule("not_found"))
    ));
    assert_eq!(
        c.read(Credential::Owner, "unix", |a| a.camera_lifecycle(&camera))
            .unwrap(),
        Lifecycle::Removed
    );
    assert!(
        c.read(Credential::Owner, "unix", |a| a
            .resource(ResourceKind::Catalog, &other))
            .is_ok()
    );
    // Its archive name is removing for good (the recording plan carries this list).
    assert_eq!(
        c.read(Credential::Owner, "unix", |a| a.removing_streams())
            .unwrap(),
        [camera.as_str().to_owned()]
    );
    assert_eq!(
        c.read(Credential::Owner, "unix", |a| a.pending_removals())
            .unwrap()
            .len(),
        1
    );
}

/// A viewer of the camera, with either grant, receives the removal of its active track and
/// incident in the removal's transaction (they carry the camera ID, as zones and masks do); a viewer of another
/// camera receives none of it.
#[test]
fn a_viewer_of_the_camera_receives_its_track_and_incident_removals() {
    use super::analysis_tests::{bearer, bootstrap_admin, collect_events, issue_viewer};
    use sw_api::{Change, Event};
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let camera = add_camera(&mut c, "Front porch");
    let other = add_camera(&mut c, "Yard");
    let (track_id, incident_id) = (
        id_of("00000000-0000-4000-8000-0000000000b1"),
        id_of("00000000-0000-4000-8000-0000000000b2"),
    );
    owner(&mut c, |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: track_id.clone(),
                track: track(&camera),
            },
            AnalysisChange::IncidentUpsert {
                id: incident_id.clone(),
                incident: incident(&camera),
            },
        ])
    })
    .unwrap();
    let live = issue_viewer(&mut c, &admin, &[(&camera, true, false)]);
    let playback = issue_viewer(&mut c, &admin, &[(&camera, false, true)]);
    let elsewhere = issue_viewer(&mut c, &admin, &[(&other, true, true)]);
    let start = |c: &mut Control, t| {
        c.read(bearer(t), "local", |a| Ok((a.generation()?, a.revision()?)))
            .unwrap()
    };
    let at = [
        start(&mut c, &live),
        start(&mut c, &playback),
        start(&mut c, &elsewhere),
    ];

    remove(&mut c, &camera).unwrap();

    for (viewer, (generation, revision)) in [&live, &playback].into_iter().zip(&at) {
        let events = collect_events(&mut c, bearer(viewer), generation, *revision);
        let changes: Vec<&Change> = events
            .iter()
            .flat_map(|e| match e {
                Event::Transaction { changes, .. } => changes.iter().collect(),
                _ => vec![],
            })
            .collect();
        for (kind, id) in [("track", &track_id), ("incident", &incident_id)] {
            assert!(
                changes.iter().any(
                    |ch| matches!(ch, Change::Remove { kind: k, id: i } if k == kind && i == id)
                ),
                "the viewer did not receive the {kind}'s removal: {events:?}"
            );
        }
    }
    let (generation, revision) = &at[2];
    let events = collect_events(&mut c, bearer(&elsewhere), generation, *revision);
    assert!(events.is_empty(), "{events:?}");
}

/// Removal: a rule naming only the camera keeps its ID, matches nothing and is off, and turning it on with
/// only that camera is refused; a rule naming others loses it.
#[test]
fn a_rule_naming_only_the_camera_is_turned_off_and_one_naming_others_loses_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = add_camera(&mut c, "Front porch");
    let other = add_camera(&mut c, "Yard");
    put_channel(&mut c);
    owner(&mut c, |a| {
        a.put_rule(&id_of(ONLY), Condition::Create, rule(&[&camera]))?;
        a.put_rule(&id_of(BOTH), Condition::Create, rule(&[&camera, &other]))
    })
    .unwrap();
    let counted = c
        .read(Credential::Owner, "unix", |a| a.removal_rules(&camera))
        .unwrap();
    assert_eq!(counted.turned_off.len(), 1);
    assert_eq!(counted.turned_off[0].id.as_str(), ONLY);
    assert_eq!(counted.changed.len(), 1);
    assert_eq!(counted.changed[0].id.as_str(), BOTH);

    remove(&mut c, &camera).unwrap();
    let only = owner(&mut c, |a| {
        a.resource(ResourceKind::NotificationRule, &id_of(ONLY))
    })
    .unwrap();
    assert_eq!(only.value["enabled"], false);
    assert_eq!(only.value["cameras"], json!([camera.as_str()]));
    let both = owner(&mut c, |a| {
        a.resource(ResourceKind::NotificationRule, &id_of(BOTH))
    })
    .unwrap();
    assert_eq!(both.value["enabled"], true);
    assert_eq!(both.value["cameras"], json!([other.as_str()]));

    // Turning it on again with only the removed camera is refused, naming `cameras`; off, it may be edited.
    let refused = owner(&mut c, |a| {
        a.put_rule(
            &id_of(ONLY),
            Condition::Match(only.version.into()),
            rule(&[&camera]),
        )
    });
    assert!(
        matches!(&refused, Err(Error::Detail { code: "invalid_value", field: Some(f), .. }) if f == "cameras"),
        "{refused:?}"
    );
    let mut off = rule(&[&camera]);
    off.enabled = false;
    owner(&mut c, |a| {
        a.put_rule(&id_of(ONLY), Condition::Match(only.version.into()), off)
    })
    .unwrap();
}

/// Removal: the camera's queued and finished deliveries are deleted, the history of an incident already
/// pruned from analysis too (found by the camera its stored event carries); another camera's stay; and no delivery is
/// queued for the camera after the commit.
#[test]
fn the_cameras_deliveries_are_deleted_and_none_is_queued_after_the_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = add_camera(&mut c, "Front porch");
    let other = add_camera(&mut c, "Yard");
    put_channel(&mut c);
    owner(&mut c, |a| {
        a.put_rule(&id_of(BOTH), Condition::Create, rule(&[&camera, &other]))
    })
    .unwrap();
    let Admission::Queued(finished) = notice(&c, &camera, 1, BOTH) else {
        panic!("not queued");
    };
    c.record_delivery(
        finished,
        1,
        1_000,
        &Outcome::Delivered {
            status: 200,
            picture: "none",
        },
        None,
    )
    .unwrap();
    assert!(matches!(notice(&c, &camera, 2, BOTH), Admission::Queued(_)));
    let Admission::Queued(kept) = notice(&c, &other, 3, BOTH) else {
        panic!("not queued");
    };
    assert_eq!(deliveries(&c).len(), 3);

    remove(&mut c, &camera).unwrap();
    assert_eq!(
        deliveries(&c),
        [(kept, "pending".to_owned(), other.as_str().to_owned())]
    );
    // A notice of the removed camera after the commit is refused, with no record.
    assert_eq!(
        notice(&c, &camera, 4, BOTH),
        Admission::Refused("camera_removed")
    );
    assert_eq!(deliveries(&c).len(), 1);
    // An outcome for a deleted row writes nothing back.
    c.record_delivery(
        finished,
        2,
        2_000,
        &Outcome::Failed {
            status: None,
            error: "late".into(),
        },
        None,
    )
    .unwrap();
    assert_eq!(deliveries(&c).len(), 1);
}

/// Removal: a retry with the same Idempotency-Key after the commit gets the same receipt, although its
/// If-Match is now stale; a new key on the removed camera is 412; creating with its ID is 409 retired_id; a camera
/// without an archive mapping is 409 archive_unmapped.
#[test]
fn the_receipt_replays_and_the_id_stays_retired() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = add_camera(&mut c, "Front porch");
    let v = version(&mut c, &camera);
    let key = id_of(KEY);
    let first = owner(&mut c, |a| {
        a.remove_camera(
            &camera,
            Condition::Match(v),
            Some(receipt(&key)),
            no_footage(),
        )
    })
    .unwrap();
    let again = owner(&mut c, |a| {
        a.remove_camera(
            &camera,
            Condition::Match(v),
            Some(receipt(&key)),
            no_footage(),
        )
    })
    .unwrap();
    assert_eq!(
        serde_json::to_value(&first).unwrap(),
        serde_json::to_value(&again).unwrap()
    );
    let fresh = id().unwrap();
    assert!(matches!(
        owner(&mut c, |a| a.remove_camera(
            &camera,
            Condition::Match(v),
            Some(receipt(&fresh)),
            no_footage()
        )),
        Err(Error::Stale(None))
    ));
    assert!(matches!(
        owner(&mut c, |a| {
            a.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            json!({"name":"Again","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
        )
        }),
        Err(Error::Rule("retired_id"))
    ));

    let unmapped = add_camera(&mut c, "Old");
    c.db.execute(
        "DELETE FROM control_archives WHERE camera=?",
        [unmapped.as_str()],
    )
    .unwrap();
    let v = version(&mut c, &unmapped);
    assert!(matches!(
        owner(&mut c, |a| a.remove_camera(
            &unmapped,
            Condition::Match(v),
            None,
            no_footage()
        )),
        Err(Error::Detail {
            code: "archive_unmapped",
            ..
        })
    ));
    assert!(
        owner(&mut c, |a| a.resource(ResourceKind::Camera, &unmapped)).is_ok(),
        "nothing changed"
    );
}

/// Publications after the commit: a track end and an incident end of the camera published after the
/// commit are dropped, so no entry of it comes back.
#[test]
fn analysis_published_for_a_removed_camera_after_the_commit_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = add_camera(&mut c, "Front porch");
    let track_id = id_of("00000000-0000-4000-8000-0000000000b1");
    let incident_id = id_of("00000000-0000-4000-8000-0000000000b2");
    owner(&mut c, |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: track_id.clone(),
                track: track(&camera),
            },
            AnalysisChange::IncidentUpsert {
                id: incident_id.clone(),
                incident: incident(&camera),
            },
        ])
    })
    .unwrap();
    remove(&mut c, &camera).unwrap();
    let head = c.journal_head().get();
    let mut ended = track(&camera);
    ended.end_us = Some(ts(3_000));
    ended.end_reason = Some("settings_changed".into());
    let mut closed = incident(&camera);
    closed.end_us = Some(ts(3_000));
    owner(&mut c, |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackEnd {
                id: track_id.clone(),
                track: ended,
            },
            AnalysisChange::IncidentEnd {
                id: incident_id.clone(),
                incident: closed,
            },
        ])
    })
    .unwrap();
    assert_eq!(c.journal_head().get(), head, "nothing published");
    let (tracks, incidents) = c
        .read(Credential::Owner, "unix", |a| a.active_analysis())
        .unwrap();
    assert!(tracks.is_empty() && incidents.is_empty());
}

/// A create whose ID or archive key equals another camera's ID or archive key, ignoring case, live or
/// removed, is refused with 409 `conflict` naming the field, and every new camera gets its mapping.
#[test]
fn a_create_matching_another_cameras_id_or_key_ignoring_case_is_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let add = |c: &mut Control, key: &str| {
        owner(c, |a| {
            a.add_local_camera(
                key,
                None,
                "rtsp://127.0.0.1:9/m",
                "rtsp://127.0.0.1:9/s",
                None,
            )
        })
    };
    // A camera made with the CLI has an ID of its own beside its key, and is mapped as it is created.
    let porch = add(&mut c, "porch").unwrap();
    let (_, archive, _) = owner(&mut c, |a| a.removal_subject(&porch)).unwrap();
    assert_eq!(archive, "porch");
    assert!(owner(&mut c, |a| a.unmapped_cameras()).unwrap().is_empty());
    // A key equal to its ID, ignoring case, is refused: the footage folders would share a name on a volume that
    // ignores case.
    let upper = porch.as_str().to_ascii_uppercase();
    let refused = add(&mut c, &upper);
    assert!(
        matches!(&refused, Err(Error::Detail { code: "conflict", field: Some(f), .. }) if f == "key"),
        "{refused:?}"
    );
    // Removed, the camera's ID and key stay taken.
    let v = version(&mut c, &porch);
    let key = id().unwrap();
    owner(&mut c, |a| {
        a.remove_camera(
            &porch,
            Condition::Match(v),
            Some(receipt(&key)),
            no_footage(),
        )
    })
    .unwrap();
    let refused = add(&mut c, &upper);
    assert!(
        matches!(
            &refused,
            Err(Error::Detail {
                code: "conflict",
                ..
            })
        ),
        "{refused:?}"
    );
    assert!(matches!(
        add(&mut c, "PORCH"),
        Err(Error::Rule("retired_id"))
    ));
}

/// A camera removed through its own action, as `POST /cameras/{id}/remove` does with nothing counted: what other
/// tests use since DELETE refuses a camera.
pub(crate) fn removed(
    a: &mut Authorized<'_>,
    camera: &Id,
    condition: Condition,
) -> Result<Removed> {
    a.remove_camera(camera, condition, None, no_footage())
}

/// Older paths, in the control database: DELETE of a camera and an import of the API's backup
/// leaving it out (a backup from before cameras were removed by their own action, schema 0) are each refused with
/// `use_remove_action`, and nothing changes.
#[test]
fn delete_and_an_import_leaving_a_camera_out_are_refused_and_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let kept = add_camera(&mut c, "Yard");
    let (_, before) = owner(&mut c, |a| a.export_config_schema(0)).unwrap();
    let camera = add_camera(&mut c, "Front porch");
    let head = c.journal_head().get();
    let v = version(&mut c, &camera);
    let refused = owner(&mut c, |a| {
        a.delete_resource(ResourceKind::Camera, &camera, Condition::Match(v))
    })
    .unwrap_err();
    assert!(
        matches!(&refused, Error::Detail { code: "use_remove_action", message, field: None }
            if message.contains(&format!("POST /v0/cameras/{}/remove", camera.as_str()))),
        "{refused:?}"
    );
    let (config, _) = owner(&mut c, |a| a.export_config()).unwrap();
    let refused = owner(&mut c, |a| {
        a.import_config(Condition::Match(config.into()), &before)
    })
    .unwrap_err();
    assert!(
        matches!(&refused, Error::Detail { code: "use_remove_action", message, field: Some(f) }
            if f == "cameras" && message.contains(&format!("Front porch ({})", camera.as_str()))
                && !message.contains(kept.as_str())),
        "{refused:?}"
    );
    assert_eq!(c.journal_head().get(), head, "nothing changed");
    owner(&mut c, |a| a.resource(ResourceKind::Camera, &camera)).unwrap();
}
