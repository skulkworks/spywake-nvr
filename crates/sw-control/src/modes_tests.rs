//! Home and Away in the control database: the mode at a moment, the wait, who may switch and who is told, the 90 days,
//! and a rule's modes, which an older server and an older client leave alone.
use super::notifications::ChannelWrite;
use super::*;
use serde_json::{Value, json};
use sw_api::{
    Change, ChannelSettings, ChannelType, Delivery, Event, HouseMode, IssueKey, IssuedToken,
    ModeState, NotificationRule, PutMode, PutUser, Redeem, Resource, Role, SwitchedBy,
};

const MINUTE: i64 = 60_000_000;
const DAY: i64 = 1_440 * MINUTE;
const AWAY: PutMode = PutMode {
    mode: HouseMode::Away,
    now: false,
};
const NOW: PutMode = PutMode {
    mode: HouseMode::Away,
    now: true,
};
const HOME: PutMode = PutMode {
    mode: HouseMode::Home,
    now: false,
};

pub(super) fn owner<T>(
    c: &mut Control,
    op: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

pub(super) fn bearer(t: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: t.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

pub(super) fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/pairings",
        content_type: "application/json",
        body: b"{}",
    }
}

fn person(name: &str, can_switch_mode: Option<bool>) -> PutUser {
    PutUser {
        email: None,
        name: name.into(),
        role: Role::Viewer,
        grants: vec![],
        can_switch_mode,
        may_send_links: None,
    }
}

/// A server with somebody called Kim, and Kim's iPhone.
pub(super) fn with_kim() -> (tempfile::TempDir, Control, Id, IssuedToken) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = owner(&mut c, |a| a.bootstrap()).unwrap().0;
    let redeem = |c: &mut Control, code, name: &str| {
        c.redeem(
            Redeem {
                code,
                name: name.into(),
                delivery: Delivery::Bearer,
            },
            receipt(&id().unwrap()),
            "local",
        )
        .unwrap()
        .response
    };
    redeem(&mut c, admin, "Admin");
    let kim = id().unwrap();
    let code = owner(&mut c, |a| {
        a.put_user(&kim, Condition::Create, person("Kim", None))?;
        a.pair(&kim, receipt(&id()?))
    })
    .unwrap()
    .0;
    let device = redeem(&mut c, code, "iPhone");
    (dir, c, kim, device)
}

fn allow(c: &mut Control, kim: &Id, can_switch_mode: Option<bool>) -> Value {
    let item = owner(c, |a| {
        let version = a.user(kim)?.version.into();
        a.put_user(
            kim,
            Condition::Match(version),
            person("Kim", can_switch_mode),
        )
    })
    .unwrap();
    serde_json::to_value(item.value).unwrap()
}

fn refused(r: Result<impl std::fmt::Debug>) -> &'static str {
    match r {
        Err(error) => error.code().unwrap(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn add_rule(c: &mut Control, rule: &Id, modes: Value) {
    let channel = id().unwrap();
    let settings: ChannelSettings =
        serde_json::from_value(json!({"url":"http://127.0.0.1:9/hook"})).unwrap();
    let view = notifications::channel_view(ChannelType::Webhook, &settings).unwrap();
    owner(c, |a| {
        a.put_channel(
            &channel,
            Condition::Create,
            ChannelWrite {
                name: "Hook",
                channel_type: ChannelType::Webhook,
                settings: Some(("reference", view)),
                same_email_login_as: None,
            },
        )?;
        let mut value =
            json!({"name":"Rule","enabled":true,"channel_ids":[channel],"cooldown_us":0});
        if !modes.is_null() {
            value["modes"] = modes;
        }
        a.put_rule(rule, Condition::Create, serde_json::from_value(value)?)
    })
    .unwrap();
}

#[test]
fn the_mode_at_a_moment_is_the_last_one_that_had_begun() {
    use HouseMode::{Away, Home};
    let h = ModeHistory::new([
        (100, 105, Away), // By hand: five later.
        (200, 200, Home),
        (300, 305, Away), // Home again before it began, so it never did.
        (302, 302, Home),
        (400, 400, Away),
    ]);
    for (at, mode) in [
        (99, None),
        (104, None),
        (105, Some(Away)),
        (199, Some(Away)),
        (200, Some(Home)),
        (306, Some(Home)),
        (399, Some(Home)),
        (400, Some(Away)),
        (9_999, Some(Away)),
    ] {
        assert_eq!(h.at(at), mode, "at {at}");
    }
    // Something happening now before anybody has switched is at Away; a day that has been isn't known.
    assert_eq!(h.live(104), Away);
    assert_eq!(h.known_from(), Some(105));
    assert_eq!(ModeHistory::default().live(1), Away);
    assert_eq!(ModeHistory::default().known_from(), None);
}

#[test]
fn a_clock_set_back_keeps_the_switches_in_order_and_the_last_one_made_wins() {
    use HouseMode::{Away, Home};
    // The last Away was chosen at 102 to begin at 107. The clock went back to 99, and it was started then.
    let h = ModeHistory::new([
        (90, 90, Away),
        (93, 93, Home),
        (100, 100, Away),
        (101, 101, Home),
        (102, 99, Away),
    ]);
    for (at, mode) in [
        (92, Away),
        (98, Home),
        (99, Away),
        (100, Away),
        (101, Away),
        (150, Away),
    ] {
        assert_eq!(h.at(at), Some(mode), "at {at}");
    }

    // Start Now is for an Away that waits. A Home that seems to begin later stays as it is.
    let (_dir, mut c, kim, device) = with_kim();
    allow(&mut c, &kim, Some(true));
    let put = |c: &mut Control, put: &PutMode| -> ModeState {
        c.authorized(bearer(&device), "10.0.0.2", |a| a.put_mode(put))
            .unwrap()
            .value
    };
    put(&mut c, &AWAY);
    let home = i64::from(put(&mut c, &HOME).from_us.unwrap());
    let later = home + DAY;
    c.db.execute(
        "UPDATE control_items SET value=json_set(value,'$.from_us',?) WHERE kind='mode'",
        [later],
    )
    .unwrap();
    let again = put(
        &mut c,
        &PutMode {
            mode: Home,
            now: true,
        },
    );
    assert_eq!(i64::from(again.from_us.unwrap()), later);
    assert_eq!(c.mode_history().unwrap().at(home), Some(Home));
}

#[test]
fn an_import_of_the_configuration_leaves_the_rules_modes_and_who_may_switch() {
    let (_dir, mut c, kim, _) = with_kim();
    allow(&mut c, &kim, Some(true));
    let rule = id().unwrap();
    add_rule(&mut c, &rule, json!(["home"]));
    for schema in [0, 2] {
        let text = owner(&mut c, |a| a.export_config_schema(schema)).unwrap().1;
        assert!(!text.contains("modes") && !text.contains("can_switch_mode"));
        owner(&mut c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), &text)
        })
        .unwrap();
        let kept = owner(&mut c, |a| a.rule_modes(rule.as_str())).unwrap();
        assert_eq!(kept, [HouseMode::Home]);
        let kim = owner(&mut c, |a| a.user(&kim)).unwrap().value;
        assert!(kim.can_switch_mode);
    }
}

#[test]
fn a_new_server_is_at_away_and_away_waits_five_minutes_unless_told_to_start() {
    let (dir, mut c, kim, device) = with_kim();
    let new = owner(&mut c, |a| a.mode()).unwrap().value;
    assert_eq!(
        (new.mode, new.from_us, new.by),
        (HouseMode::Away, None, None)
    );
    allow(&mut c, &kim, Some(true));
    let put = |c: &mut Control, put: &PutMode| -> ModeState {
        c.authorized(bearer(&device), "10.0.0.2", |a| a.put_mode(put))
            .unwrap()
            .value
    };
    let times = |s: &ModeState| (i64::from(s.at_us.unwrap()), i64::from(s.from_us.unwrap()));
    // Away when it is Away is no switch.
    assert_eq!(put(&mut c, &AWAY).at_us, None);
    let first = i64::from(put(&mut c, &HOME).at_us.unwrap());
    let away = put(&mut c, &AWAY);
    let (at, from) = times(&away);
    assert_eq!(from - at, 5 * MINUTE);
    assert_eq!(away.by, Some(SwitchedBy::Person));
    assert_eq!(away.by_name.as_deref(), Some("Kim"));
    assert_eq!(away.by_device.as_deref(), Some("iPhone"));
    // Pressed again it goes on waiting, and Start Now begins the same switch.
    assert_eq!(times(&put(&mut c, &AWAY)), (at, from));
    let started = put(&mut c, &NOW);
    let (same, now) = times(&started);
    assert_eq!(same, at);
    assert!(now >= at && now < from);
    // Kept across a restart, in the item and in the history.
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert_eq!(
        times(&owner(&mut c, |a| a.mode()).unwrap().value),
        (at, now)
    );
    assert_eq!(c.mode_history().unwrap().at(now), Some(HouseMode::Away));
    assert_eq!(
        c.mode_history().unwrap().at(now - 1),
        (now > first).then_some(HouseMode::Home)
    );
    // Home begins at once.
    let (at, from) = times(&put(&mut c, &HOME));
    assert_eq!(at, from);
    let list = owner(&mut c, |a| a.mode_switches(50, None)).unwrap().items;
    let modes: Vec<_> = list.iter().map(|s| s["mode"].as_str().unwrap()).collect();
    assert_eq!(modes, ["home", "away", "home"]);
}

#[test]
fn only_administrators_and_the_people_they_allow_switch_and_only_administrators_see_the_list() {
    let (_dir, mut c, kim, device) = with_kim();
    let as_kim = |c: &mut Control, put: &PutMode| {
        c.authorized(bearer(&device), "10.0.0.2", |a| a.put_mode(put))
    };
    let seen = |c: &mut Control| {
        c.read(bearer(&device), "10.0.0.2", |a| a.mode())
            .unwrap()
            .value
    };
    // Off for somebody who exists, who sees the mode all the same.
    assert_eq!(refused(as_kim(&mut c, &AWAY)), "forbidden");
    assert!(!seen(&mut c).can_switch);
    assert_eq!(allow(&mut c, &kim, Some(true))["can_switch_mode"], true);
    assert!(seen(&mut c).can_switch);
    as_kim(&mut c, &AWAY).unwrap();
    assert_eq!(
        refused(c.read(bearer(&device), "10.0.0.2", |a| a.mode_switches(50, None))),
        "forbidden"
    );
    // An older client saves a person without the right in it, which stays.
    assert_eq!(allow(&mut c, &kim, None)["can_switch_mode"], true);
    assert_eq!(
        allow(&mut c, &kim, Some(false)).get("can_switch_mode"),
        None
    );
    assert_eq!(refused(as_kim(&mut c, &HOME)), "forbidden");
    // An integration key neither switches nor is told, whoever it belongs to.
    allow(&mut c, &kim, Some(true));
    let key = owner(&mut c, |a| {
        a.key(
            IssueKey {
                user_id: kim.clone(),
                name: "Key".into(),
                expires_us: None,
                grants: vec![],
            },
            receipt(&id()?),
        )
    })
    .unwrap();
    assert_eq!(
        refused(c.authorized(bearer(&key), "10.0.0.3", |a| a.put_mode(&HOME))),
        "forbidden"
    );
    assert_eq!(
        refused(c.read(bearer(&key), "10.0.0.3", |a| a.mode())),
        "forbidden"
    );
    let snapshot = c
        .read(bearer(&key), "10.0.0.3", |a| a.snapshot(200, None))
        .unwrap();
    assert!(
        !snapshot
            .items
            .iter()
            .any(|e| matches!(e.resource, Resource::Mode { .. }))
    );
}

#[test]
fn a_switch_and_a_new_right_reach_somebody_who_is_connected() {
    let (_dir, mut c, kim, device) = with_kim();
    let start = c
        .read(bearer(&device), "10.0.0.2", |a| a.snapshot(200, None))
        .unwrap();
    let mode = |entry: &sw_api::Entry| match &entry.resource {
        Resource::Mode { data } => Some(data.clone()),
        _ => None,
    };
    assert_eq!(start.items.iter().filter_map(mode).count(), 1);
    let mut cursor = u64::from(start.revision);
    let mut next = |c: &mut Control| -> ModeState {
        let (event, at) = c
            .read(bearer(&device), "10.0.0.2", |a| {
                a.next_event(&start.generation, cursor, cursor)
            })
            .unwrap();
        cursor = at;
        let Some(Event::Transaction { changes, .. }) = event else {
            panic!("a change, not {event:?}");
        };
        let [Change::Upsert { entry }] = &changes[..] else {
            panic!("one change, not {changes:?}");
        };
        mode(entry).unwrap()
    };
    allow(&mut c, &kim, Some(true));
    assert!(next(&mut c).can_switch);
    owner(&mut c, |a| a.put_mode(&HOME)).unwrap();
    assert_eq!(next(&mut c).mode, HouseMode::Home);
    owner(&mut c, |a| a.put_mode(&NOW)).unwrap();
    let away = next(&mut c);
    assert_eq!((away.mode, away.can_switch), (HouseMode::Away, true));
    // The rules are counted for everybody, though only administrators see them.
    add_rule(&mut c, &id().unwrap(), json!(["away"]));
    let rules = next(&mut c).rules;
    assert_eq!((rules.total, rules.home, rules.away), (1, 0, 1));
}

#[test]
fn switches_are_kept_for_ninety_days_and_the_one_before_says_what_held_then() {
    let (_dir, mut c, _, _) = with_kim();
    for put in [&HOME, &NOW, &HOME] {
        owner(&mut c, |a| a.put_mode(put)).unwrap();
    }
    let now = now_us().unwrap();
    for (seq, days) in [(1, 120), (2, 100), (3, 10)] {
        c.db.execute(
            "UPDATE control_mode_switches SET at_us=?1,from_us=?1 WHERE seq=?2",
            params![now - days * DAY, seq],
        )
        .unwrap();
    }
    c.prune_mode_switches(now).unwrap();
    let history = c.mode_history().unwrap();
    assert_eq!(history.at(now - 110 * DAY), None);
    assert_eq!(history.at(now - 80 * DAY), Some(HouseMode::Away));
    assert_eq!(history.at(now - DAY), Some(HouseMode::Home));
    // The list is of the 90 days alone.
    let list = owner(&mut c, |a| a.mode_switches(50, None)).unwrap().items;
    assert_eq!(list.len(), 1);
}

#[test]
fn a_rules_modes_stay_when_an_update_leaves_them_out_and_are_never_in_its_stored_item() {
    let (_dir, mut c, _, _) = with_kim();
    let rule = id().unwrap();
    add_rule(&mut c, &rule, json!(["away"]));
    let read =
        |c: &mut Control| owner(c, |a| a.resource(ResourceKind::NotificationRule, &rule)).unwrap();
    let save = |c: &mut Control, change: &dyn Fn(&mut Value)| {
        let item = read(c);
        let mut value = item.value;
        change(&mut value);
        owner(c, |a| {
            let put: NotificationRule = serde_json::from_value(value)?;
            a.put_rule(&rule, Condition::Match(item.version.into()), put)
        })
    };
    assert_eq!(read(&mut c).value["modes"], json!(["away"]));
    let kept = save(&mut c, &|v| {
        v.as_object_mut().unwrap().remove("modes");
        v["name"] = json!("Renamed");
    })
    .unwrap();
    assert_eq!(kept.value["modes"], json!(["away"]));
    assert_eq!(
        c.notification_rules().unwrap()[0].1.modes,
        Some(vec![HouseMode::Away])
    );
    // An older server refuses a rule with a field it doesn't know: neither the item nor the journal has it.
    for text in [
        "SELECT group_concat(value) FROM control_items WHERE kind='notification_rule'",
        "SELECT group_concat(changes) FROM control_journal WHERE changes LIKE '%notification_rule%'",
    ] {
        let text: String = c.db.query_row(text, [], |r| r.get(0)).unwrap();
        assert!(
            text.contains("Renamed") && !text.contains("\"modes\""),
            "{text}"
        );
    }
    let refusal = save(&mut c, &|v| v["modes"] = json!(["away", "away"]));
    assert_eq!(refused(refusal), "invalid_value");
    // Empty is always, and so is both.
    for always in [json!([]), json!(["home", "away"])] {
        save(&mut c, &|v| v["modes"] = json!(["home"])).unwrap();
        assert_eq!(owner(&mut c, |a| a.mode()).unwrap().value.rules.away, 0);
        let saved = save(&mut c, &|v| v["modes"] = always.clone()).unwrap();
        assert_eq!(saved.value.get("modes"), None);
        assert_eq!(owner(&mut c, |a| a.mode()).unwrap().value.rules.away, 1);
    }
}

/// Puts the mode back to where a server that started at Home had it while nobody had switched.
fn never_switched_at_home(c: &Control) {
    c.db.execute(
        "UPDATE control_items SET value=json_set(value,'$.mode','home') WHERE kind='mode'",
        [],
    )
    .unwrap();
}

#[test]
fn a_server_nobody_ever_switched_goes_to_away_once_and_its_rules_with_it() {
    let (dir, mut c, _, _) = with_kim();
    let [always, away, home] = [Value::Null, json!(["away"]), json!(["home"])].map(|modes| {
        let rule = id().unwrap();
        add_rule(&mut c, &rule, modes);
        rule
    });
    never_switched_at_home(&c);
    drop(c);
    let read = |c: &mut Control, rule: &Id| {
        let item = owner(c, |a| a.resource(ResourceKind::NotificationRule, rule)).unwrap();
        (u64::from(item.version), item.value.get("modes").cloned())
    };
    let mut c = Control::open(dir.path()).unwrap();
    let state = owner(&mut c, |a| a.mode()).unwrap().value;
    assert_eq!((state.mode, state.from_us), (HouseMode::Away, None));
    assert_eq!((state.rules.home, state.rules.away), (1, 3));
    // A new version, so that a client that kept the rule reads it again.
    assert_eq!(read(&mut c, &always), (2, Some(json!(["away"]))));
    assert_eq!(read(&mut c, &away), (1, Some(json!(["away"]))));
    assert_eq!(read(&mut c, &home), (2, None), "it was heard until now");

    // From here a rule without modes also works at Home, and stays so.
    let later = id().unwrap();
    add_rule(&mut c, &later, Value::Null);
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert_eq!(read(&mut c, &later), (1, None));
    assert_eq!(read(&mut c, &home), (2, None));
    // Also once somebody has gone Home.
    owner(&mut c, |a| a.put_mode(&HOME)).unwrap();
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert_eq!(
        owner(&mut c, |a| a.mode()).unwrap().value.mode,
        HouseMode::Home
    );
    assert_eq!(read(&mut c, &later), (1, None));
}

#[test]
fn a_server_somebody_has_switched_keeps_its_mode_and_its_rules() {
    let (dir, mut c, _, _) = with_kim();
    let rule = id().unwrap();
    add_rule(&mut c, &rule, Value::Null);
    owner(&mut c, |a| a.put_mode(&HOME)).unwrap();
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    let state = owner(&mut c, |a| a.mode()).unwrap().value;
    assert_eq!((state.mode, state.rules.home), (HouseMode::Home, 1));
    assert_eq!(c.notification_rules().unwrap()[0].1.modes, None);
}
