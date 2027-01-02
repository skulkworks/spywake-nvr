//! Tickets apps ask for, and the browser sessions they open.
use super::*;
use crate::{Collection, Condition, Receipt};
use sw_api::{IssueKey, PutUser};

const ORIGIN: &str = "https://server.example.test";
const SOURCE: &str = "192.0.2.1";
const EMAIL: &str = "person@example.test";
const PASSWORD: &str = "a fixture password";

/// A device or key and its secret.
struct Held {
    id: Id,
    secret: String,
    cookie: bool,
}
impl Held {
    fn credential(&self) -> Credential<'_> {
        Credential::Token {
            value: &self.secret,
            cookie: self.cookie,
        }
    }
}

struct Fixture {
    root: tempfile::TempDir,
    c: Control,
    /// The setup account, always an admin.
    owner: Id,
    /// A second admin, whose phone asks for tickets.
    person: Id,
    phone: Held,
}

fn put(role: Role) -> PutUser {
    PutUser {
        name: "Fixture person".into(),
        role,
        email: Some(EMAIL.into()),
        grants: vec![],
        can_switch_mode: None,
        may_send_links: None,
    }
}

fn device(c: &mut Control, user: &Id, delivery: Delivery) -> Held {
    let issuer = DeviceIssuer::from_fields(&c.digest_key, &c.installation, &c.drive);
    let cookie = matches!(delivery, Delivery::Cookie);
    let tx = c.db.transaction_with_behavior(Immediate).unwrap();
    let (issued, _) = issuer
        .issue(
            &tx,
            user.clone(),
            "Fixture device".into(),
            delivery,
            now_us().unwrap(),
        )
        .unwrap();
    tx.commit().unwrap();
    held(issued, cookie)
}

fn held(issued: Issued, cookie: bool) -> Held {
    let secret = issued.cookie.or(issued.response.token).unwrap();
    Held {
        id: issued.response.item.id,
        secret: secret.expose().to_owned(),
        cookie,
    }
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        c.authorized(Credential::Owner, "unix", |a| a.bootstrap())
            .unwrap();
        let (_, owner, _) = c.mint_local_ticket().unwrap();
        c.local_tickets = Default::default();
        let person = id().unwrap();
        c.authorized(Credential::Owner, "unix", |a| {
            a.put_user(&person, Condition::Create, put(Role::Admin))?;
            a.set_password(&person, &PASSWORD.to_owned().into())
        })
        .unwrap();
        let phone = device(&mut c, &person, Delivery::Bearer);
        Self {
            root,
            c,
            owner,
            person,
            phone,
        }
    }

    fn mint_with(&mut self, credential: Credential<'_>) -> Result<Secret> {
        self.c
            .mint_browser_ticket(credential, SOURCE, ORIGIN)
            .map(|(ticket, _)| ticket)
    }

    fn mint(&mut self) -> Secret {
        self.c
            .mint_browser_ticket(self.phone.credential(), SOURCE, ORIGIN)
            .unwrap()
            .0
    }

    fn redeem(&mut self, ticket: &Secret, browser: Option<&Held>) -> Result<Option<SignedIn>> {
        self.c.redeem_local_ticket(
            ticket.clone(),
            "Fixture browser".into(),
            SOURCE,
            browser.map(|held| held.secret.as_str()),
            ORIGIN,
        )
    }

    /// A browser session opened from the phone's app.
    fn open(&mut self) -> Held {
        let ticket = self.mint();
        held(self.redeem(&ticket, None).unwrap().unwrap().issued, true)
    }

    fn works(&mut self, held: &Held) -> bool {
        match self.c.read(held.credential(), SOURCE, |a| a.admin()) {
            Ok(()) => true,
            Err(Error::Rule("unauthenticated")) => false,
            Err(error) => panic!("unexpected refusal: {error}"),
        }
    }

    fn owner<T>(&mut self, f: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> T {
        self.c.authorized(Credential::Owner, "unix", f).unwrap()
    }

    fn set_role(&mut self, role: Role) {
        let person = self.person.clone();
        self.owner(|a| {
            let version = u64::from(a.user(&person)?.version);
            a.put_user(&person, Condition::Match(version), put(role))
        });
    }

    /// An email sender, so account emails can be made.
    fn sender(&mut self) {
        let channel = id().unwrap();
        self.owner(|a| {
            a.tx.execute(
                "INSERT INTO control_items VALUES('notification_channel',?,1,'{\"type\":\"email\"}')",
                [channel.as_str()],
            )?;
            a.set_account_email_sender(Some(channel.clone()))
        });
    }

    fn reset_password(&mut self) {
        self.sender();
        let link = self.c.reset_password(EMAIL, SOURCE).unwrap().unwrap();
        self.c
            .complete_password(
                CompletePassword {
                    token: link.token,
                    password: PASSWORD.to_owned().into(),
                    name: "Reset browser".into(),
                },
                SOURCE,
            )
            .unwrap();
    }

    fn removals(&self, id: &Id) -> i64 {
        self.c
            .db
            .query_row(
                "SELECT count(*) FROM control_journal, json_each(changes) e
                 WHERE json_extract(e.value,'$.op')='remove' AND json_extract(e.value,'$.id')=?",
                [id.as_str()],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// Everything rule 6 says ends a session, by name.
const CAUSES: [&str; 6] = [
    "device revoked",
    "device signed out",
    "account removed",
    "demoted",
    "password set",
    "password reset",
];

impl Fixture {
    fn cause(&mut self, cause: &str) {
        let (person, phone) = (self.person.clone(), self.phone.id.clone());
        match cause {
            "device revoked" => {
                self.owner(|a| a.revoke(Collection::Devices, &phone));
            }
            "device signed out" => self
                .c
                .authorized(self.phone.credential(), SOURCE, |a| a.logout())
                .unwrap(),
            "account removed" => {
                self.owner(|a| {
                    let version = u64::from(a.user(&person)?.version);
                    a.delete_user(&person, Condition::Match(version))
                });
            }
            "demoted" => self.set_role(Role::Viewer),
            "password set" => {
                self.owner(|a| a.set_password(&person, &PASSWORD.to_owned().into()));
            }
            "password reset" => self.reset_password(),
            other => panic!("no such cause: {other}"),
        }
    }
}

fn unauthenticated<T>(result: Result<T>) -> bool {
    matches!(result, Err(Error::Rule("unauthenticated")))
}
fn forbidden<T>(result: Result<T>) -> bool {
    matches!(result, Err(Error::Rule("forbidden")))
}

#[test]
fn only_an_admins_device_may_ask_with_its_bearer_secret() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    let receipt = id().unwrap();
    let key = f.owner(|a| {
        a.key(
            IssueKey {
                user_id: person.clone(),
                name: "Fixture key".into(),
                expires_us: None,
                grants: vec![],
            },
            Receipt {
                key: &receipt,
                method: "POST",
                target: "/v0/keys",
                content_type: "",
                body: b"",
            },
        )
    });
    let key = Held {
        id: key.item.id,
        secret: key.token.unwrap().expose().to_owned(),
        cookie: false,
    };
    let viewer = id().unwrap();
    f.owner(|a| {
        a.put_user(
            &viewer,
            Condition::Create,
            PutUser {
                email: None,
                ..put(Role::Viewer)
            },
        )
    });
    let viewer = device(&mut f.c, &viewer, Delivery::Bearer);
    for (name, credential) in [
        ("cookie", browser.credential()),
        ("app-opened session", opened.credential()),
        ("key", key.credential()),
        ("viewer", viewer.credential()),
        ("owner's socket", Credential::Owner),
    ] {
        assert!(
            forbidden(f.mint_with(credential)),
            "{name} was given a ticket"
        );
    }
    let nobody = Credential::Token {
        value: "nobody.nothing",
        cookie: false,
    };
    assert!(unauthenticated(f.mint_with(nobody)));
    assert!(f.c.app_tickets.0.is_empty());
    f.mint();
}

#[test]
fn an_app_ticket_works_once_until_it_expires_or_the_device_asks_again() {
    let mut f = Fixture::new();
    let first = f.mint();
    assert!(first.expose().starts_with("app."));
    let second = f.mint();
    assert!(unauthenticated(f.redeem(&first, None)));
    assert!(f.redeem(&second, None).unwrap().is_some());
    assert!(unauthenticated(f.redeem(&second, None)));

    let (last, expires) =
        f.c.mint_browser_ticket(f.phone.credential(), SOURCE, ORIGIN)
            .unwrap();
    let key = f.c.digest_key.clone();
    let pool = &mut f.c.app_tickets;
    assert!(pool.find(&key, &last, expires - 1).unwrap().is_some());
    assert!(pool.find(&key, &last, expires).unwrap().is_none());
    assert!((expires - now_us().unwrap()) <= MINUTE);
}

#[test]
fn a_full_pool_refuses_and_drops_no_other_devices_ticket() {
    let mut f = Fixture::new();
    let mine = f.mint();
    let person = f.person.clone();
    let mut others = vec![];
    for _ in 1..APP_LIMIT {
        let other = device(&mut f.c, &person, Delivery::Bearer);
        others.push(f.mint_with(other.credential()).unwrap());
    }
    let late = device(&mut f.c, &person, Delivery::Bearer);
    assert!(matches!(
        f.mint_with(late.credential()),
        Err(Error::Rule("rate_limited"))
    ));
    // A device that holds a place may still replace its own.
    let again = f.mint();
    assert!(unauthenticated(f.redeem(&mine, None)));
    for ticket in others.iter().chain([&again]) {
        assert!(f.redeem(ticket, None).unwrap().is_some());
    }
}

#[test]
fn a_device_may_ask_ten_times_a_minute() {
    let mut f = Fixture::new();
    for _ in 0..APP_PER_MINUTE {
        f.mint();
    }
    assert!(matches!(
        f.mint_with(Credential::Token {
            value: &f.phone.secret.clone(),
            cookie: false
        }),
        Err(Error::Throttled(1..=60))
    ));
    let person = f.person.clone();
    let other = device(&mut f.c, &person, Delivery::Bearer);
    f.mint_with(other.credential()).unwrap();
}

#[test]
fn the_owners_tickets_and_the_apps_tickets_do_not_push_each_other_out() {
    let mut f = Fixture::new();
    let app = f.mint();
    let owners: Vec<_> = (0..LIMIT)
        .map(|_| f.c.mint_local_ticket().unwrap().0)
        .collect();
    let person = f.person.clone();
    for _ in 0..LIMIT + 1 {
        let other = device(&mut f.c, &person, Delivery::Bearer);
        f.mint_with(other.credential()).unwrap();
    }
    for ticket in owners.iter().chain([&app]) {
        assert!(f.redeem(ticket, None).unwrap().is_some());
    }
}

#[test]
fn an_app_ticket_works_only_at_the_origin_it_was_asked_at() {
    let mut f = Fixture::new();
    let ticket = f.mint();
    assert!(unauthenticated(f.c.redeem_local_ticket(
        ticket.clone(),
        "Fixture browser".into(),
        SOURCE,
        None,
        "https://other.example.test",
    )));
    assert!(unauthenticated(f.redeem(&ticket, None)), "it was used up");
}

#[test]
fn whatever_ends_a_session_also_ends_a_waiting_ticket() {
    for cause in CAUSES {
        let mut f = Fixture::new();
        let ticket = f.mint();
        f.cause(cause);
        assert!(unauthenticated(f.redeem(&ticket, None)), "{cause}");
    }
    let mut f = Fixture::new();
    let ticket = f.mint();
    f.set_role(Role::Viewer);
    f.set_role(Role::Admin);
    assert!(unauthenticated(f.redeem(&ticket, None)), "promoted again");
}

#[test]
fn an_opened_session_ends_with_its_cause_and_is_journaled_once() {
    for cause in CAUSES {
        let mut f = Fixture::new();
        let opened = f.open();
        assert!(f.works(&opened), "{cause}");
        f.cause(cause);
        assert!(!f.works(&opened), "{cause}");
        assert_eq!(f.removals(&opened.id), 1, "{cause}");
    }
}

#[test]
fn a_password_change_keeps_devices_and_browsers_that_signed_in_themselves() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    f.cause("password set");
    assert!(!f.works(&opened));
    assert!(f.works(&browser));
    f.mint();
}

#[test]
fn promoting_a_demoted_account_does_not_bring_its_session_back() {
    let mut f = Fixture::new();
    let opened = f.open();
    f.set_role(Role::Viewer);
    f.set_role(Role::Admin);
    assert!(!f.works(&opened));
}

#[test]
fn an_ordinary_request_checks_the_parent_and_the_role() {
    for change in [
        "UPDATE control_tokens SET expires=1 WHERE id=?",
        "DELETE FROM control_tokens WHERE id=?",
        "UPDATE control_tokens SET user_id='someone else' WHERE id=?",
        "UPDATE control_tokens SET cookie=1 WHERE id=?",
        "UPDATE control_items SET value=NULL WHERE kind='device' AND id=?",
    ] {
        let mut f = Fixture::new();
        let opened = f.open();
        f.c.db.execute(change, [f.phone.id.as_str()]).unwrap();
        assert!(!f.works(&opened), "{change}");
    }
    let mut f = Fixture::new();
    let opened = f.open();
    f.c.db
        .execute(
            "UPDATE control_items SET value=json_set(value,'$.role','viewer') WHERE kind='user' AND id=?",
            [f.person.as_str()],
        )
        .unwrap();
    assert!(!f.works(&opened), "no longer an admin");
}

#[test]
fn an_open_socket_is_told_when_the_parent_expires() {
    let mut f = Fixture::new();
    let opened = f.open();
    let soon = now_us().unwrap() + MINUTE;
    f.c.db
        .execute(
            "UPDATE control_tokens SET expires=? WHERE id=?",
            params![soon, f.phone.id.as_str()],
        )
        .unwrap();
    let deadline =
        f.c.recheck(opened.credential(), SOURCE, |a| Ok(a.expires_us()))
            .unwrap();
    assert_eq!(deadline, Some(soon));
}

#[test]
fn an_opened_session_lasts_twelve_hours_and_names_its_device() {
    let mut f = Fixture::new();
    let ticket = f.mint();
    let item = f
        .redeem(&ticket, None)
        .unwrap()
        .unwrap()
        .issued
        .response
        .item;
    let row: (i64, String) =
        f.c.db
            .query_row(
                "SELECT t.expires,o.parent FROM control_tokens t JOIN control_opened_sessions o ON o.id=t.id WHERE t.id=?",
                [item.id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
    let made = i64::from(item.value.created_us);
    assert_eq!(row.0 - made, 12 * 60 * MINUTE);
    assert_eq!(i64::from(item.value.expires_us.unwrap()), row.0);
    assert_eq!(row.1, f.phone.id.as_str());
    assert_eq!(item.value.parent_id, Some(f.phone.id.clone()));
}

#[test]
fn a_signed_in_browser_keeps_its_session_and_another_accounts_is_refused() {
    let mut f = Fixture::new();
    let (person, owner) = (f.person.clone(), f.owner.clone());
    let same = device(&mut f.c, &person, Delivery::Cookie);
    let other = device(&mut f.c, &owner, Delivery::Cookie);
    let count = |f: &Fixture| -> i64 {
        f.c.db
            .query_row("SELECT count(*) FROM control_tokens", [], |r| r.get(0))
            .unwrap()
    };
    let before = count(&f);

    let ticket = f.mint();
    assert!(f.redeem(&ticket, Some(&same)).unwrap().is_none());
    assert!(unauthenticated(f.redeem(&ticket, None)), "it was used up");

    let ticket = f.mint();
    assert!(matches!(
        f.redeem(&ticket, Some(&other)),
        Err(Error::Rule("signed_in_as_another"))
    ));
    assert!(unauthenticated(f.redeem(&ticket, None)), "it was used up");
    assert!(f.works(&same) && f.works(&other));
    assert_eq!(count(&f), before);
}

#[test]
fn an_opened_session_is_refused_what_would_outlast_it() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    let spare = id().unwrap();
    f.sender();
    type Operation = fn(&mut Authorized<'_>, &Id, &Id, Receipt<'_>) -> Result<()>;
    let operations: [(&str, Operation); 8] = [
        ("pair", |a, person, _, r| a.pair(person, r).map(drop)),
        ("key", |a, person, _, r| {
            a.key(
                IssueKey {
                    user_id: person.clone(),
                    name: "Fixture key".into(),
                    expires_us: None,
                    grants: vec![],
                },
                r,
            )
            .map(drop)
        }),
        ("create a person", |a, _, spare, _| {
            let person = PutUser {
                email: None,
                ..put(Role::Admin)
            };
            a.put_user(spare, Condition::Create, person).map(drop)
        }),
        ("change a person", |a, _, spare, _| {
            let person = PutUser {
                email: None,
                ..put(Role::Viewer)
            };
            a.put_user(spare, Condition::Match(1), person).map(drop)
        }),
        ("remove a person", |a, _, spare, _| {
            a.delete_user(spare, Condition::Match(2)).map(drop)
        }),
        ("setup email", |a, person, _, _| {
            a.setup_password(person).map(drop)
        }),
        ("account email sender", |a, _, _, _| {
            a.set_account_email_sender(None)
        }),
        ("set a password", |a, person, _, _| {
            a.set_password(person, &PASSWORD.to_owned().into())
        }),
    ];
    for (name, operation) in operations {
        for (held, allowed) in [(&opened, false), (&browser, true)] {
            let key = id().unwrap();
            let receipt = Receipt {
                key: &key,
                method: "POST",
                target: name,
                content_type: "",
                body: b"",
            };
            let answer = f.c.authorized(held.credential(), SOURCE, |a| {
                operation(a, &person, &spare, receipt)
            });
            if allowed {
                assert!(answer.is_ok(), "{name}: {answer:?}");
            } else {
                assert!(
                    matches!(answer, Err(Error::Rule("full_sign_in_required"))),
                    "{name}: {answer:?}"
                );
            }
        }
    }
}

#[test]
fn an_opened_session_sets_up_no_channel_and_keeps_the_one_that_sends_account_emails() {
    use crate::notifications::ChannelWrite;
    use sw_api::ChannelType;
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    f.sender();
    let sender = f.owner(|a| a.account_email_sender()).unwrap();
    let other = id().unwrap();
    f.owner(|a| {
        a.tx.execute(
            "INSERT INTO control_items VALUES('notification_channel',?,1,'{\"type\":\"webhook\"}')",
            [other.as_str()],
        )?;
        Ok(())
    });
    let fresh = id().unwrap();
    let refused = |answer: Result<()>| matches!(answer, Err(Error::Rule("full_sign_in_required")));
    type Operation = fn(&mut Authorized<'_>, &Id, Condition) -> Result<()>;
    let write: Operation = |a, id, c| {
        let write = ChannelWrite {
            name: "Fixture channel",
            channel_type: ChannelType::Webhook,
            settings: None,
            same_email_login_as: None,
        };
        a.put_channel(id, c, write).map(drop)
    };
    let prepare: Operation = |a, id, c| a.channel_write_reference(id, c).map(drop);
    let delete: Operation = |a, id, c| a.delete_channel(id, c).map(drop);
    for (name, operation, channel, condition, expected) in [
        ("prepare new", prepare, &fresh, Condition::Create, true),
        ("prepare", prepare, &other, Condition::Match(1), true),
        ("create", write, &fresh, Condition::Create, true),
        ("change", write, &other, Condition::Match(1), true),
        ("change sender", write, &sender, Condition::Match(1), true),
        ("remove", delete, &other, Condition::Match(1), false),
        ("remove sender", delete, &sender, Condition::Match(1), true),
    ] {
        for (held, expected) in [(&opened, expected), (&browser, false)] {
            let answer = f.c.authorized(held.credential(), SOURCE, |a| {
                operation(a, channel, condition)
            });
            assert_eq!(refused(answer), expected, "{name}");
        }
    }
}

#[test]
fn an_opened_session_may_still_revoke_devices() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let other = device(&mut f.c, &person, Delivery::Bearer);
    let opened = f.open();
    f.c.authorized(opened.credential(), SOURCE, |a| {
        a.revoke(Collection::Devices, &other.id)
    })
    .unwrap();
    let phone = f.phone.id.clone();
    f.c.authorized(opened.credential(), SOURCE, |a| {
        a.revoke(Collection::Devices, &phone)
    })
    .unwrap();
    assert!(!f.works(&opened), "it ended with its own device");
}

#[test]
fn each_kind_of_ticket_counts_its_failures_apart() {
    for (guess, blocked, open) in [
        (format!("app.{}", "A".repeat(43)), true, false),
        ("A".repeat(43), false, true),
    ] {
        let mut f = Fixture::new();
        for n in 0..20 {
            let answer = f.redeem(&guess.clone().into(), None);
            if n < 19 {
                assert!(unauthenticated(answer));
            } else {
                assert!(matches!(answer, Err(Error::Throttled(_))));
            }
        }
        let app = f.mint();
        let owners = f.c.mint_local_ticket().unwrap().0;
        assert_eq!(
            matches!(f.redeem(&app, None), Err(Error::Throttled(_))),
            blocked
        );
        assert_eq!(
            matches!(f.redeem(&owners, None), Err(Error::Throttled(_))),
            open
        );
        assert_eq!(
            matches!(
                f.c.start_password_sign_in(EMAIL, SOURCE, Place::Home),
                Err(Error::Throttled(_))
            ),
            open
        );
    }
}

#[test]
fn asking_for_a_ticket_clears_expired_sessions_and_leaves_waiting_tickets() {
    let mut f = Fixture::new();
    let expired = f.open();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    f.c.db
        .execute("UPDATE control_tokens SET expires=1 WHERE cookie=1", [])
        .unwrap();
    let waiting = f.mint();
    let other = device(&mut f.c, &person, Delivery::Bearer);
    f.mint_with(other.credential()).unwrap();
    assert_eq!(f.removals(&expired.id), 1);
    assert_eq!(f.removals(&browser.id), 0, "not an app's session");
    assert!(f.redeem(&waiting, None).unwrap().is_some());
}

#[test]
fn starting_the_server_clears_opened_sessions_and_nothing_else() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    f.c = Control::open(f.root.path()).unwrap();
    assert!(f.works(&opened), "another connection is not a start");
    f.c.clear_opened_sessions().unwrap();
    assert!(!f.works(&opened));
    assert_eq!(f.removals(&opened.id), 1);
    assert!(f.works(&browser));
    f.mint();
}

#[test]
fn an_existing_database_keeps_every_device() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    f.c.db
        .execute_batch(
            "DROP TRIGGER control_opened_session_deleted; DROP TABLE control_opened_sessions",
        )
        .unwrap();
    f.c = Control::open(f.root.path()).unwrap();
    assert!(f.works(&browser));
    let opened = f.open();
    assert!(f.works(&opened));
}

#[test]
fn an_older_server_refuses_an_opened_session_and_still_issues_devices() {
    /// The device metadata as an older server reads it.
    #[derive(serde::Deserialize)]
    struct Older {
        user_id: Id,
        expires_us: Option<sw_api::TimeUs>,
        grants: Option<Vec<sw_api::Grant>>,
    }
    // Its check of a presented secret: the row by the secret's prefix, then the verifier.
    fn older_accepts(c: &Control, held: &Held) -> bool {
        let (prefix, _) = held.secret.split_once('.').unwrap();
        let (verifier, cookie): (Vec<u8>, bool) =
            c.db.query_row(
                "SELECT verifier,cookie FROM control_tokens WHERE id=?",
                [prefix],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let expected = mac(&c.digest_key, &[b"token", held.secret.as_bytes()]).unwrap();
        verifier == expected && cookie == held.cookie
    }
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    assert!(older_accepts(&f.c, &browser) && older_accepts(&f.c, &f.phone));
    assert!(!older_accepts(&f.c, &opened));

    let metadata: String =
        f.c.db
            .query_row(
                "SELECT value FROM control_items WHERE kind='device' AND id=?",
                [opened.id.as_str()],
                |r| r.get(0),
            )
            .unwrap();
    let metadata: Older = serde_json::from_str(&metadata).unwrap();
    assert_eq!(metadata.user_id, person);
    assert!(metadata.expires_us.is_some() && metadata.grants.is_none());

    // Its insert names no columns.
    let issued = id().unwrap();
    f.c.db
        .execute(
            "INSERT INTO control_tokens VALUES(?,?,?,?,?,?,?,?)",
            params![
                issued.as_str(),
                [7u8; 32],
                issued.as_str(),
                "device",
                person.as_str(),
                None::<i64>,
                None::<i64>,
                false
            ],
        )
        .unwrap();
}

#[test]
fn an_opened_session_needs_its_row_in_both_tables() {
    let mut f = Fixture::new();
    let person = f.person.clone();
    let browser = device(&mut f.c, &person, Delivery::Cookie);
    let opened = f.open();
    f.c.db
        .execute(
            "INSERT INTO control_opened_sessions VALUES(?,?)",
            [browser.id.as_str(), f.phone.id.as_str()],
        )
        .unwrap();
    assert!(!f.works(&browser), "an ordinary session with a parent");
    f.c.db
        .execute("DELETE FROM control_opened_sessions", [])
        .unwrap();
    assert!(!f.works(&opened), "an opened session without one");
    assert!(f.works(&browser));

    // An older server deletes only the token's row.
    let opened = f.open();
    f.c.db
        .execute(
            "DELETE FROM control_tokens WHERE id=?",
            [opened.id.as_str()],
        )
        .unwrap();
    let left: i64 =
        f.c.db
            .query_row("SELECT count(*) FROM control_opened_sessions", [], |r| {
                r.get(0)
            })
            .unwrap();
    assert_eq!(left, 0);
    assert!(!f.works(&opened));
}

#[test]
fn a_change_from_another_connection_ends_a_waiting_ticket() {
    for cause in CAUSES
        .into_iter()
        .chain(["demoted and promoted", "renamed"])
    {
        let mut f = Fixture::new();
        let ticket = f.mint();
        let mut own = Control::open(f.root.path()).unwrap();
        std::mem::swap(&mut f.c, &mut own);
        match cause {
            "demoted and promoted" => {
                f.set_role(Role::Viewer);
                f.set_role(Role::Admin);
            }
            "renamed" => f.set_role(Role::Admin),
            cause => f.cause(cause),
        }
        std::mem::swap(&mut f.c, &mut own);
        assert!(unauthenticated(f.redeem(&ticket, None)), "{cause}");
    }
}

#[test]
fn a_change_that_is_refused_leaves_a_waiting_ticket() {
    let mut f = Fixture::new();
    let ticket = f.mint();
    let person = f.person.clone();
    let refused = f.c.authorized(Credential::Owner, "unix", |a| {
        let version = u64::from(a.user(&person)?.version);
        let viewer = PutUser {
            email: Some("not an address".into()),
            ..put(Role::Viewer)
        };
        a.put_user(&person, Condition::Match(version), viewer)
    });
    assert_eq!(refused.unwrap_err().reason(), Some("invalid_email"));
    assert!(f.redeem(&ticket, None).unwrap().is_some());
}

#[test]
fn the_wait_is_until_the_first_of_the_last_minutes_ten_is_a_minute_old() {
    let mut asked = Asked::default();
    let (device, other) = (id().unwrap(), id().unwrap());
    let start = 1_000_000_000;
    for n in 0..10 {
        asked.count(&device, start + n * SECOND).unwrap();
    }
    let at_limit = asked.count(&device, start + 10 * SECOND);
    assert!(matches!(at_limit, Err(Error::Throttled(50))));
    asked.count(&other, start + 10 * SECOND).unwrap();
    asked.count(&device, start + MINUTE).unwrap();
    let again = asked.count(&device, start + MINUTE);
    assert!(matches!(again, Err(Error::Throttled(1))));
}

#[test]
fn ten_a_minute_holds_while_every_attempts_row_is_taken() {
    let mut f = Fixture::new();
    let soon = now_us().unwrap() + MINUTE;
    f.c.db
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?)
             INSERT INTO control_source_attempts SELECT 'fixture:'||i,1,1,? FROM n",
            params![access::ATTEMPT_ROWS, soon],
        )
        .unwrap();
    for _ in 0..APP_PER_MINUTE {
        f.mint();
    }
    let phone = f.phone.secret.clone();
    let asked = f.mint_with(Credential::Token {
        value: &phone,
        cookie: false,
    });
    assert!(matches!(asked, Err(Error::Throttled(1..=60))));
}

#[test]
fn a_ticket_is_never_written_to_the_database() {
    let mut f = Fixture::new();
    let ticket = f.mint();
    f.redeem(&ticket, None).unwrap().unwrap();
    f.c.db
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let written = std::fs::read(f.root.path().join("config.db")).unwrap();
    let body = ticket.expose().trim_start_matches(APP_PREFIX).as_bytes();
    assert!(!written.windows(body.len()).any(|bytes| bytes == body));
    let receipts: i64 =
        f.c.db
            .query_row("SELECT count(*) FROM control_receipts", [], |r| r.get(0))
            .unwrap();
    assert_eq!(receipts, 0);
}
