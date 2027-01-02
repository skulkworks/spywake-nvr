use super::*;
use std::sync::{Arc, Barrier};
use sw_api::{Delivery, Id, IssuedToken, Redeem};

fn action(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/pairings/redeem",
        content_type: "application/json",
        body: b"one exact body",
    }
}
fn bootstrap(c: &mut Control) -> Redeem {
    let (code, _) = c
        .authorized(Credential::Owner, "local", |a| a.bootstrap())
        .unwrap();
    Redeem {
        code,
        name: "Test client".into(),
        delivery: Delivery::Bearer,
    }
}
fn bearer(t: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: t.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

#[test]
fn migration_keeps_legacy_rows_and_installation_identity() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = Connection::open(dir.path().join("config.db")).unwrap();
    legacy.execute_batch("CREATE TABLE cameras(id TEXT PRIMARY KEY,value TEXT,secret TEXT); INSERT INTO cameras VALUES('gate','old TOML','login-ref');").unwrap();
    drop(legacy);
    let c = Control::open(dir.path()).unwrap();
    let id = c.installation().clone();
    drop(c);
    let c = Control::open(dir.path()).unwrap();
    assert_eq!(&id, c.installation());
    assert_eq!(
        c.db.query_row("SELECT secret FROM cameras WHERE id='gate'", [], |r| r
            .get::<_, String>(
            0
        ))
        .unwrap(),
        "login-ref"
    );
}

#[test]
fn concurrent_redeem_issues_once_and_logout_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let key = id().unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        let mut threads = vec![];
        for _ in 0..2 {
            let mut conn = Control::open(dir.path()).unwrap();
            let input = input.clone();
            let b = barrier.clone();
            let key = &key;
            threads.push(scope.spawn(move || {
                b.wait();
                conn.redeem(input, action(key), "local")
            }));
        }
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(Error::Rule("already_issued"))))
            .count(),
        1
    );
    let token = results.into_iter().find_map(Result::ok).unwrap().response;
    let mut changed = action(&key);
    changed.body = b"same logical action, different bytes";
    assert!(matches!(
        c.redeem(input, changed, "local"),
        Err(Error::Rule("idempotency_mismatch"))
    ));
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    c.authorized(bearer(&token), "local", |a| {
        a.admin()?;
        a.logout()
    })
    .unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    assert!(matches!(
        c.authorized(bearer(&token), "local", |a| a.admin()),
        Err(Error::Rule("unauthenticated"))
    ));
    assert!(matches!(
        c.authorized(Credential::Owner, "local", |a| a.bootstrap()),
        Err(Error::Rule("already_issued"))
    ));
}

#[test]
fn cookie_delivery_requires_cookie_and_idle_expiry_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let mut input = bootstrap(&mut c);
    input.delivery = Delivery::Cookie;
    let issued = c.redeem(input, action(&id().unwrap()), "local").unwrap();
    assert!(issued.response.token.is_none());
    let secret = issued.cookie.unwrap();
    let auth = |cookie| Credential::Token {
        value: secret.expose(),
        cookie,
    };
    assert!(c.authorized(auth(false), "local", |a| a.admin()).is_err());
    c.authorized(auth(true), "local", |a| a.admin()).unwrap();
    c.db.execute("UPDATE control_tokens SET idle_since=0", [])
        .unwrap();
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert!(matches!(
        c.authorized(auth(true), "local", |a| a.admin()),
        Err(Error::Rule("unauthenticated"))
    ));
}

#[test]
fn account_and_source_limit_invalid_verifiers() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let issued = c.redeem(input, action(&id().unwrap()), "local").unwrap();
    let bad = format!("{}.invalid", issued.response.item.id.as_str());
    for n in 0..10 {
        assert!(matches!(
            c.authorized(
                Credential::Token {
                    value: &bad,
                    cookie: false
                },
                &n.to_string(),
                |a| a.admin()
            ),
            Err(Error::Rule("unauthenticated"))
        ));
    }
    // Other sources' failures against the account answer further bad guesses with 429 but never refuse the valid secret.
    assert!(matches!(
        c.authorized(
            Credential::Token {
                value: &bad,
                cookie: false
            },
            "another",
            |a| a.admin()
        ),
        Err(Error::Rule("rate_limited"))
    ));
    c.authorized(bearer(&issued.response), "elsewhere", |a| a.admin())
        .unwrap();
}

#[test]
fn full_attempts_table_never_refuses_valid_credentials_from_a_new_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let owner = device.item.value.user_id.clone();
    let invite = c
        .authorized(bearer(&device), "setup", |a| {
            a.pair(&owner, action(&id().unwrap()))
        })
        .unwrap()
        .0;
    let cookie = c
        .redeem(
            Redeem {
                code: invite,
                name: "Browser".into(),
                delivery: Delivery::Cookie,
            },
            action(&id().unwrap()),
            "setup",
        )
        .unwrap()
        .cookie
        .unwrap();
    let key = c
        .authorized(bearer(&device), "setup", |a| {
            a.key(
                sw_api::IssueKey {
                    user_id: owner.clone(),
                    name: "Integration".into(),
                    expires_us: None,
                    grants: vec![],
                },
                action(&id().unwrap()),
            )
        })
        .unwrap();
    // A bogus token from each of 8,192 distinct sources fills the table.
    for n in 0..8192 {
        let source = format!("2001:db8::{n:x}");
        assert!(matches!(
            c.authorized(
                Credential::Token {
                    value: "no.such-token",
                    cookie: false
                },
                &source,
                |_| Ok(())
            ),
            Err(Error::Rule("unauthenticated"))
        ));
    }
    let rows = |c: &Control| {
        c.db.query_row("SELECT COUNT(*) FROM control_source_attempts", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(rows(&c), 8192);
    let fresh = "198.51.100.7";
    c.authorized(bearer(&device), fresh, |a| a.admin()).unwrap();
    c.authorized(bearer(&key), fresh, |_| Ok(())).unwrap();
    c.authorized(
        Credential::Token {
            value: cookie.expose(),
            cookie: true,
        },
        fresh,
        |a| a.admin(),
    )
    .unwrap();
    // A source that exhausted its own allowance is still refused, valid secret or not, and the table stays bounded.
    let noisy = "198.51.100.8";
    for _ in 0..10 {
        assert!(matches!(
            c.authorized(
                Credential::Token {
                    value: "no.such-token",
                    cookie: false
                },
                noisy,
                |_| Ok(())
            ),
            Err(Error::Rule("unauthenticated"))
        ));
    }
    assert!(matches!(
        c.authorized(
            Credential::Token {
                value: "no.such-token",
                cookie: false
            },
            noisy,
            |_| Ok(())
        ),
        Err(Error::Rule("rate_limited"))
    ));
    assert!(matches!(
        c.authorized(bearer(&device), noisy, |_| Ok(())),
        Err(Error::Rule("rate_limited"))
    ));
    assert_eq!(rows(&c), 8192);
}

#[test]
fn bogus_redemptions_add_no_invitation_rows_and_share_one_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let mut refused = 0;
    for n in 0..200 {
        let attempt = c.redeem(
            Redeem {
                code: format!("bogus-code-{n}").into(),
                name: "Guess".into(),
                delivery: Delivery::Bearer,
            },
            action(&id().unwrap()),
            &format!("192.0.2.{}", n % 250),
        );
        match attempt {
            Err(Error::Rule("unauthenticated")) => {}
            Err(Error::Rule("rate_limited")) => refused += 1,
            _ => panic!("bogus code redeemed"),
        }
    }
    assert_eq!(refused, 200 - 120);
    assert_eq!(
        c.db.query_row(
            "SELECT COUNT(*) FROM control_target_attempts WHERE bucket LIKE 'invite:%'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

/// In this order: exhaust an invitation, a source and the overall redemption ceiling, then
/// send a bogus token from each of 8,192 more sources. None of the throttles may be pushed out.
#[test]
fn many_sources_cannot_push_out_active_throttles_or_the_redemption_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let owner = device.item.value.user_id.clone();
    let code = c
        .authorized(bearer(&device), "setup", |a| {
            a.pair(&owner, action(&id().unwrap()))
        })
        .unwrap()
        .0;
    let redeem = |c: &mut Control, code: &str, source: &str| {
        c.redeem(
            Redeem {
                code: code.to_string().into(),
                name: "Guess".into(),
                delivery: Delivery::Bearer,
            },
            action(&id().unwrap()),
            source,
        )
        .map(|_| ())
    };
    // The invitation: redeemed once, then four failed reuses from other sources reach its limit of five.
    redeem(&mut c, code.expose(), "192.0.2.1").unwrap();
    for n in 2..6 {
        assert!(redeem(&mut c, code.expose(), &format!("192.0.2.{n}")).is_err());
    }
    // One source exhausts its sign-in allowance.
    let noisy = "198.51.100.8";
    let bogus = || Credential::Token {
        value: "no.such-token",
        cookie: false,
    };
    for _ in 0..10 {
        assert!(matches!(
            c.authorized(bogus(), noisy, |_| Ok(())),
            Err(Error::Rule("unauthenticated"))
        ));
    }
    // The overall ceiling: 120 redemption attempts this minute, five of them made above.
    for n in 0..115 {
        let _ = redeem(&mut c, &format!("bogus-{n}"), &format!("203.0.113.{n}"));
    }
    assert!(matches!(
        redeem(&mut c, "bogus-next", "203.0.113.200"),
        Err(Error::Rule("rate_limited"))
    ));
    // Then a bogus token from each of 8,192 distinct sources.
    for n in 0..8192 {
        let _ = c.authorized(bogus(), &format!("2001:db8::{n:x}"), |_| Ok(()));
    }
    assert!(matches!(
        c.authorized(bearer(&device), noisy, |_| Ok(())),
        Err(Error::Rule("rate_limited"))
    ));
    assert!(matches!(
        redeem(&mut c, "bogus-after", "203.0.113.201"),
        Err(Error::Rule("rate_limited"))
    ));
    let invite: i32 =
        c.db.query_row(
            "SELECT max(attempts) FROM control_target_attempts WHERE bucket LIKE 'invite:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(invite >= 5, "{invite}");
    let rows =
        c.db.query_row("SELECT COUNT(*) FROM control_source_attempts", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    assert!(rows <= 8192);
}

/// A source table full of buckets at their limit evicts none of them; a new source's failure is then not recorded,
/// and a valid credential from it is still accepted.
#[test]
fn a_table_full_of_throttled_sources_records_no_new_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let later = now_us().unwrap() + 30_000_000;
    c.db.execute("DELETE FROM control_source_attempts", [])
        .unwrap();
    c.db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<8191)
         INSERT INTO control_source_attempts SELECT 'auth:full-'||i,10,10,? FROM n",
        [later],
    )
    .unwrap();
    let fresh = "198.51.100.9";
    assert!(matches!(
        c.authorized(
            Credential::Token {
                value: "no.such-token",
                cookie: false
            },
            fresh,
            |_| Ok(())
        ),
        Err(Error::Rule("unauthenticated"))
    ));
    let (rows, throttled, recorded): (i64, i64, i64) = c
        .db
        .query_row(
            "SELECT COUNT(*), SUM(attempts>=max_attempts), SUM(bucket=?) FROM control_source_attempts",
            [format!("auth:{fresh}")],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((rows, throttled, recorded), (8192, 8192, 0));
    c.authorized(bearer(&device), fresh, |a| a.admin()).unwrap();
}

#[test]
fn last_admin_version_and_retirement_are_atomic() {
    use sw_api::{PutUser, Role};
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let issued = c.redeem(input, action(&id().unwrap()), "local").unwrap();
    let owner = &issued.response.item.value.user_id;
    let other = id().unwrap();
    let viewer = || PutUser {
        email: None,
        name: "Viewer".into(),
        role: Role::Viewer,
        grants: vec![],
        can_switch_mode: None,
        may_send_links: None,
    };
    assert!(matches!(
        c.authorized(bearer(&issued.response), "local", |a| a
            .delete_user(owner, Condition::Match(1))),
        Err(Error::Rule("last_admin"))
    ));
    c.authorized(bearer(&issued.response), "local", |a| {
        a.put_user(&other, Condition::Create, viewer())
    })
    .unwrap();
    assert!(matches!(
        c.authorized(bearer(&issued.response), "local", |a| a.put_user(
            &other,
            Condition::Create,
            viewer()
        )),
        Err(Error::Stale(Some(1)))
    ));
    c.authorized(bearer(&issued.response), "local", |a| {
        a.delete_user(&other, Condition::Match(1))
    })
    .unwrap();
    assert!(matches!(
        c.authorized(bearer(&issued.response), "local", |a| a.put_user(
            &other,
            Condition::Create,
            viewer()
        )),
        Err(Error::Rule("retired_id"))
    ));
}

#[test]
fn skipped_history_is_acknowledged_only_by_a_checkpoint_for_a_slot_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let owner = device.item.value.user_id.clone();
    let (a, b): (Id, Id) = (id().unwrap(), id().unwrap());
    let camera = |name: &str| serde_json::json!({"name":name,"enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(ResourceKind::Camera, &a, Condition::Create, camera("A"))?;
        x.put_resource(ResourceKind::Camera, &b, Condition::Create, camera("B"))
    })
    .unwrap();
    let key = c
        .authorized(bearer(&device), "setup", |x| {
            x.key(
                sw_api::IssueKey {
                    user_id: owner.clone(),
                    name: "A only".into(),
                    expires_us: None,
                    grants: vec![sw_api::PutGrant {
                        camera_id: a.clone(),
                        live: true,
                        playback: true,
                        sound: false,
                        talk: false,
                    }],
                },
                action(&id().unwrap()),
            )
        })
        .unwrap();
    let (generation, sent) = c
        .read(bearer(&key), "setup", |x| {
            Ok((x.generation()?, x.revision()?))
        })
        .unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(ResourceKind::Camera, &b, Condition::Match(1), camera("B2"))
    })
    .unwrap();
    let next = |c: &mut Control, scanned| {
        c.recheck(bearer(&key), "setup", |x| {
            x.next_event(&generation, sent, scanned)
        })
        .unwrap()
    };
    // Invisible history is skipped silently, however old it grows: only a checkpoint acknowledges it.
    let (event, scanned) = next(&mut c, sent);
    assert!(event.is_none() && scanned > sent);
    c.db.execute(
        "UPDATE control_journal SET created=created-43200000001 WHERE revision>?",
        [sent as i64],
    )
    .unwrap();
    assert!(next(&mut c, scanned).0.is_none());
    let created: i64 =
        c.db.query_row(
            "SELECT max(created) FROM control_journal WHERE revision>?",
            [sent as i64],
            |r| r.get(0),
        )
        .unwrap();
    let checkpoint = |c: &mut Control, slot| {
        c.recheck(bearer(&key), "setup", |x| {
            x.checkpoint(&generation, sent, scanned, slot)
        })
        .unwrap()
    };
    // A slot before the skipped history acknowledges nothing; one after it moves the cursor over it, with no changes.
    assert!(checkpoint(&mut c, created - 1).is_none());
    let Some(sw_api::Event::Transaction {
        previous,
        revision,
        changes,
        ..
    }) = checkpoint(&mut c, created)
    else {
        panic!("expected a checkpoint")
    };
    assert_eq!(
        (u64::from(previous), u64::from(revision), changes.len()),
        (sent, scanned, 0)
    );
}

#[test]
fn storage_survives_new_device_numbers_but_not_a_different_drive() {
    let dir = tempfile::tempdir().unwrap();
    let footage = tempfile::tempdir().unwrap();
    let root = footage.path().canonicalize().unwrap().join("drive");
    std::fs::create_dir(&root).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let location = id().unwrap();
    let storage = |name: &str| serde_json::json!({"name":name,"directory":root.to_str().unwrap(),"purpose":"footage","reserve_bytes":0});
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            storage("Drive"),
        )
    })
    .unwrap();
    // A reboot or replug gives the same drive new device numbers; an offline migration may have stored -1.
    c.db.execute("UPDATE control_volumes SET dev=-1,inode=-1", [])
        .unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Match(1),
            storage("Renamed"),
        )
    })
    .unwrap();
    let (dev, inode): (i64, i64) =
        c.db.query_row("SELECT dev,inode FROM control_volumes", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert!(dev != -1 && inode != -1, "identity numbers not refreshed");
    // A different, empty drive mounted at the same path is still refused.
    std::fs::rename(&root, root.with_file_name("old-drive")).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert!(matches!(
        c.authorized(bearer(&device), "setup", |x| {
            x.put_resource(
                ResourceKind::Storage,
                &location,
                Condition::Match(2),
                storage("Other"),
            )
        }),
        Err(Error::Invalid {
            reason: "markers_missing",
            ..
        })
    ));
}

/// At most one location holds the analysis stills, and `images_location` reads it with its stamp, which the
/// registration wrote into its directory.
#[test]
fn one_images_location_is_read_with_its_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let drives = tempfile::tempdir().unwrap();
    let base = drives.path().canonicalize().unwrap();
    let (first, second) = (base.join("images"), base.join("more-images"));
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let images = |root: &std::path::Path| serde_json::json!({"name":"Images","directory":root.to_str().unwrap(),"purpose":"images","reserve_bytes":7});
    assert_eq!(
        c.authorized(bearer(&device), "setup", |x| x.images_location())
            .unwrap(),
        None
    );
    let location = id().unwrap();
    let value = |root: &std::path::Path| {
        serde_json::from_value::<sw_api::PutStorage>(images(root)).unwrap()
    };
    c.authorized(bearer(&device), "setup", |x| {
        x.move_images_location(crate::recording::ImagesChange::Set {
            id: location.clone(),
            value: value(&first),
            adopt: false,
        })
    })
    .unwrap();
    let found = c
        .authorized(bearer(&device), "setup", |x| x.images_location())
        .unwrap()
        .unwrap();
    assert_eq!(
        (&found.id, found.directory.as_path(), found.reserve),
        (&location, first.as_path(), 7)
    );
    assert_eq!(
        std::fs::read_to_string(first.join(&found.stamp)).unwrap(),
        found.tag,
        "the stamp {} does not hold the tag",
        found.stamp
    );
    // A second images location is refused.
    assert!(matches!(
        c.authorized(bearer(&device), "setup", |x| {
            x.move_images_location(crate::recording::ImagesChange::Set {
                id: id().unwrap(),
                value: value(&second),
                adopt: false,
            })
        }),
        Err(Error::Invalid {
            reason: "purpose_taken",
            ..
        })
    ));
}

/// An `images` location is never added, moved or removed through the API or a configuration
/// import (409 `images_offline`, refused before its directory gets a sentinel); only the offline move changes it.
#[test]
fn an_images_location_is_not_added_moved_or_removed_through_the_api_or_an_import() {
    let dir = tempfile::tempdir().unwrap();
    let drives = tempfile::tempdir().unwrap();
    let base = drives.path().canonicalize().unwrap();
    let (first, second) = (base.join("images"), base.join("more-images"));
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let images = |root: &std::path::Path, name: &str| serde_json::json!({"name":name,"directory":root.to_str().unwrap(),"purpose":"images","reserve_bytes":0});
    let location = id().unwrap();
    let put = |c: &mut Control, value: serde_json::Value, condition: Condition| {
        c.authorized(bearer(&device), "setup", |x| {
            x.put_resource(ResourceKind::Storage, &location, condition, value)
        })
    };
    assert!(matches!(
        put(&mut c, images(&first, "Images"), Condition::Create),
        Err(Error::Rule("images_offline"))
    ));
    assert_eq!(
        std::fs::read_dir(&first).unwrap().count(),
        0,
        "a sentinel was written"
    );
    // A footage location cannot become the images location either.
    let footage = serde_json::json!({"name":"Disk","directory":first.to_str().unwrap(),"purpose":"footage","reserve_bytes":0});
    put(&mut c, footage, Condition::Create).unwrap();
    assert!(matches!(
        put(&mut c, images(&first, "Images"), Condition::Match(1)),
        Err(Error::Rule("images_offline"))
    ));
    // Nor through an import.
    let (version, text) = c
        .authorized(bearer(&device), "setup", |x| x.export_config())
        .unwrap();
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    doc["storage"].as_table_mut().unwrap().insert(
        id().unwrap().as_str().into(),
        toml::Value::try_from(images(&second, "Images")).unwrap(),
    );
    assert!(matches!(
        c.authorized(bearer(&device), "setup", |x| x.import_config(
            Condition::Match(u64::from(version)),
            &toml::to_string(&doc).unwrap()
        )),
        Err(Error::Rule("images_offline"))
    ));
    assert_eq!(
        std::fs::read_dir(&second).unwrap().count(),
        0,
        "a sentinel was written"
    );

    // The offline move sets it.
    let images_value = |root: &std::path::Path, name: &str| sw_api::PutStorage {
        name: name.to_owned(),
        directory: root.to_str().unwrap().to_owned(),
        purpose: sw_api::StoragePurpose::Images,
        reserve_bytes: 0u64.try_into().unwrap(),
    };
    let moved = id().unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.move_images_location(crate::recording::ImagesChange::Set {
            id: moved.clone(),
            value: images_value(&second, "Images"),
            adopt: false,
        })
    })
    .unwrap();
    let path = |c: &mut Control| {
        c.authorized(bearer(&device), "setup", |x| x.images_location())
            .unwrap()
            .map(|l| (l.id, l.directory))
    };
    assert_eq!(path(&mut c), Some((moved.clone(), second.clone())));
    // Through the API its name and reserve change, its directory does not, and it stays.
    let put_moved = |c: &mut Control, value: serde_json::Value| {
        c.authorized(bearer(&device), "setup", |x| {
            let version = x.resource(ResourceKind::Storage, &moved)?.version;
            x.put_resource(
                ResourceKind::Storage,
                &moved,
                Condition::Match(version.into()),
                value,
            )
        })
    };
    put_moved(&mut c, serde_json::json!({"name":"Stills","directory":second.to_str().unwrap(),"purpose":"images","reserve_bytes":5})).unwrap();
    let third = base.join("third");
    std::fs::create_dir(&third).unwrap();
    assert!(matches!(
        put_moved(&mut c, images(&third, "Stills")),
        Err(Error::Rule("images_offline"))
    ));
    assert_eq!(
        std::fs::read_dir(&third).unwrap().count(),
        0,
        "a sentinel was written"
    );
    assert!(matches!(
        c.authorized(bearer(&device), "setup", |x| {
            let version = x.resource(ResourceKind::Storage, &moved)?.version;
            x.delete_resource(
                ResourceKind::Storage,
                &moved,
                Condition::Match(version.into()),
            )
        }),
        Err(Error::Rule("images_offline"))
    ));
    // An import that leaves it as it is still goes through.
    let (version, text) = c
        .authorized(bearer(&device), "setup", |x| x.export_config())
        .unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.import_config(Condition::Match(u64::from(version)), &text)
    })
    .unwrap();
    assert_eq!(path(&mut c), Some((moved.clone(), second.clone())));
    // The move takes a directory that already holds the pictures only when it adopts it.
    let held = base.join("held");
    std::fs::create_dir(&held).unwrap();
    std::fs::write(held.join(".sw-images"), "id\n").unwrap();
    let adopt = |c: &mut Control, adopt: bool| {
        c.authorized(bearer(&device), "setup", |x| {
            x.move_images_location(crate::recording::ImagesChange::Set {
                id: moved.clone(),
                value: images_value(&held, "Stills"),
                adopt,
            })
        })
    };
    assert!(matches!(
        adopt(&mut c, false),
        Err(Error::Invalid {
            reason: "folder_not_empty",
            ..
        })
    ));
    adopt(&mut c, true).unwrap();
    assert_eq!(path(&mut c), Some((moved.clone(), held.clone())));
    // And removes it.
    c.authorized(bearer(&device), "setup", |x| {
        x.move_images_location(crate::recording::ImagesChange::Remove { id: moved.clone() })
    })
    .unwrap();
    assert_eq!(path(&mut c), None);
}

#[test]
fn a_rejected_configuration_import_leaves_no_sentinels_in_a_new_storage_directory() {
    let dir = tempfile::tempdir().unwrap();
    let footage = tempfile::tempdir().unwrap();
    let root = footage.path().canonicalize().unwrap().join("drive");
    std::fs::create_dir(&root).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let camera = serde_json::json!({"name":"Gone","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let retired = id().unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(
            ResourceKind::Camera,
            &retired,
            Condition::Create,
            camera.clone(),
        )?;
        crate::removal_tests::removed(x, &retired, Condition::Match(1))
    })
    .unwrap();
    let (version, text) = c
        .authorized(bearer(&device), "setup", |x| x.export_config())
        .unwrap();
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    let location = id().unwrap();
    let storage = serde_json::json!({"name":"Drive","directory":root.to_str().unwrap(),"purpose":"footage","reserve_bytes":0});
    let table = |name: &str, doc: &mut toml::Table| {
        doc.entry(name)
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .unwrap()
            .clone()
    };
    let mut storages = table("storage", &mut doc);
    storages.insert(
        location.as_str().into(),
        toml::Value::try_from(&storage).unwrap(),
    );
    doc.insert("storage".into(), storages.into());
    // The new location comes first in import order; the retired camera ID is only found afterwards.
    let mut cameras = table("cameras", &mut doc);
    cameras.insert(
        retired.as_str().into(),
        // TOML has no null: an unavailable profile is an absent key.
        toml::Value::try_from(serde_json::json!({"name":"Gone","enabled":false,"endpoints":{},"settings":{"main":[],"sub":[]}})).unwrap(),
    );
    doc.insert("cameras".into(), cameras.into());
    let rejected = toml::to_string(&doc).unwrap();
    assert!(matches!(
        c.authorized(bearer(&device), "setup", |x| x
            .import_config(Condition::Match(u64::from(version)), &rejected)),
        Err(Error::Rule("retired_id"))
    ));
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        0,
        "a rejected import wrote to the storage directory"
    );
    // The same directory can then be taken by a location with another ID.
    let mut doc: toml::Table = toml::from_str(&text).unwrap();
    let mut storages = table("storage", &mut doc);
    storages.insert(
        id().unwrap().as_str().into(),
        toml::Value::try_from(&storage).unwrap(),
    );
    doc.insert("storage".into(), storages.into());
    c.authorized(bearer(&device), "setup", |x| {
        x.import_config(
            Condition::Match(u64::from(version)),
            &toml::to_string(&doc).unwrap(),
        )
    })
    .unwrap();
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3);
}

#[test]
fn legacy_retention_beyond_the_api_range_is_refused_not_overflowed() {
    assert_eq!(recorder::MAX_KEEP_DAYS, 104_249);
    let policy = |days| recorder::Policy {
        keep_days: Some(days),
        ..Default::default()
    };
    assert!(migrate::settings(&policy(recorder::MAX_KEEP_DAYS)).is_ok());
    for days in [recorder::MAX_KEEP_DAYS + 1, 213_503_983, u32::MAX] {
        assert!(matches!(
            migrate::settings(&policy(days)),
            Err(Error::Rule("invalid_value"))
        ));
    }
    // The legacy file is refused when it is read, before any translation.
    let dir = tempfile::tempdir().unwrap();
    let mut db = recorder::Database::open(dir.path()).unwrap();
    let mut cfg = db.load().unwrap();
    cfg.server.defaults.keep_days = Some(u32::MAX);
    let text = toml::to_string(&cfg).unwrap();
    assert!(db.import(&text).is_err());
    let mut c = Control::open(dir.path()).unwrap();
    let result = c.authorized(Credential::Owner, "unix", |x| {
        x.import_local_recorder(&text)
    });
    assert!(
        matches!(result, Err(Error::Rule("invalid_value"))),
        "{:?}",
        result.err()
    );
}

#[test]
fn catch_up_folds_consecutive_metric_samples_and_stops_at_state_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let camera: Id = id().unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            serde_json::json!({"name":"A","enabled":true,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let health = |state: &str, picture: i64| {
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["state"] = state.into();
        value["streams"]["main"]["last_picture_us"] = picture.into();
        let health: sw_api::Health = serde_json::from_value(value).unwrap();
        std::collections::BTreeMap::from([(camera.clone(), health)])
    };
    let publish = |c: &mut Control, state: &str, picture: i64| {
        c.authorized(Credential::Owner, "unix", |a| {
            a.publish_health(health(state, picture))
        })
        .unwrap();
        c.read(Credential::Owner, "unix", |a| a.revision()).unwrap()
    };
    publish(&mut c, "live", 1_000);
    let (generation, start) = c
        .read(bearer(&device), "setup", |x| {
            Ok((x.generation()?, x.revision()?))
        })
        .unwrap();
    // Three metric samples, a state change, then two more samples.
    let mut revisions = vec![];
    for (state, picture) in [
        ("live", 2_000),
        ("live", 3_000),
        ("live", 4_000),
        ("stalled", 4_000),
        ("stalled", 5_000),
        ("stalled", 6_000),
    ] {
        revisions.push(publish(&mut c, state, picture));
    }
    let mut sent = start;
    let mut seen = vec![];
    loop {
        let (event, _) = c
            .recheck(bearer(&device), "setup", |x| {
                x.next_event(&generation, sent, sent)
            })
            .unwrap();
        let Some(sw_api::Event::Transaction {
            previous,
            revision,
            changes,
            ..
        }) = event
        else {
            break;
        };
        assert_eq!(u64::from(previous), sent);
        let text = serde_json::to_string(&changes).unwrap();
        let state = if text.contains("stalled") {
            "stalled"
        } else {
            "live"
        };
        let picture = changes
            .iter()
            .map(|c| serde_json::to_value(c).unwrap())
            .find_map(|c| {
                c["entry"]["resource"]["data"]["streams"]["main"]["last_picture_us"].as_i64()
            });
        seen.push((u64::from(revision), changes.len(), state, picture));
        sent = u64::from(revision);
    }
    assert_eq!(
        seen,
        vec![
            // The three samples fold into the latest one.
            (revisions[2], 1, "live", Some(4_000)),
            // The state change is delivered on its own.
            (revisions[3], 1, "stalled", Some(4_000)),
            (revisions[5], 1, "stalled", Some(6_000)),
        ]
    );
}

#[test]
fn catch_up_keeps_the_newest_health_and_footage_sample_of_a_camera_and_delivers_footage_edges_alone()
 {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let camera: Id = id().unwrap();
    c.authorized(bearer(&device), "setup", |x| {
        x.put_resource(
            ResourceKind::Camera,
            &camera,
            Condition::Create,
            serde_json::json!({"name":"A","enabled":true,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}}),
        )
    })
    .unwrap();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let health = |picture: i64| {
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["last_picture_us"] = picture.into();
        let health: sw_api::Health = serde_json::from_value(value).unwrap();
        std::collections::BTreeMap::from([(camera.clone(), health)])
    };
    let footage = |since: Option<i64>, earliest: i64| {
        let value: sw_api::Footage = serde_json::from_value(serde_json::json!({
            "main": {"recording_since_us": since, "last_end_us": 500, "earliest_us": earliest, "rewrites": 0},
            "sub": null
        }))
        .unwrap();
        std::collections::BTreeMap::from([(camera.clone(), Some(value))])
    };
    let revision = |c: &mut Control| c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(health(1_000))?;
        a.publish_footage(footage(Some(1_000), 100))
    })
    .unwrap();
    let (generation, start) = c
        .read(bearer(&device), "setup", |x| {
            Ok((x.generation()?, x.revision()?))
        })
        .unwrap();
    // Health samples and earliest-only footage updates interleave; then a footage edge; then one more of each.
    for (picture, since, earliest) in [
        (2_000, Some(1_000), 200),
        (3_000, Some(1_000), 300),
        (3_000, None, 300),
        (4_000, None, 400),
    ] {
        c.authorized(Credential::Owner, "unix", |a| {
            a.publish_health(health(picture))
        })
        .unwrap();
        c.authorized(Credential::Owner, "unix", |a| {
            a.publish_footage(footage(since, earliest))
        })
        .unwrap();
    }
    // Republishing the same value commits nothing.
    let before = revision(&mut c);
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_footage(footage(None, 400))
    })
    .unwrap();
    assert_eq!(revision(&mut c), before);
    let mut sent = start;
    let mut seen = vec![];
    loop {
        let (event, _) = c
            .recheck(bearer(&device), "setup", |x| {
                x.next_event(&generation, sent, sent)
            })
            .unwrap();
        let Some(sw_api::Event::Transaction {
            revision, changes, ..
        }) = event
        else {
            break;
        };
        let mut kinds: Vec<(String, Option<i64>)> = changes
            .iter()
            .map(|c| serde_json::to_value(c).unwrap())
            .map(|c| {
                let r = &c["entry"]["resource"];
                let value = match r["kind"].as_str().unwrap() {
                    "health" => r["data"]["streams"]["main"]["last_picture_us"].as_i64(),
                    _ => r["data"]["main"]["earliest_us"].as_i64(),
                };
                (r["kind"].as_str().unwrap().to_owned(), value)
            })
            .collect();
        kinds.sort();
        seen.push(kinds);
        sent = u64::from(revision);
    }
    let entry = |kind: &str, value: i64| (kind.to_owned(), Some(value));
    assert_eq!(
        seen,
        vec![
            // Two health samples and two earliest-only footage updates fold into the newest of each kind.
            vec![entry("footage", 300), entry("health", 3_000)],
            // A recording edge is an ordering barrier, delivered on its own.
            vec![entry("footage", 300)],
            vec![entry("footage", 400), entry("health", 4_000)],
        ]
    );
}

#[test]
fn the_journal_evicts_by_age_and_size_and_resets_stale_or_foreign_cursors() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let camera: Id = id().unwrap();
    let mut version = 0;
    let mut change = |c: &mut Control| {
        let condition = if version == 0 {
            Condition::Create
        } else {
            Condition::Match(version)
        };
        version += 1;
        c.authorized(bearer(&device), "setup", |x| {
            x.put_resource(
                ResourceKind::Camera,
                &camera,
                condition,
                serde_json::json!({"name":format!("A{version}"),"enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
            )
        })
        .unwrap();
        c.read(bearer(&device), "setup", |x| x.revision()).unwrap()
    };
    let reason = |c: &mut Control, generation: &Id, sent: u64| match c
        .recheck(bearer(&device), "setup", |x| {
            x.next_event(generation, sent, sent)
        })
        .unwrap()
        .0
    {
        Some(sw_api::Event::Reset { reason }) => Some(reason),
        _ => None,
    };
    let first = change(&mut c);
    let second = change(&mut c);
    let generation = c
        .read(bearer(&device), "setup", |x| x.generation())
        .unwrap();
    assert_eq!(reason(&mut c, &generation, first), None);
    assert_eq!(
        reason(&mut c, &generation, second + 5).as_deref(),
        Some("cursor_ahead")
    );
    assert_eq!(
        reason(&mut c, &id().unwrap(), first).as_deref(),
        Some("generation_changed")
    );
    // Entries older than 24 hours go with the next commit, and a cursor before them is expired.
    c.db.execute(
        "UPDATE control_journal SET created=created-86400000001 WHERE revision<=?",
        [first as i64],
    )
    .unwrap();
    change(&mut c);
    assert_eq!(
        reason(&mut c, &generation, first - 1).as_deref(),
        Some("cursor_expired")
    );
    assert_eq!(reason(&mut c, &generation, second), None);
    // At 256 MiB of journal the oldest entries go until it fits.
    c.db.execute("UPDATE control_history SET bytes=268435456", [])
        .unwrap();
    let fourth = change(&mut c);
    let (oldest, floor): (i64, i64) =
        c.db.query_row(
            "SELECT (SELECT min(revision) FROM control_journal),floor FROM control_history",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        oldest as u64 > second && floor as u64 >= second,
        "nothing was evicted for size"
    );
    assert!(oldest as u64 <= fourth);
    // A cursor before the floor is expired; one at it resumes.
    assert_eq!(
        reason(&mut c, &generation, floor as u64 - 1).as_deref(),
        Some("cursor_expired")
    );
    assert_eq!(reason(&mut c, &generation, floor as u64), None);
}

#[test]
fn storage_refuses_relative_traversing_linked_system_and_occupied_directories() {
    let dir = tempfile::tempdir().unwrap();
    let footage = tempfile::tempdir().unwrap();
    let base = footage.path().canonicalize().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    std::fs::create_dir(base.join("real")).unwrap();
    std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
    std::fs::create_dir(base.join("occupied")).unwrap();
    std::fs::write(base.join("occupied/clip.mp4"), b"x").unwrap();
    std::fs::write(base.join("file"), b"x").unwrap();
    let mut put = |path: String| {
        c.authorized(bearer(&device), "setup", |x| {
            x.put_resource(
                ResourceKind::Storage,
                &id()?,
                Condition::Create,
                serde_json::json!({"name":"Drive","directory":path,"purpose":"footage","reserve_bytes":0}),
            )
        })
    };
    for bad in [
        "relative/footage".to_owned(),
        format!("{}/real/../real", base.display()),
        format!("{}/link", base.display()),
        format!("{}/occupied", base.display()),
        format!("{}/file", base.display()),
        format!("{}/missing", base.display()),
        "/usr/local/footage".to_owned(),
        "/".to_owned(),
    ] {
        assert!(
            matches!(put(bad.clone()), Err(Error::Invalid { .. })),
            "{bad} was accepted"
        );
    }
    // Nothing was written into the directories that were refused.
    assert_eq!(std::fs::read_dir(base.join("real")).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(base.join("occupied")).unwrap().count(), 1);
    assert!(put(format!("{}/real", base.display())).is_ok());
}

#[test]
fn a_cameras_streams_have_the_retention_limits_it_was_set() {
    let dir = tempfile::tempdir().unwrap();
    let footage = tempfile::tempdir().unwrap();
    let root = footage.path().canonicalize().unwrap().join("drive");
    std::fs::create_dir(&root).unwrap();
    let mut db = recorder::Database::open(dir.path()).unwrap();
    let mut cfg = db.load().unwrap();
    cfg.server.footage = root.clone();
    cfg.server.defaults.keep_days = Some(14);
    cfg.server.defaults.max_bytes = Some(5_000_000);
    let stream = recorder::Stream {
        url: "rtsp://127.0.0.1/main".into(),
        policy: Default::default(),
    };
    cfg.cameras.push(recorder::Camera {
        id: "gate".into(),
        main: stream.clone(),
        sub: stream,
        policy: Default::default(),
    });
    let text = toml::to_string(&cfg).unwrap();
    db.import(&text).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    c.authorized(Credential::Owner, "unix", |x| {
        x.import_local_recorder(&text)
    })
    .unwrap();
    let retained = |c: &mut Control| {
        let mut limits = c
            .read(Credential::Owner, "unix", |x| {
                let plan = x.recording_plan(None, &cfg.server)?.unwrap();
                Ok(plan
                    .retained
                    .into_iter()
                    .map(|r| (r.stream.to_string(), r.limits))
                    .collect::<Vec<_>>())
            })
            .unwrap();
        limits.sort();
        limits
    };
    let expected = vec![
        ("gate/main".to_owned(), (14 * 86_400_000_000, 5_000_000)),
        ("gate/sub".to_owned(), (14 * 86_400_000_000, 5_000_000)),
    ];
    assert_eq!(retained(&mut c), expected);
}

#[test]
fn migrate_recorder_keeps_archive_names_policies_volume_tag_and_shared_vault_references() {
    let dir = tempfile::tempdir().unwrap();
    let footage = tempfile::tempdir().unwrap();
    let root = footage.path().canonicalize().unwrap().join("drive");
    std::fs::create_dir(&root).unwrap();
    let mut db = recorder::Database::open(dir.path()).unwrap();
    db.initialize_volume(&root).unwrap();
    let tag = db.volume(&root).unwrap().unwrap();
    let mut cfg = db.load().unwrap();
    cfg.server.footage = root.clone();
    cfg.server.defaults.keep_days = Some(7);
    cfg.server.defaults.mode = Some(recorder::Mode::Continuous);
    db.import(&toml::to_string(&cfg).unwrap()).unwrap();
    let camera = |id: &str, main_days: Option<u32>| recorder::Camera {
        id: id.into(),
        main: recorder::Stream {
            url: format!("rtsp://127.0.0.1/{id}/main"),
            policy: recorder::Policy {
                keep_days: main_days,
                ..Default::default()
            },
        },
        sub: recorder::Stream {
            url: format!("rtsp://127.0.0.1/{id}/sub"),
            policy: Default::default(),
        },
        policy: Default::default(),
    };
    db.add(&camera("gate", Some(3)), Some("vault-ref-1"))
        .unwrap();
    db.add(&camera("yard", None), Some("vault-ref-1")).unwrap();
    db.add(&camera("porch", None), None).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    assert!(!c.recorder_migrated().unwrap());
    let username = |r: &str| (r == "vault-ref-1").then(|| "camera-login".to_owned());
    c.migrate_recorder(&db, username).unwrap();
    // A second run changes nothing.
    c.migrate_recorder(&db, username).unwrap();
    assert!(c.recorder_migrated().unwrap());
    let backup = c.read(Credential::Owner, "unix", |x| x.backup()).unwrap();
    let names = c
        .read(Credential::Owner, "unix", |x| {
            backup
                .cameras
                .keys()
                .map(|id| Ok((x.archive_name(id)?, id.clone())))
                .collect::<Result<std::collections::BTreeMap<_, _>>>()
        })
        .unwrap();
    assert_eq!(
        names.keys().cloned().collect::<Vec<_>>(),
        ["gate", "porch", "yard"]
    );
    let value = |name: &str| serde_json::to_value(&backup.cameras[&names[name]]).unwrap();
    // Cameras sharing a vault reference share one credential; the reference itself never appears in the API.
    assert_eq!(
        value("gate")["credential_id"],
        value("yard")["credential_id"]
    );
    assert!(value("porch")["credential_id"].is_null());
    assert_eq!(backup.credentials.len(), 1);
    let credential = serde_json::to_value(backup.credentials.values().next().unwrap()).unwrap();
    assert_eq!(credential["username"], "camera-login");
    assert!(
        !serde_json::to_string(&backup)
            .unwrap()
            .contains("vault-ref-1")
    );
    assert_eq!(
        value("gate")["endpoints"]["main"],
        "rtsp://127.0.0.1/gate/main"
    );
    // Per-stream policy and installation defaults carry over.
    let gate_main = value("gate")["settings"]["main"].to_string();
    assert!(
        gate_main.contains(&(3 * 86_400_000_000u64).to_string()),
        "{gate_main}"
    );
    let defaults = serde_json::to_value(&backup.defaults).unwrap().to_string();
    assert!(
        defaults.contains(&(7 * 86_400_000_000u64).to_string()),
        "{defaults}"
    );
    // The footage location keeps the volume's tag and its real identity numbers.
    let (stored_tag, dev): (String, i64) =
        c.db.query_row("SELECT tag,dev FROM control_volumes", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(stored_tag, tag.as_str());
    assert_ne!(dev, -1);
    let storage = serde_json::to_value(backup.storage.values().next().unwrap()).unwrap();
    assert_eq!(storage["directory"], root.to_str().unwrap());
    // The legacy rows stay where they were.
    assert_eq!(db.secret("yard").unwrap().as_deref(), Some("vault-ref-1"));
}

#[test]
fn a_byte_limit_beyond_an_exact_json_number_is_an_invalid_value() {
    let over = recorder::Policy {
        max_bytes: Some(sw_api::MAX_EXACT as u64 + 1),
        ..Default::default()
    };
    // A legacy value written before the cap: migration refuses it as an invalid value, not as a failure.
    assert!(matches!(
        migrate::settings(&over),
        Err(Error::Rule("invalid_value"))
    ));
    let at = recorder::Policy {
        max_bytes: Some(sw_api::MAX_EXACT as u64),
        ..Default::default()
    };
    assert!(migrate::settings(&at).is_ok());
    // The recorder's own configuration no longer accepts it.
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let camera = |policy: recorder::Policy| recorder::Camera {
        id: "gate".into(),
        main: recorder::Stream {
            url: "rtsp://127.0.0.1/gate/main".into(),
            policy,
        },
        sub: recorder::Stream {
            url: "rtsp://127.0.0.1/gate/sub".into(),
            policy: Default::default(),
        },
        policy: Default::default(),
    };
    assert!(db.add(&camera(over), None).is_err());
    assert!(db.add(&camera(at), None).is_ok());
}

#[test]
fn local_camera_rules_distinguish_invalid_key_duplicate_retired_and_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.seed_defaults(policy::defaults(None)?)
    })
    .unwrap();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a.add_local_camera(
            "Back Slider",
            None,
            main,
            sub,
            None
        )),
        Err(Error::Rule("invalid_camera_key"))
    ));
    c.authorized(Credential::Owner, "unix", |a| {
        a.add_local_camera("front-door", None, main, sub, None)
    })
    .unwrap();
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a.add_local_camera(
            "front-door",
            None,
            main,
            sub,
            None
        )),
        Err(Error::Rule("already_exists"))
    ));
    // `camera remove` without --purge refuses and changes nothing; removal itself is the
    // camera's own action.
    let refused = c
        .authorized(Credential::Owner, "unix", |a| {
            a.remove_local_camera("front-door")
        })
        .unwrap_err();
    assert!(
        matches!(&refused, Error::Detail { code: "use_remove_action", message, .. }
            if message == "To remove front-door and delete its footage and events, run spywake camera remove --purge front-door."),
        "{refused:?}"
    );
    assert_eq!(
        c.authorized(Credential::Owner, "unix", |a| a.local_cameras())
            .unwrap(),
        ["front-door"]
    );
    c.authorized(Credential::Owner, "unix", |a| {
        let (camera, ..) = a.local_camera("front-door")?;
        let version = a.resource(ResourceKind::Camera, &camera)?.version;
        crate::removal_tests::removed(a, &camera, Condition::Match(version.into()))
    })
    .unwrap();
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a.add_local_camera(
            "front-door",
            None,
            main,
            sub,
            None
        )),
        Err(Error::Rule("retired_id"))
    ));
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a
            .remove_local_camera("missing")),
        Err(Error::Rule("not_found"))
    ));
}

#[test]
fn display_name_validation_and_rename_rules() {
    assert_eq!(
        valid_display_name("  Back slider  ").unwrap(),
        "Back slider"
    );
    assert_eq!(valid_display_name(&"a".repeat(64)).unwrap().len(), 64);
    assert!(matches!(
        valid_display_name(""),
        Err(Error::Rule("invalid_display_name"))
    ));
    assert!(matches!(
        valid_display_name("   "),
        Err(Error::Rule("invalid_display_name"))
    ));
    assert!(matches!(
        valid_display_name(&"a".repeat(65)),
        Err(Error::Rule("invalid_display_name"))
    ));
    assert!(matches!(
        valid_display_name("Back\nslider"),
        Err(Error::Rule("unprintable_display_name"))
    ));
    assert!(matches!(
        valid_display_name("Back\tslider"),
        Err(Error::Rule("unprintable_display_name"))
    ));
    assert!(matches!(
        valid_display_name("Back\x07slider"),
        Err(Error::Rule("unprintable_display_name"))
    ));
    for invisible in [
        "\u{200B}",
        "\u{202E}gnirts",
        "a\u{2028}b",
        "\u{FEFF}",
        "\u{2066}x",
        "soft\u{00AD}hyphen",
        "mark\u{061C}",
        "sep\u{180E}x",
        "para\u{2029}y",
        "join\u{2060}z",
    ] {
        assert!(
            matches!(
                valid_display_name(invisible),
                Err(Error::Rule("unprintable_display_name"))
            ),
            "expected unprintable refusal for {invisible:?}"
        );
    }
    assert!(matches!(
        valid_display_name("\u{00A0}\u{3000}"),
        Err(Error::Rule("invalid_display_name"))
    ));

    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.seed_defaults(policy::defaults(None)?)
    })
    .unwrap();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    let cam_id = c
        .authorized(Credential::Owner, "unix", |a| {
            a.add_local_camera("back-slider", Some("  Back slider  "), main, sub, None)
        })
        .unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.add_local_camera("driveway", None, main, sub, None)
    })
    .unwrap();
    let rows = c
        .authorized(Credential::Owner, "unix", |a| a.local_cameras_with_names())
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("back-slider".to_owned(), "Back slider".to_owned()),
            ("driveway".to_owned(), "driveway".to_owned()),
        ]
    );
    let renamed = c
        .authorized(Credential::Owner, "unix", |a| {
            a.rename_local_camera("back-slider", "Patio door")
        })
        .unwrap();
    assert_eq!(renamed, cam_id);
    let rows = c
        .authorized(Credential::Owner, "unix", |a| a.local_cameras_with_names())
        .unwrap();
    assert_eq!(rows[0], ("back-slider".to_owned(), "Patio door".to_owned()));
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| {
            a.rename_local_camera("missing", "Patio door")
        }),
        Err(Error::Rule("not_found"))
    ));
}

#[test]
fn quota_size_parsing_and_minimum_cap_rules() {
    assert_eq!(parse_size("500MB").unwrap(), Some(500_000_000));
    assert_eq!(parse_size("80gb").unwrap(), Some(80_000_000_000));
    assert_eq!(parse_size("2TB").unwrap(), Some(2_000_000_000_000));
    assert_eq!(parse_size("none").unwrap(), None);
    assert_eq!(parse_size("NONE").unwrap(), None);

    for bad in ["80", "80 GB", "-1GB", "1.5TB", "", "GB", "10KB"] {
        assert!(
            matches!(parse_size(bad), Err(Error::Rule("invalid_quota_format"))),
            "expected invalid format for {bad:?}"
        );
        assert!(
            matches!(parse_quota(bad), Err(Error::Rule("invalid_quota_format"))),
            "expected invalid format for {bad:?}"
        );
    }
    for small in ["0GB", "0MB", "500MB", "999MB"] {
        assert!(
            matches!(parse_quota(small), Err(Error::Rule("quota_too_small"))),
            "expected too-small refusal for {small:?}"
        );
    }
    assert_eq!(parse_quota("1000MB").unwrap(), Some(1_000_000_000));
    assert_eq!(parse_quota("1GB").unwrap(), Some(1_000_000_000));
    assert_eq!(parse_quota("80gb").unwrap(), Some(80_000_000_000));
    assert_eq!(parse_quota("2TB").unwrap(), Some(2_000_000_000_000));
    assert_eq!(parse_quota("none").unwrap(), None);

    // Setting and clearing quota updates settings and bumps the recording plan.
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    std::fs::create_dir_all(dir.path().join("footage")).unwrap();
    db.initialize_volume(&dir.path().join("footage")).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();
    let legacy = db.load().unwrap().server;
    let plan1 = c
        .read(Credential::Owner, "unix", |a| {
            a.recording_plan(None, &legacy)
        })
        .unwrap()
        .unwrap();
    assert_eq!(plan1.locations[0].quota_bytes, None);

    c.authorized(Credential::Owner, "unix", |a| {
        a.set_local_quota(Some(80_000_000_000))
    })
    .unwrap();
    let plan2 = c
        .read(Credential::Owner, "unix", |a| {
            a.recording_plan(Some((plan1.version, plan1.action)), &legacy)
        })
        .unwrap()
        .unwrap();
    assert_eq!(plan2.locations[0].quota_bytes, Some(80_000_000_000));
    assert_eq!(db.load().unwrap().server.quota_bytes, Some(80_000_000_000));

    c.authorized(Credential::Owner, "unix", |a| a.set_local_quota(None))
        .unwrap();
    let plan3 = c
        .read(Credential::Owner, "unix", |a| {
            a.recording_plan(Some((plan2.version, plan2.action)), &legacy)
        })
        .unwrap()
        .unwrap();
    assert_eq!(plan3.locations[0].quota_bytes, None);
    assert_eq!(db.load().unwrap().server.quota_bytes, None);
}

/// A cap above the API's exact integer limit (2^53-1 bytes) is refused wherever the CLI sets
/// one, so `GET /server-settings` can always report the stored cap; the limit itself is accepted.
#[test]
fn a_quota_above_the_api_integer_limit_is_refused_and_the_limit_is_accepted() {
    let limit = sw_api::MAX_EXACT as u64;
    assert_eq!(MAX_QUOTA_BYTES, limit);
    assert_eq!(
        parse_quota("9007199254MB").unwrap(),
        Some(9_007_199_254_000_000)
    );
    assert!(matches!(
        parse_quota("9007199255MB"),
        Err(Error::Rule("quota_too_large"))
    ));
    assert!(matches!(
        parse_quota("9008TB"),
        Err(Error::Rule("quota_too_large"))
    ));

    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    std::fs::create_dir_all(dir.path().join("footage")).unwrap();
    db.initialize_volume(&dir.path().join("footage")).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.set_local_quota(Some(limit))
    })
    .unwrap();
    assert_eq!(db.load().unwrap().server.quota_bytes, Some(limit));
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| {
            a.set_local_quota(Some(limit + 1))
        }),
        Err(Error::Rule("quota_too_large"))
    ));
    assert_eq!(db.load().unwrap().server.quota_bytes, Some(limit));
}

#[test]
fn local_config_export_import_round_trip_and_an_import_never_removes_a_camera() {
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();

    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    c.authorized(Credential::Owner, "unix", |a| {
        a.add_local_camera("front", None, main, sub, None)?;
        a.add_local_camera("back-slider", Some("Back slider"), main, sub, None)?;
        a.set_local_quota(Some(80_000_000_000))
    })
    .unwrap();

    let exported = c
        .authorized(Credential::Owner, "unix", |a| a.export_local_config())
        .unwrap();
    assert!(exported.contains("quota_bytes = 80000000000"), "{exported}");
    assert!(exported.contains("back-slider"), "{exported}");
    assert!(exported.contains("Back slider"), "{exported}");

    // Change cap, then import the export: restores cap and keeps cameras/names/keys identical.
    c.authorized(Credential::Owner, "unix", |a| {
        a.set_local_quota(Some(10_000_000_000))
    })
    .unwrap();
    let outcome = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&exported, false, 0)
        })
        .unwrap();
    assert_eq!(outcome, LocalImport::Applied(vec![]));
    assert_eq!(db.load().unwrap().server.quota_bytes, Some(80_000_000_000));
    let rows = c
        .authorized(Credential::Owner, "unix", |a| a.local_cameras_with_names())
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("back-slider".to_owned(), "Back slider".to_owned()),
            ("front".to_owned(), "front".to_owned()),
        ]
    );
    let reexported = c
        .authorized(Credential::Owner, "unix", |a| a.export_local_config())
        .unwrap();
    assert_eq!(reexported, exported);

    // Leaving cameras out of the TOML is refused, naming both keys, with or without replace: an import never removes
    // a camera.
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    table.insert("cameras".into(), toml::Value::Table(Default::default()));
    table.insert("camera_keys".into(), toml::Value::Table(Default::default()));
    let empty_cams = toml::to_string_pretty(&table).unwrap();
    let refused = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&empty_cams, false, 0)
        })
        .unwrap();
    assert_eq!(
        refused,
        LocalImport::WouldRemoveCameras(vec!["back-slider".into(), "front".into()])
    );
    // Still has both cameras.
    assert_eq!(
        c.authorized(Credential::Owner, "unix", |a| a.local_cameras())
            .unwrap()
            .len(),
        2
    );

    let replaced = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&empty_cams, true, 0)
        })
        .unwrap();
    assert_eq!(
        replaced,
        LocalImport::WouldRemoveCameras(vec!["back-slider".into(), "front".into()])
    );
    assert_eq!(
        c.authorized(Credential::Owner, "unix", |a| a.local_cameras())
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn owner_invite_enforces_bounds_single_use_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();

    // Before bootstrap there is no owner account.
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a.owner_invite(10)),
        Err(Error::Rule("not_found"))
    ));
    // Bounds are checked.
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a.owner_invite(0)),
        Err(Error::Rule("invalid_value"))
    ));
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| a.owner_invite(61)),
        Err(Error::Rule("invalid_value"))
    ));

    // Bootstrap and redeem the first device.
    let first_input = bootstrap(&mut c);
    let first_device = c
        .redeem(first_input, action(&id().unwrap()), "local")
        .unwrap()
        .response;

    // A non-local device cannot call owner_invite.
    assert!(matches!(
        c.authorized(bearer(&first_device), "local", |a| a.owner_invite(10)),
        Err(Error::Rule("forbidden"))
    ));

    // Local owner can issue a second invitation after the first device exists.
    let before = now_us().unwrap();
    let (code, expires) = c
        .authorized(Credential::Owner, "unix", |a| a.owner_invite(15))
        .unwrap();
    assert!(expires >= before + 15 * 60_000_000);
    assert!(expires <= before + 16 * 60_000_000);

    // Redeeming signs a second device in as the same owner, and works only once.
    let second_redeem = Redeem {
        code,
        name: "Second device".into(),
        delivery: Delivery::Bearer,
    };
    let second = c
        .redeem(second_redeem.clone(), action(&id().unwrap()), "local")
        .unwrap()
        .response;
    assert_eq!(second.item.value.user_id, first_device.item.value.user_id);
    assert!(matches!(
        c.redeem(second_redeem, action(&id().unwrap()), "local"),
        Err(Error::Rule("already_issued"))
    ));

    // An expired invitation is refused.
    let (short_code, _) = c
        .authorized(Credential::Owner, "unix", |a| a.owner_invite(1))
        .unwrap();
    c.db.execute("UPDATE control_invites SET expires=?", [before - 1])
        .unwrap();
    let expired_redeem = Redeem {
        code: short_code,
        name: "Expired device".into(),
        delivery: Delivery::Bearer,
    };
    assert!(matches!(
        c.redeem(expired_redeem, action(&id().unwrap()), "local"),
        Err(Error::Rule("unauthenticated"))
    ));
}

#[test]
fn owner_invite_keeps_at_most_eight_unredeemed_and_evicts_oldest() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let first_input = bootstrap(&mut c);
    c.redeem(first_input, action(&id().unwrap()), "bootstrap-client")
        .unwrap();

    let mut codes = Vec::new();
    for _ in 0..9 {
        let (code, _) = c
            .authorized(Credential::Owner, "unix", |a| a.owner_invite(10))
            .unwrap();
        codes.push(code);
    }

    // The first (oldest) code was evicted when the ninth was issued.
    assert!(matches!(
        c.redeem(
            Redeem {
                code: codes[0].clone(),
                name: "Evicted device".into(),
                delivery: Delivery::Bearer,
            },
            action(&id().unwrap()),
            "client-0",
        ),
        Err(Error::Rule("unauthenticated"))
    ));

    // The remaining eight all sign in.
    for (i, code) in codes.into_iter().skip(1).enumerate() {
        let issued = c
            .redeem(
                Redeem {
                    code,
                    name: format!("Device {}", i + 2),
                    delivery: Delivery::Bearer,
                },
                action(&id().unwrap()),
                &format!("client-{}", i + 1),
            )
            .unwrap();
        assert!(issued.response.token.is_some());
    }
}

#[test]
fn import_refuses_changing_existing_camera_key_with_or_without_replace() {
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();

    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    let cid = c
        .authorized(Credential::Owner, "unix", |a| {
            a.add_local_camera("front", None, main, sub, None)
        })
        .unwrap();

    let exported = c
        .authorized(Credential::Owner, "unix", |a| a.export_local_config())
        .unwrap();
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    table["camera_keys"]
        .as_table_mut()
        .unwrap()
        .insert(cid.as_str().to_owned(), toml::Value::String("porch".into()));
    let edited = toml::to_string_pretty(&table).unwrap();

    for replace in [false, true] {
        let outcome = c
            .authorized(Credential::Owner, "unix", |a| {
                a.import_local_config(&edited, replace, 0)
            })
            .unwrap();
        assert_eq!(
            outcome,
            LocalImport::CameraKeyChanged {
                camera: cid.clone(),
                current: "front".into(),
                requested: "porch".into(),
            }
        );
    }

    assert_eq!(
        c.authorized(Credential::Owner, "unix", |a| a.local_cameras())
            .unwrap(),
        vec!["front".to_owned()]
    );
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| {
            a.add_local_camera("front", None, main, sub, None)
        }),
        Err(Error::Rule("already_exists"))
    ));
}

#[test]
fn import_refuses_changing_server_paths_and_guards_lowering_cap_below_use() {
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.set_local_quota(Some(80_000_000_000))
    })
    .unwrap();

    let legacy = db.load().unwrap().server;
    let plan_before = c
        .read(Credential::Owner, "unix", |a| {
            a.recording_plan(None, &legacy)
        })
        .unwrap()
        .unwrap();
    let exported = c
        .authorized(Credential::Owner, "unix", |a| a.export_local_config())
        .unwrap();

    // Changing only [server].footage is refused with or without replace; plan is unchanged.
    let mut t_footage: toml::Table = toml::from_str(&exported).unwrap();
    t_footage["server"].as_table_mut().unwrap().insert(
        "footage".into(),
        toml::Value::String("/tmp/other-footage".into()),
    );
    let edited_footage = toml::to_string_pretty(&t_footage).unwrap();
    for replace in [false, true] {
        let out = c
            .authorized(Credential::Owner, "unix", |a| {
                a.import_local_config(&edited_footage, replace, 0)
            })
            .unwrap();
        assert_eq!(out, LocalImport::ServerPathChanged { which: "footage" });
    }

    // Changing only [server].index is refused with or without replace; plan is unchanged.
    let mut t_index: toml::Table = toml::from_str(&exported).unwrap();
    t_index["server"].as_table_mut().unwrap().insert(
        "index".into(),
        toml::Value::String("/tmp/elsewhere.db".into()),
    );
    let edited_index = toml::to_string_pretty(&t_index).unwrap();
    for replace in [false, true] {
        let out = c
            .authorized(Credential::Owner, "unix", |a| {
                a.import_local_config(&edited_index, replace, 0)
            })
            .unwrap();
        assert_eq!(out, LocalImport::ServerPathChanged { which: "index" });
    }

    let plan_after = c
        .read(Credential::Owner, "unix", |a| {
            a.recording_plan(None, &legacy)
        })
        .unwrap()
        .unwrap();
    assert!(plan_after.locations == plan_before.locations);

    // Lowering cap below use is refused without replace, accepted with replace; cap below 1 GB is refused.
    let mut t_small: toml::Table = toml::from_str(&exported).unwrap();
    t_small["server"]
        .as_table_mut()
        .unwrap()
        .insert("quota_bytes".into(), toml::Value::Integer(500_000_000));
    let small_cap = toml::to_string_pretty(&t_small).unwrap();
    assert!(matches!(
        c.authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&small_cap, true, 0)
        }),
        Err(Error::Rule("quota_too_small"))
    ));

    let mut t_lower: toml::Table = toml::from_str(&exported).unwrap();
    t_lower["server"]
        .as_table_mut()
        .unwrap()
        .insert("quota_bytes".into(), toml::Value::Integer(1_000_000_000));
    let lower_cap = toml::to_string_pretty(&t_lower).unwrap();
    let out = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&lower_cap, false, 1_600_000_000)
        })
        .unwrap();
    assert_eq!(
        out,
        LocalImport::QuotaBelowUse {
            cap: 1_000_000_000,
            used: 1_600_000_000,
        }
    );
    assert_eq!(db.load().unwrap().server.quota_bytes, Some(80_000_000_000));

    let out = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&lower_cap, true, 1_600_000_000)
        })
        .unwrap();
    assert_eq!(out, LocalImport::Applied(vec![]));
    assert_eq!(db.load().unwrap().server.quota_bytes, Some(1_000_000_000));
}

#[test]
fn import_refuses_dropping_credentials_without_replace() {
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();

    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    let cid = c
        .authorized(Credential::Owner, "unix", |a| {
            a.add_local_camera("front", None, main, sub, Some(("cam-user", "login-ref-1")))
        })
        .unwrap();

    let exported = c
        .authorized(Credential::Owner, "unix", |a| a.export_local_config())
        .unwrap();
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    table["cameras"][cid.as_str()]
        .as_table_mut()
        .unwrap()
        .remove("credential_id");
    table["credentials"].as_table_mut().unwrap().clear();
    let dropped_toml = toml::to_string_pretty(&table).unwrap();

    let refused = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&dropped_toml, false, 0)
        })
        .unwrap();
    assert_eq!(
        refused,
        LocalImport::WouldRemoveCredentials(vec![DroppedCredential {
            name: "front".into(),
            cameras: vec!["front".into()],
        }])
    );

    let applied = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&dropped_toml, true, 0)
        })
        .unwrap();
    assert_eq!(applied, LocalImport::Applied(vec!["login-ref-1".into()]));
}

#[test]
fn review146_an_import_that_leaves_out_credentials_keeps_their_secret_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.add_local_camera(
            "front",
            None,
            "rtsp://127.0.0.1:9/cam/main",
            "rtsp://127.0.0.1:9/cam/sub",
            Some(("cam-user", "login-ref-1")),
        )
    })
    .unwrap();

    let (version, text) = c
        .authorized(Credential::Owner, "unix", |a| a.export_config())
        .unwrap();
    let mut table: toml::Table = toml::from_str(&text).unwrap();
    assert!(table.remove("credentials").is_some());
    let without = toml::to_string_pretty(&table).unwrap();

    let (_, dropped) = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_config_files(Condition::Match(u64::from(version)), &without)
        })
        .unwrap();
    assert_eq!(
        dropped,
        Vec::<String>::new(),
        "a login the import kept keeps its secret file"
    );
    let saved = c
        .authorized(Credential::Owner, "unix", |a| a.saved_credentials())
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].reference.as_deref(), Some("login-ref-1"));
}

#[test]
fn sanitize_display_name_replaces_control_and_unprintable_chars() {
    assert_eq!(
        sanitize_display_name("evil\tname\nsecond\x1b[31mred"),
        "evil?name?second?[31mred"
    );
    assert_eq!(
        sanitize_display_name("a\u{200B}\u{202E}\u{2028}\u{FEFF}\u{2066}b"),
        "a?????b"
    );
}

#[test]
fn distinct_errors_for_camera_keys_conflicts_and_oversized_quota() {
    for huge in [
        "10000000TB",
        "18446744073709551615TB",
        "99999999999999999999GB",
    ] {
        assert!(
            matches!(parse_size(huge), Err(Error::Rule("quota_too_large"))),
            "expected quota_too_large for {huge}"
        );
        assert!(
            matches!(parse_quota(huge), Err(Error::Rule("quota_too_large"))),
            "expected quota_too_large for {huge}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let db = recorder::Database::open(dir.path()).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    db.initialize_volume(&footage).unwrap();
    c.migrate_recorder(&db, |_| None).unwrap();

    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    let cid = c
        .authorized(Credential::Owner, "unix", |a| {
            a.add_local_camera("front", None, main, sub, None)
        })
        .unwrap();
    let exported = c
        .authorized(Credential::Owner, "unix", |a| a.export_local_config())
        .unwrap();

    // Duplicate key in [camera_keys] (case-insensitive).
    let other_id: Id = "33333333-0000-4000-8000-000000000001"
        .to_owned()
        .try_into()
        .unwrap();
    let mut t_dup: toml::Table = toml::from_str(&exported).unwrap();
    let cam_val = t_dup["cameras"][cid.as_str()].clone();
    t_dup["cameras"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.as_str().to_owned(), cam_val.clone());
    t_dup["camera_keys"].as_table_mut().unwrap().insert(
        other_id.as_str().to_owned(),
        toml::Value::String("FRONT".into()),
    );
    let out = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&toml::to_string_pretty(&t_dup).unwrap(), false, 0)
        })
        .unwrap();
    assert!(
        matches!(out, LocalImport::DuplicateCameraKey { ref key } if key.eq_ignore_ascii_case("front")),
        "unexpected duplicate outcome: {out:?}"
    );

    // Entry in [camera_keys] for a camera absent from [cameras].
    let mut t_orphan: toml::Table = toml::from_str(&exported).unwrap();
    t_orphan["camera_keys"].as_table_mut().unwrap().insert(
        other_id.as_str().to_owned(),
        toml::Value::String("ghost".into()),
    );
    let out = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&toml::to_string_pretty(&t_orphan).unwrap(), false, 0)
        })
        .unwrap();
    assert_eq!(
        out,
        LocalImport::UnknownCameraKeyTarget {
            camera: other_id.clone(),
            key: "ghost".into(),
        }
    );

    // Key in [camera_keys] belonging to another live camera (e.g. replacing cid with other_id under key `front`).
    let mut t_live: toml::Table = toml::from_str(&exported).unwrap();
    t_live["cameras"].as_table_mut().unwrap().clear();
    t_live["cameras"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.as_str().to_owned(), cam_val);
    t_live["camera_keys"].as_table_mut().unwrap().clear();
    t_live["camera_keys"].as_table_mut().unwrap().insert(
        other_id.as_str().to_owned(),
        toml::Value::String("front".into()),
    );
    let out = c
        .authorized(Credential::Owner, "unix", |a| {
            a.import_local_config(&toml::to_string_pretty(&t_live).unwrap(), true, 0)
        })
        .unwrap();
    assert_eq!(
        out,
        LocalImport::CameraKeyInUse {
            camera: cid.as_str().to_owned(),
            key: "front".into(),
        }
    );
}

#[test]
fn without_keeping_pages_writes_nothing_and_still_expires_old_cursors() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let redeem = bootstrap(&mut c);
    let admin = c
        .redeem(redeem, action(&id().unwrap()), "127.0.0.1")
        .unwrap()
        .response;
    for name in ["Second", "Third"] {
        c.authorized(bearer(&admin), "127.0.0.1", |a| {
            a.put_user(
                &id().unwrap(),
                Condition::Create,
                sw_api::PutUser {
                    email: None,
                    name: name.into(),
                    role: sw_api::Role::Viewer,
                    grants: vec![],
                    can_switch_mode: None,
                    may_send_links: None,
                },
            )
        })
        .unwrap();
    }

    let pages_count = |c: &Control| -> i64 {
        c.db.query_row("SELECT COUNT(*) FROM control_pages", [], |r| r.get(0))
            .unwrap()
    };
    let cuts_count = |c: &Control| -> i64 {
        c.db.query_row("SELECT COUNT(*) FROM control_page_cuts", [], |r| r.get(0))
            .unwrap()
    };

    // Ten unkept list and snapshot reads leave zero rows in control_pages and control_page_cuts.
    for _ in 0..10 {
        let p = c
            .read(bearer(&admin), "127.0.0.1", |a| {
                a.without_keeping_pages();
                a.list(Collection::Users, 1, None)
            })
            .unwrap();
        let cursor = p.next_cursor.as_deref().unwrap();
        assert_eq!(cursor.len(), 38); // 36-byte UUID + ".1"
        let s = c
            .read(bearer(&admin), "127.0.0.1", |a| {
                a.without_keeping_pages();
                a.snapshot(1, None)
            })
            .unwrap();
        assert!(s.next_cursor.is_some());
    }
    assert_eq!(pages_count(&c), 0);
    assert_eq!(cuts_count(&c), 0);

    // An expired stored cursor is still refused as `expired` without deleting rows when keep_pages is false.
    let kept = c
        .authorized(bearer(&admin), "127.0.0.1", |a| {
            a.list(Collection::Users, 1, None)
        })
        .unwrap();
    let cursor = kept.next_cursor.unwrap();
    assert_eq!(pages_count(&c), 1);
    c.db.execute("UPDATE control_pages SET expires=0", [])
        .unwrap();
    let err = c
        .read(bearer(&admin), "127.0.0.1", |a| {
            a.without_keeping_pages();
            a.list(Collection::Users, 1, Some(&cursor))
        })
        .unwrap_err();
    assert!(matches!(err, Error::Rule("expired")));
    assert_eq!(pages_count(&c), 1);
}

/// A deleted camera leaves a durable retirement record, which analysis purges its data by;
/// a camera never configured has none, and a configured one is not listed.
#[test]
fn a_deleted_camera_is_listed_as_deleted_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (kept, deleted, never): (Id, Id, Id) = (id().unwrap(), id().unwrap(), id().unwrap());
    for camera in [&kept, &deleted] {
        c.authorized(Credential::Owner, "unix", |x| {
            x.put_resource(
                ResourceKind::Camera,
                camera,
                Condition::Create,
                serde_json::json!({"name":"A","enabled":true,"endpoints":{"main":"rtsp://127.0.0.1/main","sub":null},"settings":{"main":[],"sub":[]}}),
            )
        })
        .unwrap();
    }
    c.authorized(Credential::Owner, "unix", |x| {
        crate::removal_tests::removed(x, &deleted, Condition::Match(1))
    })
    .unwrap();
    let listed = |c: &mut Control| {
        c.read(Credential::Owner, "unix", |x| x.deleted_cameras())
            .unwrap()
    };
    assert_eq!(listed(&mut c), vec![deleted.clone()]);
    assert!(!listed(&mut c).contains(&never) && !listed(&mut c).contains(&kept));
    // The record outlives the process.
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert_eq!(listed(&mut c), vec![deleted]);
}

/// A staged storage registration checks its directory and writes its sentinels with no write
/// transaction open, then runs again. A location whose record changed meanwhile is refused with 409 `conflict`, and
/// the staging job removes the sentinels it wrote; unchanged, the second run registers it with
/// them.
#[test]
fn a_staged_storage_registration_is_refused_when_its_record_changed_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let footage = tempfile::tempdir().unwrap();
    let root = footage.path().canonicalize().unwrap().join("drive");
    std::fs::create_dir(&root).unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let input = bootstrap(&mut c);
    let device = c
        .redeem(input, action(&id().unwrap()), "setup")
        .unwrap()
        .response;
    let location = id().unwrap();
    let storage = serde_json::json!({"name":"Drive","directory":root.to_str().unwrap(),"purpose":"footage","reserve_bytes":0});
    let mut runs = 0;
    let refused = c.authorized_staged(bearer(&device), "setup", |x| {
        runs += 1;
        if runs == 2 {
            // Another write registered the location under another tag between the check and this run.
            x.tx.execute(
                "INSERT OR REPLACE INTO control_volumes VALUES(?,?,?,?,?)",
                params![location.as_str(), root.to_str().unwrap(), 1, 1, "another"],
            )?;
        }
        x.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            storage.clone(),
        )
    });
    assert!(
        matches!(&refused, Err(Error::Detail { code, .. }) if *code == "conflict"),
        "{:?}",
        refused.err()
    );
    assert_eq!(runs, 2);
    // The staging job removes them itself, on its own thread, once it learns the write did not commit.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::fs::read_dir(&root).unwrap().count() > 0 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        0,
        "the refused registration left its sentinels"
    );
    let mut runs = 0;
    c.authorized_staged(bearer(&device), "setup", |x| {
        runs += 1;
        x.put_resource(
            ResourceKind::Storage,
            &location,
            Condition::Create,
            storage.clone(),
        )
    })
    .unwrap();
    assert_eq!(runs, 2);
    assert!(root.join(".sw-volume").exists());
    let tag: String =
        c.db.query_row("SELECT tag FROM control_volumes", [], |r| r.get(0))
            .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".sw-volume")).unwrap(),
        format!("{tag}\n")
    );
}

/// Volume IDs are keyed by the installation's stored secret: two directories on one filesystem
/// share an ID, the ID is the same once the configuration is opened again (the secret is kept), and it differs under
/// another installation's secret.
#[test]
fn volume_ids_are_keyed_by_the_installations_kept_secret() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (first.path().join("a"), first.path().join("b/c"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let drive_a = sw_store::drive::identity_of(&a).unwrap();
    let drive_b = sw_store::drive::identity_of(&b).unwrap();
    let control = Control::open(first.path()).unwrap();
    let ids = control.volume_ids().unwrap();
    let id = ids.id(&drive_a);
    assert!(
        id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "{id}"
    );
    assert_eq!(ids.id(&drive_b), id);
    assert_eq!(format!("{ids:?}"), "VolumeIds(..)");
    drop(control);
    let reopened = Control::open(first.path()).unwrap().volume_ids().unwrap();
    assert_eq!(reopened.id(&drive_a), id);
    let other = Control::open(second.path()).unwrap().volume_ids().unwrap();
    assert_ne!(other.id(&drive_a), id);
}

/// The server reads its configuration again only when the stamp moves: for a change of another connection's (another
/// process's is no different) and for its own, and not for a read.
#[test]
fn the_stamp_moves_with_every_connections_changes_and_with_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let mut mine = Control::open(dir.path()).unwrap();
    let mut other = Control::open(dir.path()).unwrap();
    let write = |c: &mut Control, running| {
        c.authorized(Credential::Owner, "unix", |a| {
            a.tx.execute("UPDATE control_runtime SET running=?", [running])?;
            Ok(())
        })
        .unwrap();
    };
    let first = mine.stamp().unwrap();
    mine.read(Credential::Owner, "unix", |a| a.config_version())
        .unwrap();
    assert_eq!(mine.stamp().unwrap(), first);
    write(&mut other, 0);
    let second = mine.stamp().unwrap();
    assert_ne!(second, first);
    assert_eq!(mine.stamp().unwrap(), second);
    write(&mut mine, 1);
    assert_ne!(mine.stamp().unwrap(), second);
}
