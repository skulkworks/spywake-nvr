//! A camera's sound: recorded for one that is added, live for one from before that, as its own write says otherwise, and
//! only those allowed to hear it may.
use super::{sound::SOUND_COVERAGE_US, *};
use serde_json::{Value, json};
use sw_api::{CopySettings, IssueKey, IssuedToken, PutGrant, PutTarget, PutUser, Role, Section};

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}
fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/test",
        content_type: "application/json",
        body: b"one exact body",
    }
}
fn body(name: &str, sound: Option<&str>) -> Value {
    let mut body = json!({
        "name": name, "enabled": true,
        "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": "rtsp://127.0.0.1/sub" },
        "settings": { "main": [], "sub": [] }
    });
    if let Some(sound) = sound {
        body["sound"] = json!(sound);
    }
    body
}
fn put(
    c: &mut Control,
    id: &Id,
    version: Option<sw_api::Version>,
    body: Value,
) -> Result<sw_api::Item<Value>> {
    let condition = version.map_or(Condition::Create, |v| Condition::Match(v.into()));
    owner(c, |a| {
        a.put_resource(ResourceKind::Camera, id, condition, body)
    })
}
fn settings() -> recorder::Settings {
    recorder::Settings {
        footage: "/unused/footage".into(),
        index: "/unused/index.db".into(),
        listen: "127.0.0.1:0".parse().unwrap(),
        segment_seconds: 60,
        quota_bytes: None,
        defaults: recorder::Policy::default(),
    }
}
/// What the catalog, the recorder's plan (taken, recorded) and the stored item say of a camera's sound.
type Said = (Option<String>, (bool, bool), Option<String>);
fn sound_of(c: &mut Control, id: &Id) -> Said {
    owner(c, |a| {
        let snapshot = serde_json::to_value(a.snapshot(200, None)?)?;
        let catalog = snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["resource"]["kind"] == "catalog" && e["id"] == id.as_str())
            .unwrap()["resource"]["data"]["sound"]
            .as_str()
            .map(str::to_owned);
        let plan = a.recording_plan(None, &settings())?.unwrap();
        let taken: Vec<_> = plan
            .profiles
            .iter()
            .filter(|p| p.camera == *id)
            .map(|p| (p.sound, p.record_sound))
            .collect();
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0], taken[1]);
        let item = a.resource(ResourceKind::Camera, id)?;
        Ok((
            catalog,
            taken[0],
            item.value["sound"].as_str().map(str::to_owned),
        ))
    })
    .unwrap()
}
const RECORDED: fn() -> Said = || {
    (
        Some("recorded".into()),
        (true, true),
        Some("recorded".into()),
    )
};
const LIVE: fn() -> Said = || (Some("live".into()), (true, false), Some("live".into()));
const OFF: fn() -> Said = || (Some("off".into()), (false, false), Some("off".into()));
/// How many cameras something was said about.
fn said(c: &Control) -> i64 {
    c.db.query_row("SELECT count(*) FROM control_camera_sound", [], |r| {
        r.get(0)
    })
    .unwrap()
}

#[test]
fn a_camera_keeps_its_sound_until_its_own_write_and_nothing_else_changes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (front, back) = (id().unwrap(), id().unwrap());
    // The microphone of a camera that is added is off, unless whoever adds it says otherwise.
    let created = put(&mut c, &front, None, body("Front", None)).unwrap();
    assert_eq!(sound_of(&mut c, &front), OFF());
    assert_eq!(said(&c), 1);
    let quiet = id().unwrap();
    put(&mut c, &quiet, None, {
        let mut quiet = body("Quiet", Some("recorded"));
        quiet["endpoints"] = json!({ "main": "rtsp://127.0.0.1/quiet" });
        quiet
    })
    .unwrap();
    assert_eq!(sound_of(&mut c, &quiet), RECORDED());
    assert_eq!(said(&c), 2);
    // One nobody has said anything about, as every camera from before this existed, is heard live only, and stays so when
    // it is written by a client that says nothing of it.
    c.db.execute("DELETE FROM control_camera_sound", [])
        .unwrap();
    assert_eq!(sound_of(&mut c, &front), LIVE());
    let created = put(&mut c, &front, Some(created.version), body("Entry", None)).unwrap();
    assert_eq!(sound_of(&mut c, &front), LIVE());
    assert_eq!(said(&c), 0);
    // What this server doesn't know is off.
    c.db.execute(
        "INSERT INTO control_camera_sound VALUES(?,'loud')",
        [front.as_str()],
    )
    .unwrap();
    assert_eq!(sound_of(&mut c, &front), OFF());
    for wrong in ["loud", "on", ""] {
        let refused = put(
            &mut c,
            &front,
            Some(created.version),
            body("Front", Some(wrong)),
        );
        assert_eq!(refused.unwrap_err().code(), Some("malformed"), "{wrong}");
    }
    let off = put(
        &mut c,
        &front,
        Some(created.version),
        body("Front", Some("off")),
    )
    .unwrap();
    assert_eq!(sound_of(&mut c, &front), OFF());
    // A write that says nothing of it, as an older client's, keeps it.
    let renamed = put(&mut c, &front, Some(off.version), body("Porch", None)).unwrap();
    assert_eq!(sound_of(&mut c, &front), OFF());

    // Copying everything there is to copy leaves the other camera's on, and the other way round leaves it off.
    let second = put(&mut c, &back, None, body("Back", Some("live"))).unwrap();
    let every = || {
        vec![
            Section::Recording,
            Section::Retention,
            Section::Video,
            Section::CameraEvents,
        ]
    };
    let mut copy = |from: (&Id, sw_api::Version), to: (&Id, sw_api::Version)| {
        let key = id().unwrap();
        owner(&mut c, |a| {
            a.copy_settings(
                CopySettings {
                    source: PutTarget {
                        camera_id: from.0.clone(),
                        version: from.1,
                    },
                    targets: vec![PutTarget {
                        camera_id: to.0.clone(),
                        version: to.1,
                    }],
                    sections: every(),
                },
                receipt(&key),
            )
        })
        .unwrap()[0]
            .version
    };
    let second = copy((&front, renamed.version), (&back, second.version));
    let first = copy((&back, second), (&front, renamed.version));
    assert_eq!(sound_of(&mut c, &back), LIVE());
    assert_eq!(sound_of(&mut c, &front), OFF());

    // A settings file neither says so nor may ask for it, and reading one back changes no camera's.
    let (_, text) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    let said_of_cameras = toml::from_str::<toml::Table>(&text).unwrap()["cameras"].to_string();
    assert!(!said_of_cameras.contains("sound"), "{text}");
    let import = |c: &mut Control, text: &str| {
        owner(c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), text)
        })
    };
    import(&mut c, &text.replace("\"Porch\"", "\"Door\"")).unwrap();
    assert_eq!(sound_of(&mut c, &front), OFF());
    assert_eq!(sound_of(&mut c, &back), LIVE());
    let asking = text.replace("name = \"Back\"", "name = \"Back\"\nsound = \"off\"");
    assert_ne!(asking, text);
    assert_eq!(
        import(&mut c, &asking).unwrap_err().code(),
        Some("malformed")
    );

    let version = owner(&mut c, |a| a.resource(ResourceKind::Camera, &front))
        .unwrap()
        .version;
    assert_ne!(version, first);
    let on = put(&mut c, &front, Some(version), body("Door", Some("live"))).unwrap();
    assert_eq!(sound_of(&mut c, &front), LIVE());
    // The server before this one kept the other answer: a row for a camera with its sound on.
    c.db.execute(
        "INSERT OR REPLACE INTO control_camera_sound VALUES(?,'live')",
        [front.as_str()],
    )
    .unwrap();
    assert_eq!(sound_of(&mut c, &front), LIVE());
    put(&mut c, &front, Some(on.version), body("Door", Some("off"))).unwrap();
    assert_eq!(sound_of(&mut c, &front), OFF());
}

#[test]
fn hearing_is_a_permission_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (loud, quiet) = (id().unwrap(), id().unwrap());
    put(&mut c, &loud, None, body("Loud", None)).unwrap();
    put(&mut c, &quiet, None, body("Quiet", Some("off"))).unwrap();
    let grant = |camera: &Id, live, sound| PutGrant {
        camera_id: camera.clone(),
        live,
        playback: true,
        sound,
        talk: false,
    };
    let admin = id().unwrap();
    owner(&mut c, |a| {
        a.put_user(
            &admin,
            Condition::Create,
            PutUser {
                can_switch_mode: None,
                may_send_links: None,
                name: "Admin".into(),
                email: None,
                role: Role::Admin,
                grants: vec![],
            },
        )
    })
    .unwrap();
    let person = |c: &mut Control, own: Vec<PutGrant>, key: Vec<PutGrant>| -> IssuedToken {
        let user = id().unwrap();
        owner(c, |a| {
            a.put_user(
                &user,
                Condition::Create,
                PutUser {
                    can_switch_mode: None,
                    may_send_links: None,
                    name: "Viewer".into(),
                    email: None,
                    role: Role::Viewer,
                    grants: own,
                },
            )
        })
        .unwrap();
        let action = id().unwrap();
        owner(c, |a| {
            a.key(
                IssueKey {
                    user_id: user.clone(),
                    name: "Key".into(),
                    expires_us: None,
                    grants: key,
                },
                receipt(&action),
            )
        })
        .unwrap()
    };
    let hears = |c: &mut Control, token: &IssuedToken, camera: &Id| {
        let value = token.token.as_ref().unwrap().expose().to_owned();
        c.read(
            Credential::Token {
                value: &value,
                cookie: false,
            },
            "test",
            |a| {
                a.camera_access(camera, true, false)?;
                a.camera_sound(camera)
            },
        )
        .map_err(|e| e.code().unwrap().to_owned())
    };
    let forbidden = Err("forbidden".to_owned());
    // Watching everything doesn't include hearing, and a key can't give more than its person has.
    let watcher = person(
        &mut c,
        vec![grant(&loud, true, false)],
        vec![grant(&loud, true, true)],
    );
    assert_eq!(hears(&mut c, &watcher, &loud), forbidden);
    let careful = person(
        &mut c,
        vec![grant(&loud, true, true)],
        vec![grant(&loud, true, false)],
    );
    assert_eq!(hears(&mut c, &careful, &loud), forbidden);
    let both = |camera: &Id| vec![grant(camera, true, true)];
    let listener = person(&mut c, both(&loud), both(&loud));
    assert_eq!(hears(&mut c, &listener, &loud), Ok(()));
    // Nor does hearing include a camera that is turned off, even for an administrator.
    let other = person(&mut c, both(&quiet), both(&quiet));
    assert_eq!(
        hears(&mut c, &other, &quiet),
        Err("unsupported_feature".into())
    );
    let all = owner(&mut c, |a| {
        Ok((
            a.camera_sound(&loud).is_ok(),
            a.camera_sound(&quiet).is_ok(),
        ))
    });
    assert_eq!(all.unwrap(), (true, false));
}

#[test]
fn what_was_recorded_is_heard_with_playback_and_what_is_live_with_live() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = id().unwrap();
    let made = put(&mut c, &camera, None, body("Hall", None)).unwrap();
    let admin = id().unwrap();
    owner(&mut c, |a| {
        a.put_user(
            &admin,
            Condition::Create,
            PutUser {
                can_switch_mode: None,
                may_send_links: None,
                name: "Admin".into(),
                email: None,
                role: Role::Admin,
                grants: vec![],
            },
        )
    })
    .unwrap();
    // Its sound is off by now: what was recorded before is still there to hear.
    put(
        &mut c,
        &camera,
        Some(made.version),
        body("Hall", Some("off")),
    )
    .unwrap();
    let mut asks = |live, playback, sound| {
        let (user, action) = (id().unwrap(), id().unwrap());
        let grants = vec![PutGrant {
            camera_id: camera.clone(),
            live,
            playback,
            sound,
            talk: false,
        }];
        owner(&mut c, |a| {
            a.put_user(
                &user,
                Condition::Create,
                PutUser {
                    can_switch_mode: None,
                    may_send_links: None,
                    name: "Viewer".into(),
                    email: None,
                    role: Role::Viewer,
                    grants: grants.clone(),
                },
            )
        })
        .unwrap();
        let key = owner(&mut c, |a| {
            a.key(
                IssueKey {
                    user_id: user.clone(),
                    name: "Key".into(),
                    expires_us: None,
                    grants,
                },
                receipt(&action),
            )
        })
        .unwrap();
        let token = key.token.as_ref().unwrap().expose().to_owned();
        let by = Credential::Token {
            value: &token,
            cookie: false,
        };
        c.read(by, "test", |a| {
            let week = SOUND_COVERAGE_US;
            let looks = |span| a.sound_coverage(&camera, 0, span).map(|_| ());
            let code = |r: Result<()>| r.err().and_then(|e| e.code().map(str::to_owned));
            Ok((
                code(a.recorded_sound(&camera)),
                code(looks(week)),
                code(looks(week + 1)),
            ))
        })
        .unwrap()
    };
    let code = |c: &str| Some(c.to_owned());
    assert_eq!(asks(false, true, true), (None, None, code("invalid_value")));
    let forbidden = || (code("forbidden"), code("forbidden"), code("forbidden"));
    assert_eq!(asks(true, true, false), forbidden());
    // Somebody who may not play back learns nothing of it.
    let hidden = || (code("forbidden"), code("not_found"), code("not_found"));
    assert_eq!(asks(true, false, true), hidden());
    let admin = owner(&mut c, |a| a.recorded_sound(&camera));
    assert!(admin.is_ok());
}

#[test]
fn deleting_recorded_sound_is_kept_for_the_recorder_and_done_once_for_one_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (camera, action) = (id().unwrap(), id().unwrap());
    put(&mut c, &camera, None, body("Hall", None)).unwrap();
    let before = |c: &mut Control| {
        owner(c, |a| {
            let plan = a.recording_plan(None, &settings())?.unwrap();
            let name = plan.profiles[0].archive_name.clone();
            Ok((plan.version, plan.sound_deleted.get(&name).copied()))
        })
        .unwrap()
    };
    let (version, none) = before(&mut c);
    assert_eq!(none, None);
    let asked = now_us().unwrap();
    owner(&mut c, |a| {
        a.delete_recorded_sound(&camera, None, &receipt(&action))
    })
    .unwrap();
    let mut c = {
        drop(c);
        Control::open(dir.path()).unwrap()
    };
    let (later, until) = before(&mut c);
    assert!(later > version && until.unwrap() >= asked);
    owner(&mut c, |a| {
        a.delete_recorded_sound(&camera, None, &receipt(&action))
    })
    .unwrap();
    assert_eq!(before(&mut c), (later, until));
    let unknown = owner(&mut c, |a| {
        a.delete_recorded_sound(&id()?, None, &receipt(&id()?))
    });
    assert_eq!(unknown.unwrap_err().code(), Some("not_found"));
    // The clock was put back an hour: what is recorded already, later than now, goes too.
    let ahead = now_us().unwrap() + 3_600_000_000;
    let action = id().unwrap();
    owner(&mut c, |a| {
        a.delete_recorded_sound(&camera, Some(ahead), &receipt(&action))
    })
    .unwrap();
    assert!(before(&mut c).1.unwrap() > ahead);
}

#[test]
fn a_grant_from_before_the_permission_existed_reads_as_not_hearing() {
    let old = json!({"camera_id": "aaaaaaaa-0000-4000-8000-00000000000a", "live": true, "playback": true});
    let grant: sw_api::Grant = serde_json::from_value(old.clone()).unwrap();
    assert!(!grant.sound);
    assert_eq!(serde_json::to_value(&grant).unwrap(), old);
}

/// The kind, id and value of everything an older server reads that sound could be in, and its journal.
fn kept(c: &Control) -> String {
    let mut rows: Vec<String> = c
        .db
        .prepare("SELECT value FROM control_items WHERE kind IN ('camera','catalog','user','key') AND value IS NOT NULL")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    rows.extend(
        // The backup has a setting of its own by that name.
        c.db.prepare(
            "SELECT changes FROM control_journal WHERE changes NOT LIKE '%\"kind\":\"backup\"%'",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap()),
    );
    rows.join("\n")
}

#[test]
fn an_older_server_finds_nothing_it_does_not_know_and_what_it_saves_keeps_the_sound() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (camera, other, admin, viewer) =
        (id().unwrap(), id().unwrap(), id().unwrap(), id().unwrap());
    let first = put(&mut c, &camera, None, body("Drive", None)).unwrap();
    put(&mut c, &other, None, body("Porch", None)).unwrap();
    let (generation, revision) = owner(&mut c, |a| Ok((a.generation()?, a.revision()?))).unwrap();
    put(
        &mut c,
        &camera,
        Some(first.version),
        body("Drive", Some("off")),
    )
    .unwrap();
    let person = |c: &mut Control, who: &Id, condition, role, grants: Vec<PutGrant>| {
        owner(c, |a| {
            a.put_user(
                who,
                condition,
                PutUser {
                    can_switch_mode: None,
                    may_send_links: None,
                    name: "Person".into(),
                    email: None,
                    role,
                    grants,
                },
            )
        })
        .unwrap()
    };
    let grant = |camera: &Id, sound| PutGrant {
        camera_id: camera.clone(),
        live: true,
        playback: true,
        sound,
        talk: false,
    };
    person(&mut c, &admin, Condition::Create, Role::Admin, vec![]);
    let user = person(
        &mut c,
        &viewer,
        Condition::Create,
        Role::Viewer,
        vec![grant(&camera, true), grant(&other, false)],
    );
    let action = id().unwrap();
    let key = owner(&mut c, |a| {
        a.key(
            IssueKey {
                user_id: viewer.clone(),
                name: "Key".into(),
                expires_us: None,
                grants: vec![grant(&camera, true)],
            },
            receipt(&action),
        )
    })
    .unwrap();
    assert!(key.item.value.grants.as_ref().unwrap()[0].sound);

    let text = kept(&c);
    assert!(!text.contains("sound"), "{text}");
    // Everybody is still told: the camera, its catalog entry, the person and the key, as they are and as they changed.
    let told = |c: &mut Control| {
        owner(c, |a| {
            let snapshot = serde_json::to_value(a.snapshot(200, None)?)?;
            let (mut changes, mut cursor) = (String::new(), revision);
            while let (Some(event), at) = a.next_event(&generation, cursor, cursor)? {
                changes += &serde_json::to_string(&event)?;
                cursor = at;
            }
            let says = |text: &str| text.matches("\"sound\":").count();
            Ok((says(&snapshot.to_string()), says(&changes)))
        })
        .unwrap()
    };
    // And the backup's own setting.
    assert_eq!(told(&mut c), (6 + 1, 4));
    let hears = |c: &mut Control| {
        owner(c, |a| {
            Ok(a.user(&viewer)?
                .value
                .grants
                .iter()
                .map(|g| g.sound)
                .collect::<Vec<_>>())
        })
        .unwrap()
    };
    assert_eq!(hears(&mut c), [true, false]);

    // An older server saves the camera and the person as it knows them.
    for (kind, id, name) in [("camera", &camera, "Gate"), ("user", &viewer, "Sam")] {
        c.db.execute(
            "UPDATE control_items SET version=version+1,value=json_set(value,'$.name',?) WHERE kind=? AND id=?",
            [name, kind, id.as_str()],
        )
        .unwrap();
    }
    let mut c = {
        drop(c);
        Control::open(dir.path()).unwrap()
    };
    assert_eq!(sound_of(&mut c, &camera), OFF());
    assert_eq!(hears(&mut c), [true, false]);
    // It takes the camera away from the person and gives it back: hearing doesn't come back with it.
    let whole: String =
        c.db.query_row(
            "SELECT value FROM control_items WHERE kind='user' AND id=?",
            [viewer.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    for value in [r#"{"name":"Sam","role":"viewer","grants":[]}"#, &whole] {
        c.db.execute(
            "UPDATE control_items SET version=version+1,value=? WHERE kind='user' AND id=?",
            [value, viewer.as_str()],
        )
        .unwrap();
    }
    assert_eq!(hears(&mut c), [false, false]);
    assert_ne!(u64::from(user.version), 0);
    // A removed camera leaves nothing behind.
    c.db.execute(
        "UPDATE control_items SET value=NULL WHERE kind='camera' AND id=?",
        [camera.as_str()],
    )
    .unwrap();
    let left: i64 =
        c.db.query_row(
            "SELECT (SELECT count(*) FROM control_camera_sound WHERE camera=?1)
                +(SELECT count(*) FROM control_hearing WHERE camera=?1)",
            [camera.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}
