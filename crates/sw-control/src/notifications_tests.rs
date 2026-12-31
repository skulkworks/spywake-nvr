//! Notification rules, channels and the delivery queue.
use super::notifications::*;
use super::*;
use serde_json::{Value, json};
use sw_api::{
    ChannelHeader, ChannelSettings, ChannelType, DeliveriesQuery, Delivery, DeliveryState,
    IssueKey, IssuedToken, NotificationRule, PutGrant, Redeem,
};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
const ZONE: &str = "00000000-0000-4000-8000-0000000000d1";
const CHANNEL: &str = "00000000-0000-4000-8000-0000000000e1";
const RULE: &str = "00000000-0000-4000-8000-0000000000f1";

fn id_of(raw: &str) -> Id {
    raw.to_owned().try_into().unwrap()
}

fn owner<T>(c: &mut Control, f: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "local", f)
}

/// A server with one camera, one zone on it and one webhook channel.
fn setup() -> (tempfile::TempDir, Control) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    owner(&mut c, |a| {
        a.put_resource(
            ResourceKind::Camera,
            &id_of(CAMERA),
            Condition::Create,
            json!({"name":"Driveway","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
        )?;
        a.put_resource(
            ResourceKind::Zone,
            &id_of(ZONE),
            Condition::Create,
            json!({"camera_id":CAMERA,"name":"Gate","polygon":[{"x":0.1,"y":0.1},{"x":0.5,"y":0.1},{"x":0.5,"y":0.5}],"classes":[]}),
        )?;
        put_webhook(a, CHANNEL, Condition::Create, "channel-one")?;
        Ok(())
    })
    .unwrap();
    (dir, c)
}

fn webhook() -> ChannelSettings {
    ChannelSettings {
        url: Some(
            "https://hooks.example.test:8443/in/secret-path?token=secret-query"
                .to_owned()
                .into(),
        ),
        headers: Some(vec![ChannelHeader {
            name: "Authorization".into(),
            value: "Bearer secret-header".to_owned().into(),
        }]),
        signing_secret: Some("secret-signing".to_owned().into()),
        ..Default::default()
    }
}

fn put_webhook(
    a: &mut Authorized<'_>,
    id: &str,
    condition: Condition,
    reference: &str,
) -> Result<(sw_api::Item<Value>, Option<String>)> {
    let view = channel_view(ChannelType::Webhook, &webhook())?;
    a.put_channel(
        &id_of(id),
        condition,
        ChannelWrite {
            name: "Hooks",
            channel_type: ChannelType::Webhook,
            settings: Some((reference, view)),
            same_email_login_as: None,
        },
    )
}

fn rule() -> NotificationRule {
    serde_json::from_value(json!({
        "name": " Gate at night ",
        "enabled": true,
        "channel_ids": [CHANNEL],
        "cameras": [CAMERA],
        "classes": [1],
        "zones": [ZONE],
        "kinds": ["object"],
        "schedule": {"zone": "America/Boise", "intervals": [{"day": "mon", "start_minute": 0, "end_minute": 360}]},
        "cooldown_us": 60_000_000
    }))
    .unwrap()
}

fn put_rule(
    c: &mut Control,
    id: &str,
    condition: Condition,
    rule: NotificationRule,
) -> Result<sw_api::Item<Value>> {
    owner(c, |a| a.put_rule(&id_of(id), condition, rule))
}

fn refused(r: Result<impl std::fmt::Debug>) -> &'static str {
    match r {
        Err(Error::Rule(code)) | Err(Error::Detail { code, .. }) => code,
        Err(Error::Stale(_)) => "stale_version",
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_rule_is_stored_trimmed_and_every_reference_and_limit_is_checked() {
    let (_dir, mut c) = setup();
    let item = put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    assert_eq!(item.value["name"], "Gate at night");
    assert_eq!(item.value["cameras"], json!([CAMERA]));
    type Change = Box<dyn Fn(&mut NotificationRule)>;
    let bad: Vec<(&str, Change)> = vec![
        ("blank name", Box::new(|r| r.name = "  ".into())),
        ("long name", Box::new(|r| r.name = "x".repeat(65))),
        (
            "unknown channel",
            Box::new(|r| r.channel_ids = vec![id_of(RULE)]),
        ),
        (
            "unknown camera",
            Box::new(|r| r.cameras = vec![id_of(RULE)]),
        ),
        (
            "repeated camera",
            Box::new(|r| r.cameras = vec![id_of(CAMERA), id_of(CAMERA)]),
        ),
        ("unknown zone", Box::new(|r| r.zones = vec![id_of(RULE)])),
        ("bad class", Box::new(|r| r.classes = vec![100])),
        ("repeated class", Box::new(|r| r.classes = vec![1, 1])),
        ("bad kind", Box::new(|r| r.kinds = vec!["doorbell".into()])),
        (
            "repeated kind",
            Box::new(|r| r.kinds = vec!["object".into(), "object".into()]),
        ),
        (
            "long cooldown",
            Box::new(|r| r.cooldown_us = (sw_api::MAX_COOLDOWN_US + 1).try_into().unwrap()),
        ),
        (
            "unknown time zone",
            Box::new(|r| r.schedule.as_mut().unwrap().zone = "Nowhere/City".into()),
        ),
        (
            "bad interval",
            Box::new(|r| r.schedule.as_mut().unwrap().intervals[0].end_minute = 0),
        ),
    ];
    for (what, change) in bad {
        let mut r = rule();
        change(&mut r);
        assert_eq!(
            refused(put_rule(
                &mut c,
                "00000000-0000-4000-8000-000000000a01",
                Condition::Create,
                r
            )),
            "invalid_value",
            "{what}"
        );
    }
    // A rule's ID is its item ID: a second create with it is refused, as is one with a retired ID.
    assert_eq!(
        refused(put_rule(&mut c, RULE, Condition::Create, rule())),
        "stale_version"
    );
    let gone = "00000000-0000-4000-8000-000000000a02";
    put_rule(&mut c, gone, Condition::Create, rule()).unwrap();
    owner(&mut c, |a| a.delete_rule(&id_of(gone), Condition::Match(1))).unwrap();
    assert_eq!(
        refused(put_rule(&mut c, gone, Condition::Create, rule())),
        "retired_id"
    );
    // A removed camera stays acceptable in a rule (it then matches nothing), so an edit that keeps it is not refused
    // while the rule is off; the removal turned it off, and turning it on with only removed cameras is refused.
    owner(&mut c, |a| {
        let footage = serde_json::from_value(
            json!({"segments_left":0,"bytes_left":0,"at_least":false,"quarantined":0,"locations":[]}),
        )?;
        a.remove_camera(&id_of(CAMERA), Condition::Match(1), None, footage)
    })
    .unwrap();
    assert_eq!(
        refused(put_rule(&mut c, RULE, Condition::Match(2), rule())),
        "invalid_value"
    );
    let mut off = rule();
    off.enabled = false;
    put_rule(&mut c, RULE, Condition::Match(2), off).unwrap();
    // The generic write never takes a notification kind.
    assert_eq!(
        refused(owner(&mut c, |a| a.put_resource(
            ResourceKind::NotificationRule,
            &id_of(RULE),
            Condition::Match(2),
            serde_json::to_value(rule()).unwrap()
        ))),
        "invalid_value"
    );
}

#[test]
fn a_rules_switches_default_false_persist_and_read_false_from_old_rows() {
    for field in ["left_objects", "send_end"] {
        rule_switch_defaults_false_persists_and_normalizes_old_rows(field);
    }
}

fn rule_switch_defaults_false_persists_and_normalizes_old_rows(field: &str) {
    let (_dir, mut c) = setup();
    let on = |rule: &NotificationRule| serde_json::to_value(rule).unwrap()[field] == json!(true);
    let item = put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    assert_eq!(item.value[field], json!(false), "{field}");

    let mut opted_in: Value = serde_json::to_value(rule()).unwrap();
    opted_in[field] = json!(true);
    let opted_in: NotificationRule = serde_json::from_value(opted_in).unwrap();
    let saved = put_rule(&mut c, RULE, Condition::Match(1), opted_in.clone()).unwrap();
    assert_eq!(saved.value[field], json!(true));
    let listed = c.notification_rules().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(on(&listed[0].1));

    // A row stored before the field existed.
    c.db.execute(
        "UPDATE control_items SET value = json_remove(value, '$.' || ?) WHERE kind = 'notification_rule' AND id = ?",
        [field, RULE],
    )
    .unwrap();
    let read = owner(&mut c, |a| {
        a.resource(ResourceKind::NotificationRule, &id_of(RULE))
    })
    .unwrap();
    assert_eq!(read.value[field], json!(false), "{field}");
    let page = owner(&mut c, |a| {
        a.resources(ResourceKind::NotificationRule, 50, None)
    })
    .unwrap();
    assert_eq!(page.items[0]["value"][field], json!(false));
    let rules = c.notification_rules().unwrap();
    assert!(!on(&rules[0].1));
    let snapshot = owner(&mut c, |a| a.snapshot(200, None)).unwrap();
    let mirrored = snapshot
        .items
        .into_iter()
        .find(|e| e.id.as_str() == RULE)
        .expect("mirrored notification_rule");
    let data = serde_json::to_value(mirrored.resource).unwrap();
    assert_eq!(data["data"][field], json!(false));

    // A PUT that leaves the field out turns it off.
    let saved = put_rule(&mut c, RULE, Condition::Match(2), opted_in).unwrap();
    assert_eq!(saved.value[field], json!(true));
    let mut omitted = serde_json::to_value(rule()).unwrap();
    omitted.as_object_mut().unwrap().remove(field);
    let saved = put_rule(
        &mut c,
        RULE,
        Condition::Match(3),
        serde_json::from_value(omitted).unwrap(),
    )
    .unwrap();
    assert_eq!(saved.value[field], json!(false));
}

#[test]
fn at_most_one_hundred_rules() {
    let (_dir, mut c) = setup();
    for n in 0..100 {
        put_rule(
            &mut c,
            &format!("00000000-0000-4000-8000-{n:012}"),
            Condition::Create,
            rule(),
        )
        .unwrap();
    }
    assert_eq!(
        refused(put_rule(&mut c, RULE, Condition::Create, rule())),
        "invalid_value"
    );
    // Replacing one of them is not a new one.
    put_rule(
        &mut c,
        "00000000-0000-4000-8000-000000000007",
        Condition::Match(1),
        rule(),
    )
    .unwrap();
}

#[test]
fn a_channel_shows_only_where_it_delivers_and_keeps_its_settings_on_an_edit_without_them() {
    let (_dir, mut c) = setup();
    let item = owner(&mut c, |a| {
        a.resource(ResourceKind::NotificationChannel, &id_of(CHANNEL))
    })
    .unwrap();
    assert_eq!(
        item.value,
        json!({"name":"Hooks","type":"webhook","header_names":["Authorization"],"signing_secret_set":true,"token_set":false})
    );
    assert!(
        !item.value.to_string().contains("secret-"),
        "{}",
        item.value
    );
    // An edit without settings keeps the stored ones and their file; a type change needs new ones.
    let (item, replaced) = owner(&mut c, |a| {
        a.put_channel(
            &id_of(CHANNEL),
            Condition::Match(1),
            ChannelWrite {
                name: "Renamed",
                channel_type: ChannelType::Webhook,
                settings: None,
                same_email_login_as: None,
            },
        )
    })
    .unwrap();
    assert!(item.value.get("destination").is_none());
    assert_eq!(item.value["name"], "Renamed");
    assert_eq!(replaced, None);
    assert_eq!(
        c.notification_channel(CHANNEL)
            .unwrap()
            .unwrap()
            .reference
            .as_deref(),
        Some("channel-one")
    );
    assert_eq!(
        refused(owner(&mut c, |a| a.put_channel(
            &id_of(CHANNEL),
            Condition::Match(2),
            ChannelWrite {
                name: "Renamed",
                channel_type: ChannelType::Ntfy,
                settings: None,
                same_email_login_as: None,
            },
        ))),
        "invalid_value"
    );
    // New settings replace the file, whose old reference goes back to the caller for removal.
    let (_, replaced) = owner(&mut c, |a| {
        put_webhook(a, CHANNEL, Condition::Match(2), "channel-two")
    })
    .unwrap();
    assert_eq!(replaced.as_deref(), Some("channel-one"));
    // A create needs settings.
    assert_eq!(
        refused(owner(&mut c, |a| a.put_channel(
            &id_of(RULE),
            Condition::Create,
            ChannelWrite {
                name: "New",
                channel_type: ChannelType::Webhook,
                settings: None,
                same_email_login_as: None,
            },
        ))),
        "invalid_value"
    );
    // The secret file's reference counts as referenced, so the sweep at start keeps it.
    assert!(c.secret_references().unwrap().contains("channel-two"));
}

#[test]
fn channel_settings_are_checked_for_their_type() {
    let ntfy = ChannelSettings {
        server: Some("https://ntfy.example.test/base/".to_owned().into()),
        topic: Some("phones_1".to_owned().into()),
        token: Some("tk_secret".to_owned().into()),
        ..Default::default()
    };
    assert_eq!(
        channel_view(ChannelType::Ntfy, &ntfy).unwrap(),
        ChannelView {
            header_names: vec![],
            signing_secret_set: false,
            token_set: true,
            email: None,
            mqtt: None,
        }
    );
    let pushover = ChannelSettings {
        application_token: Some("app_secret_123".to_owned().into()),
        user_key: Some("user_secret_456".to_owned().into()),
        device: Some("iphone_1".to_owned().into()),
        priority: Some(1),
        ..Default::default()
    };
    assert_eq!(
        channel_view(ChannelType::Pushover, &pushover).unwrap(),
        ChannelView {
            header_names: vec![],
            signing_secret_set: false,
            token_set: false,
            email: None,
            mqtt: None,
        }
    );
    assert_eq!(
        channel_view(
            ChannelType::Pushover,
            &ChannelSettings {
                device: None,
                priority: None,
                ..pushover.clone()
            },
        )
        .unwrap(),
        ChannelView {
            header_names: vec![],
            signing_secret_set: false,
            token_set: false,
            email: None,
            mqtt: None,
        }
    );
    let cases: Vec<(&str, ChannelType, ChannelSettings)> = vec![
        (
            "webhook without url",
            ChannelType::Webhook,
            ChannelSettings::default(),
        ),
        (
            "ntfy field on a webhook",
            ChannelType::Webhook,
            ChannelSettings {
                topic: Some("t".to_owned().into()),
                ..webhook()
            },
        ),
        (
            "pushover field on a webhook",
            ChannelType::Webhook,
            ChannelSettings {
                application_token: Some("a".to_owned().into()),
                ..webhook()
            },
        ),
        (
            "webhook field on ntfy",
            ChannelType::Ntfy,
            ChannelSettings {
                signing_secret: Some("s".to_owned().into()),
                ..ntfy.clone()
            },
        ),
        (
            "pushover field on ntfy",
            ChannelType::Ntfy,
            ChannelSettings {
                user_key: Some("u".to_owned().into()),
                ..ntfy.clone()
            },
        ),
        (
            "webhook field on pushover",
            ChannelType::Pushover,
            ChannelSettings {
                url: Some("https://hooks.example.test/".to_owned().into()),
                ..pushover.clone()
            },
        ),
        (
            "ntfy field on pushover",
            ChannelType::Pushover,
            ChannelSettings {
                topic: Some("t".to_owned().into()),
                ..pushover.clone()
            },
        ),
        (
            "pushover without application token",
            ChannelType::Pushover,
            ChannelSettings {
                application_token: None,
                ..pushover.clone()
            },
        ),
        (
            "pushover without user key",
            ChannelType::Pushover,
            ChannelSettings {
                user_key: None,
                ..pushover.clone()
            },
        ),
        (
            "pushover empty application token",
            ChannelType::Pushover,
            ChannelSettings {
                application_token: Some(String::new().into()),
                ..pushover.clone()
            },
        ),
        (
            "pushover credential with tab",
            ChannelType::Pushover,
            ChannelSettings {
                user_key: Some("a\tb".to_owned().into()),
                ..pushover.clone()
            },
        ),
        (
            "pushover bad device",
            ChannelType::Pushover,
            ChannelSettings {
                device: Some("bad device".to_owned().into()),
                ..pushover.clone()
            },
        ),
        (
            "pushover long device",
            ChannelType::Pushover,
            ChannelSettings {
                device: Some("d".repeat(26).into()),
                ..pushover.clone()
            },
        ),
        (
            "pushover priority too low",
            ChannelType::Pushover,
            ChannelSettings {
                priority: Some(-3),
                ..pushover.clone()
            },
        ),
        (
            "pushover priority too high",
            ChannelType::Pushover,
            ChannelSettings {
                priority: Some(3),
                ..pushover.clone()
            },
        ),
        (
            "user in url",
            ChannelType::Webhook,
            ChannelSettings {
                url: Some("https://u:p@hooks.example.test/".to_owned().into()),
                ..Default::default()
            },
        ),
        (
            "ftp url",
            ChannelType::Webhook,
            ChannelSettings {
                url: Some("ftp://hooks.example.test/".to_owned().into()),
                ..Default::default()
            },
        ),
        (
            "not a url",
            ChannelType::Webhook,
            ChannelSettings {
                url: Some("hooks".to_owned().into()),
                ..Default::default()
            },
        ),
        (
            "reserved header",
            ChannelType::Webhook,
            ChannelSettings {
                headers: Some(vec![ChannelHeader {
                    name: "Content-Type".into(),
                    value: "x".to_owned().into(),
                }]),
                ..webhook()
            },
        ),
        (
            "repeated header",
            ChannelType::Webhook,
            ChannelSettings {
                headers: Some(vec![
                    ChannelHeader {
                        name: "X-A".into(),
                        value: "1".to_owned().into(),
                    },
                    ChannelHeader {
                        name: "x-a".into(),
                        value: "2".to_owned().into(),
                    },
                ]),
                ..webhook()
            },
        ),
        (
            "header value with a line break",
            ChannelType::Webhook,
            ChannelSettings {
                headers: Some(vec![ChannelHeader {
                    name: "X-A".into(),
                    value: "a\r\nb".to_owned().into(),
                }]),
                ..webhook()
            },
        ),
        (
            "empty signing secret",
            ChannelType::Webhook,
            ChannelSettings {
                signing_secret: Some(String::new().into()),
                ..webhook()
            },
        ),
        (
            "bad topic",
            ChannelType::Ntfy,
            ChannelSettings {
                topic: Some("a/b".to_owned().into()),
                ..ntfy.clone()
            },
        ),
        (
            "long topic",
            ChannelType::Ntfy,
            ChannelSettings {
                topic: Some("a".repeat(65).into()),
                ..ntfy.clone()
            },
        ),
        (
            "no server",
            ChannelType::Ntfy,
            ChannelSettings {
                server: None,
                ..ntfy.clone()
            },
        ),
        (
            "empty token",
            ChannelType::Ntfy,
            ChannelSettings {
                token: Some(String::new().into()),
                ..ntfy.clone()
            },
        ),
    ];
    for (what, channel_type, settings) in cases {
        assert_eq!(
            refused(channel_view(channel_type, &settings)),
            "invalid_value",
            "{what}"
        );
    }
}

#[test]
fn rule_channels_must_be_distinct_live_channels_and_each_blocks_removal() {
    let (_dir, mut c) = setup();
    owner(&mut c, |a| {
        put_webhook(a, CHANNEL_TWO, Condition::Create, "channel-two")
    })
    .unwrap();
    let mut value = serde_json::to_value(rule()).unwrap();
    value["enabled"] = json!(false);
    value["name"] = json!("Gate at night");
    let parse = |ids| {
        let mut value = value.clone();
        value["channel_ids"] = ids;
        serde_json::from_value(value).unwrap()
    };
    for ids in [json!([]), json!([CHANNEL, CHANNEL]), json!([CHANNEL, RULE])] {
        assert_eq!(
            refused(put_rule(&mut c, RULE, Condition::Create, parse(ids))),
            "invalid_value"
        );
    }
    let both = json!([CHANNEL, CHANNEL_TWO]);
    let saved = put_rule(&mut c, RULE, Condition::Create, parse(both.clone())).unwrap();
    assert_eq!(saved.value["channel_ids"], both);
    for channel in [CHANNEL, CHANNEL_TWO] {
        assert_eq!(
            refused(owner(&mut c, |a| a
                .delete_channel(&id_of(channel), Condition::Match(1)))),
            "in_use"
        );
    }
    put_rule(&mut c, RULE, Condition::Match(1), parse(json!([CHANNEL]))).unwrap();
    owner(&mut c, |a| {
        a.delete_channel(&id_of(CHANNEL_TWO), Condition::Match(1))
    })
    .unwrap();
    assert_eq!(
        refused(put_rule(&mut c, RULE, Condition::Match(2), parse(both))),
        "invalid_value"
    );
    assert_eq!(
        c.notification_rules().unwrap()[0].1,
        parse(json!([CHANNEL]))
    );
}

#[test]
fn a_channel_a_rule_sends_to_cannot_be_deleted_and_rules_need_a_live_channel() {
    let (_dir, mut c) = setup();
    put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    assert_eq!(
        refused(owner(&mut c, |a| a
            .delete_channel(&id_of(CHANNEL), Condition::Match(1)))),
        "in_use"
    );
    owner(&mut c, |a| a.delete_rule(&id_of(RULE), Condition::Match(1))).unwrap();
    let (deleted, reference) = owner(&mut c, |a| {
        a.delete_channel(&id_of(CHANNEL), Condition::Match(1))
    })
    .unwrap();
    assert_eq!(u64::from(deleted.version), 2);
    assert_eq!(reference.as_deref(), Some("channel-one"));
    assert!(c.notification_channel(CHANNEL).unwrap().is_none());
    assert!(!c.secret_references().unwrap().contains("channel-one"));
    assert_eq!(
        refused(put_rule(
            &mut c,
            "00000000-0000-4000-8000-000000000a03",
            Condition::Create,
            rule()
        )),
        "invalid_value"
    );
}

fn bootstrap_admin(c: &mut Control) -> IssuedToken {
    let (code, _) = owner(c, |a| a.bootstrap()).unwrap();
    let key = id().unwrap();
    c.redeem(
        Redeem {
            code,
            name: "Admin".into(),
            delivery: Delivery::Bearer,
        },
        Receipt {
            key: &key,
            method: "POST",
            target: "/v0/pairings/redeem",
            content_type: "application/json",
            body: b"x",
        },
        "local",
    )
    .unwrap()
    .response
}

fn bearer(t: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: t.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

#[test]
fn only_admins_see_rules_channels_and_deliveries_in_reads_and_the_mirror() {
    let (_dir, mut c) = setup();
    put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let user_id = admin.item.value.user_id.clone();
    let key = id().unwrap();
    let viewer = c
        .authorized(bearer(&admin), "local", |a| {
            a.key(
                IssueKey {
                    user_id,
                    name: "Viewer".into(),
                    expires_us: None,
                    grants: vec![PutGrant {
                        camera_id: id_of(CAMERA),
                        live: true,
                        playback: true,
                        sound: false,
                        talk: false,
                    }],
                },
                Receipt {
                    key: &key,
                    method: "POST",
                    target: "/v0/keys",
                    content_type: "application/json",
                    body: b"y",
                },
            )
        })
        .unwrap();
    let kinds = |c: &mut Control, cred: Credential<'_>| -> Vec<String> {
        c.read(cred, "local", |a| a.snapshot(200, None))
            .unwrap()
            .items
            .into_iter()
            .map(|e| {
                serde_json::to_value(e.resource).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    let admin_kinds = kinds(&mut c, bearer(&admin));
    assert!(
        admin_kinds.contains(&"notification_rule".to_owned()),
        "{admin_kinds:?}"
    );
    assert!(
        admin_kinds.contains(&"notification_channel".to_owned()),
        "{admin_kinds:?}"
    );
    let viewer_kinds = kinds(&mut c, bearer(&viewer));
    assert!(
        !viewer_kinds.iter().any(|k| k.starts_with("notification")),
        "{viewer_kinds:?}"
    );
    for read in [
        c.read(bearer(&viewer), "local", |a| {
            a.resource(ResourceKind::NotificationRule, &id_of(RULE))
                .map(|_| ())
        }),
        c.read(bearer(&viewer), "local", |a| {
            a.resources(ResourceKind::NotificationChannel, 50, None)
                .map(|_| ())
        }),
        c.read(bearer(&viewer), "local", |a| {
            a.deliveries(
                &DeliveriesQuery {
                    channel_id: None,
                    rule_id: None,
                    limit: None,
                },
                0,
            )
            .map(|_| ())
        }),
        c.authorized(bearer(&viewer), "local", |a| {
            a.put_rule(&id_of(RULE), Condition::Match(1), rule())
                .map(|_| ())
        }),
    ] {
        assert_eq!(refused(read), "forbidden");
    }
    // Every journal entry about channels holds only what the item shows.
    let journal: Vec<String> =
        c.db.prepare("SELECT changes FROM control_journal")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
    assert!(journal.iter().any(|j| j.contains("notification_channel")));
    assert!(
        !journal.iter().any(|j| j.contains("secret-")),
        "{journal:?}"
    );
}

fn queue(
    c: &Control,
    rule: &str,
    channel: &str,
    created_us: i64,
    image: Option<&QueuedImage>,
) -> i64 {
    c.queue_delivery(&NewDelivery {
        rule_id: rule,
        channel_id: channel,
        incident_id: "00000000-0000-4000-8000-000000000b01",
        phase: "start",
        created_us,
        notification: "{\"title\":\"t\"}",
        image,
    })
    .map(|admitted| match admitted {
        Admission::Queued(seq) => seq,
        Admission::Refused(reason) => panic!("refused: {reason}"),
    })
    .unwrap()
}

fn list(c: &mut Control, query: DeliveriesQuery) -> Result<sw_api::NotificationDeliveries> {
    list_at(c, query, 1_000)
}

fn list_at(
    c: &mut Control,
    query: DeliveriesQuery,
    now_us: i64,
) -> Result<sw_api::NotificationDeliveries> {
    owner(c, |a| a.deliveries(&query, now_us))
}

#[test]
fn the_queue_keeps_each_channels_order_and_records_every_outcome() {
    let (_dir, mut c) = setup();
    owner(&mut c, |a| {
        put_webhook(
            a,
            "00000000-0000-4000-8000-0000000000e2",
            Condition::Create,
            "channel-two",
        )
    })
    .unwrap();
    let image = QueuedImage {
        bytes: vec![1, 2, 3],
        media_type: "image/jpeg".into(),
        width: 320,
        height: 180,
    };
    let first = queue(&c, RULE, CHANNEL, 10, Some(&image));
    let other = queue(&c, RULE, "00000000-0000-4000-8000-0000000000e2", 11, None);
    let second = queue(&c, RULE, CHANNEL, 12, None);
    assert_eq!(
        c.pending_delivery_channels().unwrap(),
        vec![
            CHANNEL.to_owned(),
            "00000000-0000-4000-8000-0000000000e2".to_owned()
        ]
    );
    let next = c.next_delivery(CHANNEL).unwrap().unwrap();
    assert_eq!(
        (next.sequence, next.attempts, next.next_at_us),
        (first, 0, 10)
    );
    assert_eq!(next.image, Some(image));
    // A retry that drops the picture keeps it first in its channel's order, without its bytes.
    c.record_delivery(
        first,
        1,
        20,
        &Outcome::Retry {
            at_us: 30,
            status: Some(413),
            error: "too_large".into(),
            drop_image: true,
        },
        None,
    )
    .unwrap();
    let next = c.next_delivery(CHANNEL).unwrap().unwrap();
    assert_eq!(
        (next.sequence, next.attempts, next.next_at_us, next.image),
        (first, 1, 30, None)
    );
    assert!(next.picture_dropped);
    c.record_delivery(
        first,
        2,
        31,
        &Outcome::Delivered {
            status: 200,
            picture: "dropped",
        },
        None,
    )
    .unwrap();
    assert_eq!(c.next_delivery(CHANNEL).unwrap().unwrap().sequence, second);
    c.record_delivery(
        second,
        1,
        40,
        &Outcome::Failed {
            status: Some(401),
            error: "auth".into(),
        },
        None,
    )
    .unwrap();
    assert!(c.next_delivery(CHANNEL).unwrap().is_none());
    let all = list(
        &mut c,
        DeliveriesQuery {
            channel_id: None,
            rule_id: None,
            limit: None,
        },
    )
    .unwrap()
    .items;
    assert_eq!(
        all.iter()
            .map(|d| i64::try_from(u64::from(d.sequence)).unwrap())
            .collect::<Vec<_>>(),
        vec![second, other, first]
    );
    assert_eq!(all[0].state, DeliveryState::Failed);
    assert_eq!(
        (all[0].status, all[0].error.as_deref(), all[0].attempts),
        (Some(401), Some("auth"), 1)
    );
    assert_eq!(all[1].state, DeliveryState::Pending);
    assert_eq!(all[1].picture, "none");
    assert_eq!(all[2].state, DeliveryState::Delivered);
    assert_eq!(
        (
            all[2].picture.as_str(),
            all[2].error.as_deref(),
            all[2].next_attempt_us
        ),
        ("dropped", None, None)
    );
    let one = list(
        &mut c,
        DeliveriesQuery {
            channel_id: Some(id_of(CHANNEL)),
            rule_id: Some(id_of(RULE)),
            limit: Some(1),
        },
    )
    .unwrap()
    .items;
    assert_eq!(one.len(), 1);
    assert_eq!(i64::try_from(u64::from(one[0].sequence)).unwrap(), second);
    for limit in [0, 501] {
        assert_eq!(
            refused(list(
                &mut c,
                DeliveriesQuery {
                    channel_id: None,
                    rule_id: None,
                    limit: Some(limit)
                }
            )),
            "invalid_value"
        );
    }
}

#[test]
fn the_record_is_bounded() {
    let (_dir, mut c) = setup();
    // MAX_FINISHED finished deliveries are kept; one more finished pushes the oldest out.
    for n in 0..MAX_FINISHED {
        let seq = queue(&c, RULE, CHANNEL, n, None);
        // Starts whose End is decided (as if it came), so the count alone governs them.
        c.release_open_starts().unwrap();
        c.record_delivery(
            seq,
            1,
            100,
            &Outcome::Delivered {
                status: 200,
                picture: "none",
            },
            None,
        )
        .unwrap();
    }
    let extra = queue(&c, RULE, CHANNEL, 200, None);
    c.release_open_starts().unwrap();
    c.record_delivery(
        extra,
        1,
        200,
        &Outcome::Delivered {
            status: 200,
            picture: "none",
        },
        None,
    )
    .unwrap();
    let kept: i64 =
        c.db.query_row("SELECT count(*) FROM control_deliveries", [], |r| r.get(0))
            .unwrap();
    assert_eq!(kept, MAX_FINISHED);
    let oldest: i64 =
        c.db.query_row("SELECT min(seq) FROM control_deliveries", [], |r| r.get(0))
            .unwrap();
    assert_eq!(oldest, 2);
    // Seven days later, a new finish removes everything older than a week.
    let late = queue(&c, RULE, CHANNEL, 300, None);
    c.release_open_starts().unwrap();
    c.record_delivery(
        late,
        1,
        100 + FINISHED_KEPT_US + 1,
        &Outcome::Failed {
            status: None,
            error: "connect".into(),
        },
        None,
    )
    .unwrap();
    let kept: i64 =
        c.db.query_row("SELECT count(*) FROM control_deliveries", [], |r| r.get(0))
            .unwrap();
    assert_eq!(kept, 2, "the finish at 200 and the late one");
}

/// A finished delivery older than seven days is never listed, and a prune removes it; a pending one stays.
#[test]
fn a_week_old_finished_delivery_is_neither_listed_nor_kept() {
    let (_dir, mut c) = setup();
    let old = queue(&c, RULE, CHANNEL, 10, None);
    // A Start whose End is decided (as if it came), so its age alone governs it.
    c.release_open_starts().unwrap();
    c.record_delivery(
        old,
        1,
        100,
        &Outcome::Delivered {
            status: 200,
            picture: "none",
        },
        None,
    )
    .unwrap();
    let waiting = queue(&c, RULE, CHANNEL, 20, None);
    let all = DeliveriesQuery {
        channel_id: None,
        rule_id: None,
        limit: None,
    };
    let listed = |c: &mut Control, now| {
        list_at(c, all.clone(), now)
            .unwrap()
            .items
            .iter()
            .map(|d| i64::try_from(u64::from(d.sequence)).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(&mut c, 100 + FINISHED_KEPT_US), vec![waiting, old]);
    assert_eq!(listed(&mut c, 100 + FINISHED_KEPT_US + 1), vec![waiting]);
    assert_eq!(c.prune_deliveries(100 + FINISHED_KEPT_US).unwrap(), 0);
    assert_eq!(c.prune_deliveries(100 + FINISHED_KEPT_US + 1).unwrap(), 1);
    assert_eq!(listed(&mut c, 0), vec![waiting]);
}

/// A camera login and a channel may share an ID (each is keyed by its kind): neither's write, replace or delete
/// touches the other's settings reference.
#[test]
fn a_login_and_a_channel_with_the_same_id_keep_their_own_files() {
    const SHARED: &str = "00000000-0000-4000-8000-0000000000aa";
    for login_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Control::open(dir.path()).unwrap();
        let login = |a: &mut Authorized<'_>, condition, reference: &str| {
            a.put_credential(
                &id_of(SHARED),
                condition,
                "Login",
                "admin",
                Some(reference),
                None,
            )
        };
        let refs = |c: &mut Control| {
            let login = owner(c, |a| a.credential_secret(&id_of(SHARED)))
                .unwrap()
                .and_then(|s| s.reference);
            let channel = c
                .notification_channel(SHARED)
                .unwrap()
                .and_then(|s| s.reference);
            (login, channel)
        };
        owner(&mut c, |a| {
            if login_first {
                login(a, Condition::Create, "login-one")?;
                put_webhook(a, SHARED, Condition::Create, "channel-one")?;
            } else {
                put_webhook(a, SHARED, Condition::Create, "channel-one")?;
                login(a, Condition::Create, "login-one")?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            refs(&mut c),
            (Some("login-one".into()), Some("channel-one".into()))
        );
        // Replacing one returns only its own old reference.
        let (_, replaced) = owner(&mut c, |a| login(a, Condition::Match(1), "login-two")).unwrap();
        assert_eq!(replaced.as_deref(), Some("login-one"));
        let (_, replaced) = owner(&mut c, |a| {
            put_webhook(a, SHARED, Condition::Match(1), "channel-two")
        })
        .unwrap();
        assert_eq!(replaced.as_deref(), Some("channel-one"));
        assert_eq!(
            refs(&mut c),
            (Some("login-two".into()), Some("channel-two".into()))
        );
        // Deleting one leaves the other.
        if login_first {
            let (_, gone) = owner(&mut c, |a| {
                a.delete_credential(&id_of(SHARED), Condition::Match(2))
            })
            .unwrap();
            assert_eq!(gone.as_deref(), Some("login-two"));
            assert_eq!(refs(&mut c), (None, Some("channel-two".into())));
        } else {
            let (_, gone) = owner(&mut c, |a| {
                a.delete_channel(&id_of(SHARED), Condition::Match(2))
            })
            .unwrap();
            assert_eq!(gone.as_deref(), Some("channel-two"));
            assert_eq!(refs(&mut c), (Some("login-two".into()), None));
        }
        let all = c.secret_references().unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
    }
}

/// Settings that change the receiver cancel its waiting deliveries as `receiver_changed`; the same settings again (as
/// the caller found them in the stored file) or a rename keep them; removing the channel cancels them as
/// `channel_removed`.
#[test]
fn a_receiver_change_cancels_waiting_deliveries() {
    let (_dir, mut c) = setup();
    let pending = |c: &mut Control| {
        list(
            c,
            DeliveriesQuery {
                channel_id: None,
                rule_id: None,
                limit: None,
            },
        )
        .unwrap()
        .items
        .iter()
        .filter(|d| d.state == DeliveryState::Pending)
        .count()
    };
    let generation = |c: &Control| c.notification_channel(CHANNEL).unwrap().unwrap().generation;
    queue(&c, RULE, CHANNEL, 10, None);
    let first = generation(&c);
    // Same settings, found identical to the stored file.
    let view = channel_view(ChannelType::Webhook, &webhook()).unwrap();
    owner(&mut c, |a| {
        a.put_channel(
            &id_of(CHANNEL),
            Condition::Match(1),
            ChannelWrite {
                name: "Hooks",
                channel_type: ChannelType::Webhook,
                settings: Some(("channel-one", view.clone())),
                same_email_login_as: None,
            },
        )
    })
    .unwrap();
    assert_eq!((pending(&mut c), generation(&c)), (1, first));
    // A rename.
    owner(&mut c, |a| {
        a.put_channel(
            &id_of(CHANNEL),
            Condition::Match(2),
            ChannelWrite {
                name: "Renamed",
                channel_type: ChannelType::Webhook,
                settings: None,
                same_email_login_as: None,
            },
        )
    })
    .unwrap();
    assert_eq!((pending(&mut c), generation(&c)), (1, first));
    // New settings: cancelled, and new work is queued for the new generation.
    owner(&mut c, |a| {
        put_webhook(a, CHANNEL, Condition::Match(3), "channel-new")
    })
    .unwrap();
    assert_eq!(pending(&mut c), 0);
    assert_eq!(generation(&c), first + 1);
    let all = list(
        &mut c,
        DeliveriesQuery {
            channel_id: None,
            rule_id: None,
            limit: None,
        },
    )
    .unwrap()
    .items;
    assert_eq!(all[0].error.as_deref(), Some("receiver_changed"));
    queue(&c, RULE, CHANNEL, 20, None);
    assert_eq!(
        c.next_delivery(CHANNEL).unwrap().unwrap().generation,
        first + 1
    );
    // Removal cancels too.
    owner(&mut c, |a| {
        a.delete_channel(&id_of(CHANNEL), Condition::Match(4))
    })
    .unwrap();
    let all = list(
        &mut c,
        DeliveriesQuery {
            channel_id: None,
            rule_id: None,
            limit: None,
        },
    )
    .unwrap()
    .items;
    assert_eq!(all[0].error.as_deref(), Some("channel_removed"));
    assert_eq!(pending(&mut c), 0);
}

/// One channel can hold at most MAX_CHANNEL_PENDING waiting deliveries: past that it refuses new work for itself
/// (recorded once per incident as `queue_full`), and other channels still get in.
#[test]
fn a_full_channel_leaves_room_for_the_others() {
    let (_dir, mut c) = setup();
    let others: Vec<String> = (2..=6)
        .map(|n| format!("00000000-0000-4000-8000-0000000000e{n}"))
        .collect();
    owner(&mut c, |a| {
        for (n, other) in others.iter().enumerate() {
            put_webhook(a, other, Condition::Create, &format!("channel-{n}"))?;
        }
        Ok(())
    })
    .unwrap();
    let offer = |c: &Control, channel: &str, incident: &str, phase: &str| {
        c.queue_delivery(&NewDelivery {
            rule_id: RULE,
            channel_id: channel,
            incident_id: incident,
            phase,
            created_us: 1,
            notification: "{}",
            image: None,
        })
        .unwrap()
    };
    let incident = |n: usize| format!("00000000-0000-4000-8000-{n:012}");
    for n in 0..200 {
        assert!(matches!(
            offer(&c, CHANNEL, &incident(n), "start"),
            Admission::Queued(_)
        ));
    }
    assert_eq!(
        offer(&c, CHANNEL, &incident(500), "start"),
        Admission::Refused("queue_full")
    );
    // Its End is not recorded a second time.
    assert_eq!(
        offer(&c, CHANNEL, &incident(500), "end"),
        Admission::Refused("queue_full")
    );
    let refused = list(
        &mut c,
        DeliveriesQuery {
            channel_id: Some(id_of(CHANNEL)),
            rule_id: None,
            limit: Some(500),
        },
    )
    .unwrap()
    .items
    .into_iter()
    .filter(|d| d.state == DeliveryState::Failed)
    .collect::<Vec<_>>();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].error.as_deref(), Some("queue_full"));
    // Four channels hold 800 deliveries, and a retrying channel holds another 199.
    for (k, other) in others.iter().take(4).enumerate() {
        let slots = if k == 3 { 199 } else { 200 };
        for n in 0..slots {
            assert!(matches!(
                offer(&c, other, &incident(1_000 * (k + 1) + n), "start"),
                Admission::Queued(_)
            ));
        }
    }
    let retry = c.next_delivery(&others[3]).unwrap().unwrap();
    c.record_delivery(
        retry.sequence,
        1,
        1,
        &Outcome::Retry {
            at_us: 2,
            status: Some(503),
            error: "status".into(),
            drop_image: false,
        },
        None,
    )
    .unwrap();
    assert_eq!(count(&c, "state='pending'"), 999);

    // The retrying channel takes its last slot, and the healthy channel still gets the same event.
    let next = incident(9_999);
    let deliveries = [&others[3], &others[4]].map(|channel| NewDelivery {
        rule_id: RULE,
        channel_id: channel,
        incident_id: &next,
        phase: "start",
        created_us: 1,
        notification: "{}",
        image: None,
    });
    let admitted = c.queue_rule_deliveries(&deliveries).unwrap();
    assert!(
        matches!(
            admitted.as_slice(),
            [Admission::Queued(_), Admission::Queued(_)]
        ),
        "{admitted:?}"
    );
    assert_eq!(count(&c, "state='pending'"), 1_001);
}

/// Queues and delivers one notification of `incident` (`k`) in `phase`; returns its sequence.
fn deliver(c: &mut Control, k: u32, phase: &str, at: i64) -> i64 {
    deliver_as(c, RULE, CHANNEL, k, phase, at)
}

/// [`deliver`] for `rule` through `channel`.
fn deliver_as(c: &mut Control, rule: &str, channel: &str, k: u32, phase: &str, at: i64) -> i64 {
    let incident = format!("00000000-0000-4000-8000-{k:012x}");
    let seq = match c
        .queue_delivery(&NewDelivery {
            rule_id: rule,
            channel_id: channel,
            incident_id: &incident,
            phase,
            created_us: at,
            notification: "{\"title\":\"t\"}",
            image: None,
        })
        .unwrap()
    {
        Admission::Queued(seq) => seq,
        Admission::Refused(reason) => panic!("{phase} of {k} refused: {reason}"),
    };
    c.record_delivery(
        seq,
        1,
        at,
        &Outcome::Delivered {
            status: 200,
            picture: "none",
        },
        None,
    )
    .unwrap();
    seq
}

/// A Start is delivered, 1,000 newer deliveries finish, then the incident ends. The Start is
/// still there, so the End is queued behind it; once the End is decided the Start may go.
#[test]
fn a_start_is_kept_until_its_end_is_decided() {
    let (_dir, mut c) = setup();
    let start = deliver(&mut c, 1, "start", 10);
    for k in 2..=501 {
        deliver(&mut c, k, "start", 20);
        deliver(&mut c, k, "end", 20);
    }
    let finished = |c: &Control| -> i64 {
        c.db.query_row(
            "SELECT count(*) FROM control_deliveries WHERE state<>'pending'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let kept = |c: &Control, seq: i64| -> bool {
        c.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_deliveries WHERE seq=?)",
            [seq],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert!(kept(&c, start), "the open incident's Start was pruned");
    assert_eq!(
        finished(&c),
        MAX_FINISHED + 1,
        "the record plus the open Start"
    );
    // The End follows its Start, and once it is decided the Start goes at the next prune.
    let end = deliver(&mut c, 1, "end", 30);
    assert!(kept(&c, end));
    c.prune_deliveries(30).unwrap();
    assert!(!kept(&c, start));
    assert_eq!(finished(&c), MAX_FINISHED);

    // A Start from before a restart, whose End never comes, is let go when the delivery service starts: the server's
    // `the_record_is_pruned_at_the_start_and_then_on_a_timer` checks that through the start itself.
}

/// Offers one notification of incident `k` in `phase` for `rule`.
fn offer(c: &Control, rule: &str, k: u32, phase: &str, at: i64) -> Admission {
    let incident = format!("00000000-0000-4000-8000-{k:012x}");
    c.queue_delivery(&NewDelivery {
        rule_id: rule,
        channel_id: CHANNEL,
        incident_id: &incident,
        phase,
        created_us: at,
        notification: "{\"title\":\"t\"}",
        image: None,
    })
    .unwrap()
}

fn count(c: &Control, filter: &str) -> i64 {
    c.db.query_row(
        &format!("SELECT count(*) FROM control_deliveries WHERE {filter}"),
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// Refusals and cancellations finish rows too, and each keeps the record to its count.
#[test]
fn every_path_that_finishes_a_delivery_keeps_the_record_to_its_count() {
    let (_dir, mut c) = setup();
    let t = crate::now_us().unwrap();
    for k in 1..=MAX_FINISHED as u32 {
        deliver(&mut c, k, "start", t);
    }
    c.release_open_starts().unwrap();
    assert_eq!(count(&c, "state<>'pending'"), MAX_FINISHED);
    // The channel's share of the queue fills; then each new incident is refused, its Start recorded as queue_full.
    for k in 0..MAX_CHANNEL_PENDING as u32 {
        assert!(matches!(
            offer(&c, RULE, 5_000 + k, "start", t),
            Admission::Queued(_)
        ));
    }
    for k in 0..50 {
        assert_eq!(
            offer(&c, RULE, 9_000 + k, "start", t),
            Admission::Refused("queue_full")
        );
        assert_eq!(
            offer(&c, RULE, 9_000 + k, "end", t),
            Admission::Refused("queue_full")
        );
    }
    assert_eq!(
        count(&c, "state<>'pending'"),
        MAX_FINISHED,
        "after refusals"
    );
    // A new receiver cancels the 200 waiting (their Ends will not come, as after a restart).
    c.release_open_starts().unwrap();
    owner(&mut c, |a| {
        put_webhook(a, CHANNEL, Condition::Match(1), "channel-other")
    })
    .unwrap();
    assert_eq!(count(&c, "state='pending'"), 0);
    assert_eq!(
        count(&c, "state<>'pending'"),
        MAX_FINISHED,
        "after cancellations"
    );
}

/// A full channel refuses an incident once: one queue_full record for the channel and incident, however many rules
/// matched it, and their Ends are refused without another record.
#[test]
fn a_full_channel_records_queue_full_once_per_incident() {
    let (_dir, mut c) = setup();
    put_rule(&mut c, RULE_TWO, Condition::Create, rule()).unwrap();
    let t = crate::now_us().unwrap();
    for k in 0..MAX_CHANNEL_PENDING as u32 {
        assert!(matches!(
            offer(&c, RULE, 5_000 + k, "start", t),
            Admission::Queued(_)
        ));
    }
    for rule in [RULE, RULE_TWO] {
        assert_eq!(
            offer(&c, rule, 9_000, "start", t),
            Admission::Refused("queue_full")
        );
    }
    assert_eq!(count(&c, "error='queue_full'"), 1);
    for rule in [RULE, RULE_TWO] {
        assert_eq!(
            offer(&c, rule, 9_000, "end", t),
            Admission::Refused("queue_full")
        );
    }
    assert_eq!(count(&c, "error='queue_full'"), 1);
    assert_eq!(count(&c, "error='start_not_delivered'"), 0);
}

#[test]
fn a_channel_added_before_the_end_does_not_inherit_another_rules_refusal() {
    let (_dir, mut c) = setup();
    owner(&mut c, |a| {
        put_webhook(a, CHANNEL_TWO, Condition::Create, "channel-two")
    })
    .unwrap();
    put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    let mut edited = rule();
    edited.channel_ids = vec![id_of(CHANNEL_TWO)];
    put_rule(&mut c, RULE_TWO, Condition::Create, edited.clone()).unwrap();

    let t = crate::now_us().unwrap();
    for k in 0..MAX_CHANNEL_PENDING as u32 {
        assert!(matches!(
            offer(&c, RULE, 5_000 + k, "start", t),
            Admission::Queued(_)
        ));
    }
    assert_eq!(
        offer(&c, RULE, 9_000, "start", t),
        Admission::Refused("queue_full")
    );
    deliver_as(&mut c, RULE_TWO, CHANNEL_TWO, 9_000, "start", t);
    edited.channel_ids.push(id_of(CHANNEL));
    put_rule(&mut c, RULE_TWO, Condition::Match(1), edited).unwrap();

    let incident = format!("00000000-0000-4000-8000-{:012x}", 9_000);
    let deliveries = [CHANNEL_TWO, CHANNEL].map(|channel| NewDelivery {
        rule_id: RULE_TWO,
        channel_id: channel,
        incident_id: &incident,
        phase: "end",
        created_us: t,
        notification: "{}",
        image: None,
    });
    let admitted = c.queue_rule_deliveries(&deliveries).unwrap();
    assert!(
        matches!(
            admitted.as_slice(),
            [
                Admission::Queued(_),
                Admission::Refused("start_not_delivered")
            ]
        ),
        "{admitted:?}"
    );
    let history = list(
        &mut c,
        DeliveriesQuery {
            channel_id: Some(id_of(CHANNEL)),
            rule_id: Some(id_of(RULE_TWO)),
            limit: None,
        },
    )
    .unwrap();
    assert_eq!(history.items.len(), 1);
    let end = &history.items[0];
    assert_eq!(end.phase, "end");
    assert_eq!(end.error.as_deref(), Some("start_not_delivered"));
}

const RULE_TWO: &str = "00000000-0000-4000-8000-0000000000f2";
const RULE_THREE: &str = "00000000-0000-4000-8000-0000000000f3";
const CHANNEL_TWO: &str = "00000000-0000-4000-8000-0000000000e2";

/// A Start is delivered and its rule removed, so its End never comes (the matcher forgets the
/// rule's open incidents). The Start is let go at the removal, and 1,000 newer deliveries push it out. A Start whose
/// channel is given a new receiver is let go too: its End can no longer be sent.
#[test]
fn a_start_whose_end_can_no_longer_come_is_let_go() {
    let (_dir, mut c) = setup();
    put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    put_rule(&mut c, RULE_TWO, Condition::Create, rule()).unwrap();
    let t = crate::now_us().unwrap();
    let start = deliver(&mut c, 1, "start", t);
    owner(&mut c, |a| a.delete_rule(&id_of(RULE), Condition::Match(1))).unwrap();
    for k in 2..=MAX_FINISHED as u32 + 1 {
        deliver_as(&mut c, RULE_TWO, CHANNEL, k, "start", t);
        deliver_as(&mut c, RULE_TWO, CHANNEL, k, "end", t);
    }
    assert_eq!(
        count(&c, &format!("seq={start}")),
        0,
        "the removed rule's Start is kept"
    );
    assert_eq!(count(&c, "state<>'pending'"), MAX_FINISHED);

    // A new receiver: the Start's End would not be sent, so the Start is let go at once (as the newest row it stays,
    // and the oldest goes to keep the count).
    let held = deliver_as(&mut c, RULE_TWO, CHANNEL, 5_000, "start", t);
    assert_eq!(count(&c, "state<>'pending'"), MAX_FINISHED + 1);
    owner(&mut c, |a| {
        put_webhook(a, CHANNEL, Condition::Match(1), "channel-other")
    })
    .unwrap();
    let holds: i64 =
        c.db.query_row(
            "SELECT count(*) FROM control_delivery_holds WHERE seq=?",
            [held],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(holds, 0, "the Start of the old receiver is held");
    assert_eq!(count(&c, "state<>'pending'"), MAX_FINISHED);
}

/// One `queue_full` record covers both rules a full channel refused for an incident. It is kept
/// until both rules' Ends are decided, after 1,000 newer deliveries and when the rule it was recorded for is removed,
/// so neither End is recorded as `start_not_delivered`.
#[test]
fn a_shared_refusal_is_kept_until_every_end_it_covers_is_decided() {
    let (_dir, mut c) = setup();
    put_rule(&mut c, RULE, Condition::Create, rule()).unwrap();
    put_rule(&mut c, RULE_TWO, Condition::Create, rule()).unwrap();
    owner(&mut c, |a| {
        put_webhook(a, CHANNEL_TWO, Condition::Create, "channel-two")
    })
    .unwrap();
    let t = crate::now_us().unwrap();
    for k in 0..MAX_CHANNEL_PENDING as u32 {
        assert!(matches!(
            offer(&c, RULE, 5_000 + k, "start", t),
            Admission::Queued(_)
        ));
    }
    for k in [9_000, 9_001] {
        for rule in [RULE, RULE_TWO] {
            assert_eq!(
                offer(&c, rule, k, "start", t),
                Admission::Refused("queue_full")
            );
        }
    }
    assert_eq!(count(&c, "error='queue_full'"), 2);
    // 1,000 newer deliveries through another channel.
    for k in 20_000..20_000 + MAX_FINISHED as u32 {
        deliver_as(&mut c, RULE_THREE, CHANNEL_TWO, k, "start", t);
        deliver_as(&mut c, RULE_THREE, CHANNEL_TWO, k, "end", t);
    }
    // Both Ends of the first incident: the record stays until the second is decided, then goes.
    for rule in [RULE, RULE_TWO] {
        assert_eq!(
            offer(&c, rule, 9_000, "end", t),
            Admission::Refused("queue_full")
        );
    }
    assert_eq!(count(&c, "error='start_not_delivered'"), 0);
    assert_eq!(
        count(&c, "error='queue_full'"),
        1,
        "the first incident's record is let go"
    );
    // The rule the second incident's record was made for is removed; the record still covers the other rule's End.
    let recorded_for: String =
        c.db.query_row(
            "SELECT rule_id FROM control_deliveries WHERE error='queue_full'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let (gone, other) = if recorded_for == RULE {
        (RULE, RULE_TWO)
    } else {
        (RULE_TWO, RULE)
    };
    owner(&mut c, |a| a.delete_rule(&id_of(gone), Condition::Match(1))).unwrap();
    assert_eq!(count(&c, "error='queue_full'"), 1);
    assert_eq!(
        offer(&c, other, 9_001, "end", t),
        Admission::Refused("queue_full")
    );
    assert_eq!(count(&c, "error='start_not_delivered'"), 0);
    assert_eq!(count(&c, "error='queue_full'"), 0);
}

/// A rule that sends no End lets its own Starts go when the incident ends, and only those: a refusal another rule's End
/// still needs stays held.
#[test]
fn a_rule_without_an_end_lets_only_its_own_starts_go() {
    let (_dir, mut c) = setup();
    let t = crate::now_us().unwrap();
    let incident = format!("00000000-0000-4000-8000-{:012x}", 9_000);
    // An old Start, held past its age until the incident ends, and pruned with its hold.
    let old = t - FINISHED_KEPT_US - 1;
    deliver_as(&mut c, RULE_THREE, CHANNEL, 9_000, "start", old);
    c.prune_deliveries(t).unwrap();
    assert_eq!(count(&c, "state='delivered'"), 1);
    c.release_starts(RULE_THREE, &incident, t).unwrap();
    assert_eq!(count(&c, "state='delivered'"), 0);

    for k in 0..MAX_CHANNEL_PENDING as u32 {
        offer(&c, RULE, 5_000 + k, "start", t);
    }
    for rule in [RULE, RULE_TWO] {
        assert_eq!(
            offer(&c, rule, 9_000, "start", t),
            Admission::Refused("queue_full")
        );
    }
    let later = t + FINISHED_KEPT_US + 1;
    c.release_starts(RULE, &incident, later).unwrap();
    assert_eq!(count(&c, "error='queue_full'"), 1);
    assert_eq!(
        offer(&c, RULE_TWO, 9_000, "end", later),
        Admission::Refused("queue_full")
    );
    assert_eq!(count(&c, "error='queue_full'"), 0);
}

#[test]
fn email_receivers_use_write_only_settings_and_validate_each_method() {
    let smtp = serde_json::json!({
        "method": "smtp", "host": "127.0.0.1", "port": 465, "security": "tls",
        "account": "sender@example.invalid", "app_password": "fixture-password"
    });
    let service = |method: &str| {
        serde_json::json!({
            "method": method, "api_key": "fixture-key",
            "from": "sender@example.invalid", "to": "owner@example.invalid"
        })
    };
    let mut mailgun = service("mailgun");
    mailgun["domain"] = serde_json::json!("mg.example.invalid");
    mailgun["region"] = serde_json::json!("eu");

    for email in [
        smtp.clone(),
        service("resend"),
        service("postmark"),
        mailgun,
    ] {
        let put: sw_api::PutNotificationChannel = serde_json::from_value(serde_json::json!({
            "name": "Mail", "type": "email", "settings": {"email": email}
        }))
        .unwrap();
        let settings = put.settings.unwrap();
        let public = channel_view(put.channel_type, &settings).unwrap();
        assert!(public.header_names.is_empty());
        assert!(!public.token_set && !public.signing_secret_set);
        let debug = format!("{settings:?}");
        for value in [
            "fixture-password",
            "fixture-key",
            "example.invalid",
            "127.0.0.1",
        ] {
            assert!(!debug.contains(value));
        }
        assert!(channel_view(sw_api::ChannelType::Ntfy, &settings).is_err());
    }

    for (field, value) in [
        ("port", serde_json::json!(0)),
        ("host", serde_json::json!("smtp.example.invalid/path")),
        ("account", serde_json::json!("no-address")),
        ("to", serde_json::json!("no-address")),
        ("app_password", serde_json::json!("")),
    ] {
        let mut email = smtp.clone();
        email[field] = value;
        let put: sw_api::PutNotificationChannel = serde_json::from_value(serde_json::json!({
            "name": "Mail", "type": "email", "settings": {"email": email}
        }))
        .unwrap();
        assert!(
            channel_view(put.channel_type, &put.settings.unwrap()).is_err(),
            "{field}"
        );
    }

    let mut invalid_domain = service("mailgun");
    invalid_domain["domain"] = serde_json::json!("mg.example.invalid/other");
    invalid_domain["region"] = serde_json::json!("eu");
    let put: sw_api::PutNotificationChannel = serde_json::from_value(serde_json::json!({
        "name": "Mail", "type": "email", "settings": {"email": invalid_domain}
    }))
    .unwrap();
    assert!(channel_view(put.channel_type, &put.settings.unwrap()).is_err());
}

/// MQTT settings: what is shown of them, what is refused, and when an omitted password is the stored one.
#[test]
fn mqtt_settings_show_everything_but_the_password() {
    let settings = |mqtt: serde_json::Value| -> ChannelSettings {
        serde_json::from_value(serde_json::json!({ "mqtt": mqtt })).unwrap()
    };
    let full = serde_json::json!({
        "host": "broker.local", "port": 1883, "tls": false, "username": "cameras", "password": "fixture-password",
        "topic": "cameras/alerts", "picture_topic": "cameras/alerts/picture", "keep_picture": true
    });
    let view = channel_view(ChannelType::Mqtt, &settings(full.clone())).unwrap();
    assert_eq!(
        serde_json::to_value(view.mqtt.unwrap()).unwrap(),
        serde_json::json!({
            "host": "broker.local", "port": 1883, "tls": false, "username": "cameras", "password_set": true,
            "topic": "cameras/alerts", "picture_topic": "cameras/alerts/picture", "keep_picture": true
        })
    );
    assert!(channel_view(ChannelType::Webhook, &settings(full.clone())).is_err());
    let mut mixed = settings(full.clone());
    mixed.token = Some("t".to_owned().into());
    assert!(channel_view(ChannelType::Mqtt, &mixed).is_err());
    for (field, value) in [
        ("host", serde_json::json!("203.0.113.7")),
        ("host", serde_json::json!("mqtt://broker.local")),
        ("port", serde_json::json!(0)),
        ("username", serde_json::json!(null)),
        ("topic", serde_json::json!("cameras/#")),
        ("picture_topic", serde_json::json!("cameras/alerts")),
    ] {
        let mut mqtt = full.clone();
        mqtt[field] = value;
        assert!(
            channel_view(ChannelType::Mqtt, &settings(mqtt)).is_err(),
            "{field}"
        );
    }

    let old = settings(full.clone()).mqtt.unwrap();
    let keeps = |old: &sw_api::MqttSettings, field: &str, value: serde_json::Value| {
        let mut mqtt = full.clone();
        mqtt[field] = value;
        mqtt["password"] = serde_json::Value::Null;
        let mut new = settings(mqtt).mqtt.unwrap();
        keep_mqtt_password(&mut new, old);
        new.password.is_some()
    };
    assert!(keeps(&old, "topic", serde_json::json!("other")));
    assert!(keeps(&old, "tls", serde_json::json!(true)));
    assert!(!keeps(&old, "host", serde_json::json!("other.local")));
    assert!(!keeps(&old, "port", serde_json::json!(1884)));
    assert!(!keeps(&old, "username", serde_json::json!("other")));
    let mut encrypted = old.clone();
    encrypted.tls = true;
    assert!(!keeps(&encrypted, "tls", serde_json::json!(false)));
}
