use super::*;
use crate::{Collection, Condition, Credential, ResourceKind, analysis_tests::bootstrap_admin};
use serde_json::json;
use sw_api::{AppleDevices, IssuedToken};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
const INCIDENT: &str = "00000000-0000-4000-8000-0000000000e1";
const TOKEN: &str = "aabb1234aabb1234aabb1234aabb1234";
const TOKEN2: &str = "ffdd1234ffdd1234ffdd1234ffdd1234";

fn owner<T>(control: &mut Control, f: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> T {
    control.authorized(Credential::Owner, "local", f).unwrap()
}

fn setup() -> (tempfile::TempDir, Control, Keys, IssuedToken) {
    let dir = tempfile::tempdir().unwrap();
    let mut control = Control::open(dir.path()).unwrap();
    let keys = Keys::open(dir.path()).unwrap();
    owner(&mut control, |a| {
        a.put_resource(
        ResourceKind::Camera, &CAMERA.to_owned().try_into().unwrap(), Condition::Create,
        json!({"name":"Front Door","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
    )
    });
    let device = bootstrap_admin(&mut control);
    (dir, control, keys, device)
}

fn bearer(device: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: device.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

fn registration(token: &str) -> RegisterApplePush {
    RegisterApplePush {
        token: token.to_owned().into(),
        topic: TOPIC.into(),
        key_id: "00000000-0000-4000-8000-0000000000aa"
            .to_owned()
            .try_into()
            .unwrap(),
        public_key: STANDARD.encode(hpke::Key::new(&[22; 32]).unwrap().public()),
    }
}

fn register(
    control: &mut Control,
    device: &IssuedToken,
    keys: &Keys,
    env: Environment,
    token: &str,
) -> ApplePushRegistration {
    control
        .authorized(bearer(device), "fixture", |a| {
            a.register_apple(keys, env, registration(token), true)
        })
        .unwrap()
}

fn recipients(device: &IssuedToken, send_end: bool) -> AppleDevices {
    AppleDevices {
        account_ids: vec![device.item.value.user_id.clone()],
        send_end,
    }
}

fn event(phase: &str) -> Event<'_> {
    Event {
        camera_id: CAMERA,
        camera_name: "Front Door",
        class: "person",
        description: "Person at Front Door",
        incident_id: INCIDENT,
        start_us: 123,
        phase,
        reached_us: None,
        picture: None,
    }
}

fn count(control: &Control, table: &str) -> i64 {
    // Every table name passed by these tests is a constant.
    control
        .db
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn registration_refresh_rotation_and_stale_token_refusal() {
    let (dir, mut control, keys, device) = setup();
    let dev = Environment::Development;
    let first = register(&mut control, &device, &keys, dev, TOKEN);
    let keys = Keys::open(dir.path()).unwrap();
    let same = register(&mut control, &device, &keys, dev, TOKEN);
    assert_eq!(first.generation, same.generation);
    assert_eq!(first.sender_key, same.sender_key);
    let production = register(&mut control, &device, &keys, Environment::Production, TOKEN);
    assert_ne!(first.generation, production.generation);
    control
        .queue_apple(&keys, "first", &recipients(&device, false), &event("start"))
        .unwrap();
    let mut attempted = control.next_apple(&keys, true).unwrap().unwrap();
    if matches!(attempted.environment, Environment::Production) {
        control.finish_apple(&attempted, Outcome::Accepted).unwrap();
        attempted = control.next_apple(&keys, true).unwrap().unwrap();
    }
    let replacement = register(&mut control, &device, &keys, dev, TOKEN2);
    assert_ne!(replacement.generation, first.generation);
    control
        .finish_apple(&attempted, Outcome::InvalidToken)
        .unwrap();
    assert_eq!(count(&control, "control_apple_registrations"), 2);
    let latest = register(&mut control, &device, &keys, dev, TOKEN2);
    assert_eq!(latest.generation, replacement.generation);
    let stored: Vec<u8> = control
        .db
        .query_row(
            "SELECT sealed_token FROM control_apple_registrations WHERE environment='development'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !stored
            .windows(TOKEN2.len())
            .any(|bytes| bytes == TOKEN2.as_bytes())
    );
    for entry in std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("config.db"))
    {
        let bytes = std::fs::read(entry.path()).unwrap();
        assert!(
            !bytes
                .windows(TOKEN.len())
                .any(|part| part == TOKEN.as_bytes() || part == TOKEN2.as_bytes())
        );
        assert!(
            !bytes
                .windows(20)
                .any(|part| part == b"Person at Front Door")
        );
    }
}

/// A zone reached later in the event is a second start for the phone when its rule is another one than the start's: not
/// taken for the one it already has, and its end follows either.
#[test]
fn a_zone_reached_later_is_queued_beside_the_events_start() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    let to = recipients(&device, true);
    let reached = Event {
        reached_us: Some(456),
        ..event("start")
    };
    for (rule, e) in [("any", &event("start")), ("zone", &reached)] {
        control.queue_apple(&keys, rule, &to, e).unwrap();
    }
    for _ in 0..2 {
        let due = control.next_apple(&keys, true).unwrap().unwrap();
        assert_eq!(opened(&keys, &due)["phase"], "start");
        control.finish_apple(&due, Outcome::Accepted).unwrap();
    }
    control
        .queue_apple(&keys, "zone", &to, &event("end"))
        .unwrap();
    let end = control.next_apple(&keys, true).unwrap().unwrap();
    assert_eq!(opened(&keys, &end)["phase"], "end");
}

#[test]
fn overlapping_rules_share_delivery_and_end_waits_for_accepted_start() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    let start_only = recipients(&device, false);
    let both = recipients(&device, true);
    control
        .queue_apple(&keys, "only-start", &start_only, &event("start"))
        .unwrap();
    control
        .queue_apple(&keys, "both", &both, &event("start"))
        .unwrap();
    let start = control.next_apple(&keys, true).unwrap().unwrap();
    control
        .queue_apple(&keys, "both", &both, &event("end"))
        .unwrap();
    control
        .queue_apple(&keys, "only-start", &start_only, &event("end"))
        .unwrap();
    control
        .queue_apple(&keys, "new", &both, &event("end"))
        .unwrap();
    assert_eq!(count(&control, "control_apple_deliveries"), 2);
    assert_eq!(count(&control, "control_apple_rules"), 3);
    control
        .finish_apple(&start, Outcome::RateLimited(30))
        .unwrap();
    assert!(control.next_apple(&keys, true).unwrap().is_none());
    control
        .db
        .execute(
            "UPDATE control_apple_deliveries SET next_at=0 WHERE phase='start'",
            [],
        )
        .unwrap();
    let retry = control.next_apple(&keys, true).unwrap().unwrap();
    assert_eq!(retry.id, start.id);
    assert_eq!(retry.blob, start.blob);
    control.finish_apple(&retry, Outcome::Accepted).unwrap();
    let end = control.next_apple(&keys, true).unwrap().unwrap();
    assert_ne!(end.id, start.id);
    // Neither a fault of the setup nor a want of Spywake+ is the device's: it stays registered, and nothing is left to try.
    control.finish_apple(&end, Outcome::NeedsPlus).unwrap();
    assert_eq!(control.apple_due_at().unwrap(), None);
    assert_eq!(count(&control, "control_apple_registrations"), 1);
}

#[test]
fn targeting_rechecks_current_grants_and_revocation_cancels_pending_work() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    register(
        &mut control,
        &device,
        &keys,
        Environment::Production,
        TOKEN2,
    );
    let mut others = recipients(&device, false);
    others.account_ids[0] = Uuid::new_v4().to_string().try_into().unwrap();
    control
        .queue_apple(&keys, "rule", &others, &event("start"))
        .unwrap();
    assert_eq!(count(&control, "control_apple_deliveries"), 0);
    let user = device.item.value.user_id.as_str();
    let role = |db: &Control, name: &str| {
        db.db.execute("UPDATE control_items SET value=json_set(value,'$.role',?) WHERE kind='user' AND id=?", params![name,user]).unwrap();
    };
    role(&control, "viewer");
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    assert_eq!(count(&control, "control_apple_deliveries"), 0);
    role(&control, "admin");
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    assert_eq!(count(&control, "control_apple_deliveries"), 2);
    role(&control, "viewer");
    assert!(control.next_apple(&keys, true).unwrap().is_none());
    role(&control, "admin");
    control
        .db
        .execute("DELETE FROM control_apple_deliveries", [])
        .unwrap();
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    let id = control.next_apple(&keys, true).unwrap().unwrap().id;
    assert!(
        control
            .authorized(bearer(&device), "local", |a| a.apple_tap(id))
            .is_ok()
    );
    control
        .authorized(bearer(&device), "local", |a| {
            a.disable_apple(Environment::Production)
        })
        .unwrap();
    assert_eq!(count(&control, "control_apple_registrations"), 1);
    owner(&mut control, |a| {
        a.revoke(Collection::Devices, &device.item.id)
    });
    assert!(control.next_apple(&keys, true).unwrap().is_none());
    assert_eq!(count(&control, "control_apple_registrations"), 0);
}

#[test]
fn sign_out_deletes_registrations_and_410_retires_only_one_environment() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    register(
        &mut control,
        &device,
        &keys,
        Environment::Production,
        TOKEN2,
    );
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    let due = control.next_apple(&keys, true).unwrap().unwrap();
    control.finish_apple(&due, Outcome::InvalidToken).unwrap();
    assert_eq!(count(&control, "control_apple_registrations"), 1);
    control
        .authorized(bearer(&device), "local", |a| a.logout())
        .unwrap();
    assert_eq!(count(&control, "control_apple_registrations"), 0);
    assert!(control.next_apple(&keys, true).unwrap().is_none());
}

#[test]
fn one_account_fans_out_to_distinct_devices_and_taps_stay_device_scoped() {
    use crate::Receipt;
    use sw_api::{Delivery, Redeem};

    let (_dir, mut control, keys, first) = setup();
    let key: Id = Uuid::new_v4().to_string().try_into().unwrap();
    let receipt = |target| Receipt {
        key: &key,
        method: "POST",
        target,
        content_type: "application/json",
        body: b"fixture",
    };
    let (code, _) = owner(&mut control, |a| {
        a.pair(&first.item.value.user_id, receipt("/v0/pairings"))
    });
    let second = control
        .redeem(
            Redeem {
                code,
                name: "Second device".into(),
                delivery: Delivery::Bearer,
            },
            receipt("/v0/pairings/redeem"),
            "separate fixture",
        )
        .unwrap()
        .response;
    let old = register(&mut control, &first, &keys, Environment::Development, TOKEN);
    register(
        &mut control,
        &second,
        &keys,
        Environment::Development,
        TOKEN2,
    );
    let mut changed = registration(TOKEN);
    changed.public_key = STANDARD.encode(hpke::Key::new(&[42; 32]).unwrap().public());
    let new = control
        .authorized(bearer(&first), "fixture", |a| {
            a.register_apple(&keys, Environment::Development, changed, true)
        })
        .unwrap();
    assert_ne!(old.generation, new.generation);

    control
        .queue_apple(&keys, "rule", &recipients(&first, false), &event("start"))
        .unwrap();
    assert_eq!(count(&control, "control_apple_deliveries"), 2);
    let delivery = control.next_apple(&keys, true).unwrap().unwrap();
    let (intended, other) = if delivery.token == TOKEN {
        (&first, &second)
    } else {
        (&second, &first)
    };
    assert!(
        control
            .authorized(bearer(intended), "fixture", |a| a.apple_tap(delivery.id))
            .is_ok()
    );
    assert!(matches!(
        control.authorized(bearer(other), "fixture", |a| a.apple_tap(delivery.id)),
        Err(Error::Rule("not_found"))
    ));
}

#[test]
fn duplicate_token_retires_the_old_session_even_across_accounts() {
    use crate::Receipt;
    use sw_api::{Delivery, PutUser, Redeem};

    let (_dir, mut control, keys, old) = setup();
    let user: Id = Uuid::new_v4().to_string().try_into().unwrap();
    let key: Id = Uuid::new_v4().to_string().try_into().unwrap();
    let receipt = |target| Receipt {
        key: &key,
        method: "POST",
        target,
        content_type: "application/json",
        body: b"fixture",
    };
    let (code, _) = owner(&mut control, |a| {
        a.put_user(
            &user,
            Condition::Create,
            PutUser {
                email: None,
                name: "New account".into(),
                role: Role::Admin,
                grants: vec![],
                can_switch_mode: None,
                may_send_links: None,
            },
        )?;
        a.pair(&user, receipt("/v0/pairings"))
    });
    let new = control
        .redeem(
            Redeem {
                code,
                name: "Same handset".into(),
                delivery: Delivery::Bearer,
            },
            receipt("/v0/pairings/redeem"),
            "fixture",
        )
        .unwrap()
        .response;
    register(&mut control, &old, &keys, Environment::Development, TOKEN);
    control
        .queue_apple(&keys, "old", &recipients(&old, false), &event("start"))
        .unwrap();
    register(&mut control, &new, &keys, Environment::Development, TOKEN);
    assert_eq!(count(&control, "control_apple_registrations"), 1);
    control
        .queue_apple(&keys, "new", &recipients(&new, false), &event("start"))
        .unwrap();
    let due = control.next_apple(&keys, true).unwrap().unwrap();
    assert!(
        control
            .authorized(bearer(&old), "fixture", |a| a.apple_tap(due.id))
            .is_err()
    );
    assert!(
        control
            .authorized(bearer(&new), "fixture", |a| a.apple_tap(due.id))
            .is_ok()
    );
    control.finish_apple(&due, Outcome::Accepted).unwrap();
    assert!(control.next_apple(&keys, true).unwrap().is_none());
}

#[test]
fn handed_off_reference_survives_a_lost_receipt_and_expiry() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    let reference: String = control
        .db
        .query_row("SELECT id FROM control_apple_deliveries", [], |r| r.get(0))
        .unwrap();
    let reference = Uuid::parse_str(&reference).unwrap();
    assert!(
        control
            .authorized(bearer(&device), "fixture", |a| a.apple_tap(reference))
            .is_err()
    );
    let attempted = control.next_apple(&keys, true).unwrap().unwrap();
    control
        .db
        .execute(
            "UPDATE control_apple_deliveries SET expires=0 WHERE id=?",
            [attempted.id.to_string()],
        )
        .unwrap();
    assert!(control.next_apple(&keys, true).unwrap().is_none());
    let recent = now_us().unwrap() / 1_000_000 - 1;
    control
        .db
        .execute(
            "UPDATE control_apple_deliveries SET expires=? WHERE id=?",
            params![recent, attempted.id.to_string()],
        )
        .unwrap();
    assert!(
        control
            .authorized(bearer(&device), "fixture", |a| a.apple_tap(attempted.id))
            .is_ok()
    );
}

#[test]
fn restoring_without_readable_keys_discards_registrations_and_issues_a_fresh_pin() {
    for corrupt in [false, true] {
        let (dir, mut control, keys, device) = setup();
        let old = register(
            &mut control,
            &device,
            &keys,
            Environment::Development,
            TOKEN,
        );
        control
            .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
            .unwrap();
        let path = dir.path().join("apple-push/keys-v1");
        if corrupt {
            std::fs::write(&path, b"truncated key").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
        control.restore_apple(dir.path()).unwrap();
        assert_eq!(count(&control, "control_apple_registrations"), 0);
        let new_keys = Keys::open(dir.path()).unwrap();
        assert!(control.next_apple(&new_keys, true).unwrap().is_none());
        let fresh = register(
            &mut control,
            &device,
            &new_keys,
            Environment::Development,
            TOKEN,
        );
        assert_ne!(old.sender_key, fresh.sender_key);
        assert_ne!(old.generation, fresh.generation);
        assert!(fresh.sender_recovered);
    }
}

#[test]
fn transient_retry_after_sets_the_queue_deadline_and_bounds_it_by_expiry() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    let due = control.next_apple(&keys, true).unwrap().unwrap();
    let before = now_us().unwrap() / 1_000_000;
    control
        .finish_apple(&due, Outcome::Transient(Some(23)))
        .unwrap();
    let next: i64 = control
        .db
        .query_row("SELECT next_at FROM control_apple_deliveries", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(next >= before + 23);
    assert!(control.next_apple(&keys, true).unwrap().is_none());
    control
        .db
        .execute("UPDATE control_apple_deliveries SET next_at=0", [])
        .unwrap();
    let due = control.next_apple(&keys, true).unwrap().unwrap();
    control
        .finish_apple(&due, Outcome::Transient(Some(300)))
        .unwrap();
    let status: String = control
        .db
        .query_row("SELECT outcome FROM control_apple_deliveries", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "transient_failure");
}

const PICTURE: Picture = Picture {
    snapshot: Uuid::from_u128(0xa1),
    subject: false,
};
const CROP: Picture = Picture {
    snapshot: Uuid::from_u128(0xa2),
    subject: true,
};

fn opened(keys: &Keys, due: &Due) -> serde_json::Value {
    let sender = keys.sender().unwrap().public();
    let receiver = hpke::Key::new(&[22; 32]).unwrap();
    serde_json::from_slice(&hpke::tests::open(&receiver, &sender, &due.blob).unwrap()).unwrap()
}

/// Hands off a start with `picture`, and returns it with the ticket its device reads.
fn hand_off(
    control: &mut Control,
    keys: &Keys,
    device: &IssuedToken,
    incident: &str,
    picture: Picture,
) -> (Due, String) {
    let event = Event {
        incident_id: incident,
        picture: Some(picture),
        ..event("start")
    };
    control
        .queue_apple(keys, "rule", &recipients(device, false), &event)
        .unwrap();
    let due = control.next_apple(keys, true).unwrap().unwrap();
    control.finish_apple(&due, Outcome::Accepted).unwrap();
    let ticket = opened(keys, &due)["picture"].as_str().unwrap().to_owned();
    (due, ticket)
}

fn picture(
    control: &mut Control,
    keys: &Keys,
    delivery: Uuid,
    ticket: &str,
    source: &str,
) -> Result<Picture> {
    control.apple_picture(|| Ok(keys), &delivery.to_string(), ticket, source)
}

fn refused(result: Result<Picture>) -> bool {
    matches!(result, Err(Error::Rule("not_found")))
}

#[test]
fn a_ticket_opens_the_picture_of_its_own_delivery_and_no_other() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    let (first, ticket) = hand_off(&mut control, &keys, &device, INCIDENT, PICTURE);
    let (second, other) = hand_off(&mut control, &keys, &device, CAMERA, CROP);
    assert_eq!(ticket.len(), 22, "128 bits, unpadded");
    assert_eq!(URL_SAFE_NO_PAD.decode(&ticket).unwrap().len(), 16);
    // Reusable, so a retry works.
    for _ in 0..2 {
        assert_eq!(
            picture(&mut control, &keys, first.id, &ticket, "a").unwrap(),
            PICTURE
        );
        assert_eq!(
            picture(&mut control, &keys, second.id, &other, "a").unwrap(),
            CROP
        );
    }
    let changed = format!(
        "{}{}",
        if ticket.starts_with('A') { "B" } else { "A" },
        &ticket[1..]
    );
    for (delivery, wrong) in [
        (first.id, other.as_str()),
        (second.id, ticket.as_str()),
        (first.id, changed.as_str()),
        (first.id, &ticket[..21]),
        (first.id, ""),
        (Uuid::new_v4(), ticket.as_str()),
    ] {
        assert!(
            refused(picture(&mut control, &keys, delivery, wrong, "b")),
            "{wrong}"
        );
    }
}

#[test]
fn unreadable_credentials_refuse_a_ticket_like_any_other() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    let (delivery, ticket) = hand_off(&mut control, &keys, &device, INCIDENT, PICTURE);
    assert!(refused(control.apple_picture(
        || Err(Error::Unavailable),
        &delivery.id.to_string(),
        &ticket,
        "a"
    )));
}

#[test]
fn an_event_without_a_picture_has_no_ticket_and_the_other_fields_stay() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    control
        .queue_apple(&keys, "rule", &recipients(&device, false), &event("start"))
        .unwrap();
    let due = control.next_apple(&keys, true).unwrap().unwrap();
    assert_eq!(
        opened(&keys, &due),
        json!({"camera_id":CAMERA,"camera_name":"Front Door","class":"person",
            "description":"Person at Front Door","incident_id":INCIDENT,"start_us":123,"phase":"start"})
    );
    let ticket = keys
        .picture_ticket(&due.id.to_string(), &due.generation)
        .unwrap();
    assert!(refused(picture(&mut control, &keys, due.id, &ticket, "a")));
}

#[test]
fn a_ticket_stops_opening_its_picture_as_soon_as_its_device_may_not_have_it() {
    type Change = fn(&mut Control, &Keys, &IssuedToken);
    let changes: [(&str, Change); 8] = [
        ("not handed off", |c, _, _| {
            c.db.execute("UPDATE control_apple_deliveries SET handed_off=0", [])
                .unwrap();
        }),
        ("delivery expired", |c, _, _| {
            c.db.execute(
                "UPDATE control_apple_deliveries SET expires=?",
                [now_us().unwrap() / 1_000_000],
            )
            .unwrap();
        }),
        ("device token expired", |c, _, _| {
            c.db.execute("UPDATE control_tokens SET expires=?", [now_us().unwrap()])
                .unwrap();
        }),
        ("device revoked", |c, _, device| {
            owner(c, |a| a.revoke(Collection::Devices, &device.item.id));
        }),
        ("alerts disabled", |c, _, device| {
            c.authorized(bearer(device), "fixture", |a| {
                a.disable_apple(Environment::Development)
            })
            .unwrap();
        }),
        ("generation rotated", |c, keys, device| {
            register(c, device, keys, Environment::Development, TOKEN2);
        }),
        ("grant removed", |c, _, device| {
            c.db.execute("UPDATE control_items SET value=json_set(value,'$.role','viewer') WHERE kind='user' AND id=?",
                [device.item.value.user_id.as_str()]).unwrap();
        }),
        ("camera removed", |c, _, _| {
            c.db.execute(
                "UPDATE control_items SET value=NULL WHERE kind='camera'",
                [],
            )
            .unwrap();
        }),
    ];
    for (what, change) in changes {
        let (_dir, mut control, keys, device) = setup();
        register(
            &mut control,
            &device,
            &keys,
            Environment::Development,
            TOKEN,
        );
        let (due, ticket) = hand_off(&mut control, &keys, &device, INCIDENT, PICTURE);
        assert_eq!(
            picture(&mut control, &keys, due.id, &ticket, "a").unwrap(),
            PICTURE,
            "{what}"
        );
        change(&mut control, &keys, &device);
        assert!(
            refused(picture(&mut control, &keys, due.id, &ticket, "a")),
            "{what}"
        );
    }
}

#[test]
fn wrong_tickets_share_the_limit_of_other_refused_credentials() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    let (due, ticket) = hand_off(&mut control, &keys, &device, INCIDENT, PICTURE);
    for _ in 0..10 {
        assert!(refused(picture(
            &mut control,
            &keys,
            due.id,
            "guess",
            "guesser"
        )));
    }
    let limited = |r: Result<()>| matches!(r, Err(Error::Rule("rate_limited")));
    assert!(limited(
        picture(&mut control, &keys, due.id, &ticket, "guesser").map(drop)
    ));
    assert!(limited(control.read(
        bearer(&device),
        "guesser",
        |_| Ok(())
    )));
    // A real ticket that opens nothing any more is no guess: a phone catching up must not lock its household out.
    control
        .db
        .execute("UPDATE control_apple_deliveries SET expires=0", [])
        .unwrap();
    for _ in 0..12 {
        assert!(refused(picture(
            &mut control,
            &keys,
            due.id,
            &ticket,
            "phone"
        )));
    }
}

#[test]
fn the_longest_names_fit_the_envelope_with_a_ticket() {
    let (_dir, mut control, keys, device) = setup();
    register(
        &mut control,
        &device,
        &keys,
        Environment::Development,
        TOKEN,
    );
    // Four bytes as they are, or one byte that JSON escapes to two.
    for (incident, ch) in [(INCIDENT, "\u{1f98a}"), (CAMERA, "\"")] {
        let [camera, class, description] = [48, 24, 80].map(|n| ch.repeat(n));
        let event = Event {
            camera_name: &camera,
            class: &class,
            description: &description,
            incident_id: incident,
            start_us: i64::MAX,
            picture: Some(PICTURE),
            ..event("start")
        };
        control
            .queue_apple(&keys, "rule", &recipients(&device, false), &event)
            .unwrap();
        let due = control.next_apple(&keys, true).unwrap().unwrap();
        control.finish_apple(&due, Outcome::Accepted).unwrap();
        assert!(due.blob.len() <= 1050, "{}", due.blob.len());
        let plain = opened(&keys, &due);
        assert_eq!(plain["description"], description.as_str());
        let ticket = plain["picture"].as_str().unwrap();
        assert_eq!(
            picture(&mut control, &keys, due.id, ticket, "a").unwrap(),
            PICTURE
        );
    }
}
