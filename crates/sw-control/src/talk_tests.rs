//! Talking through a camera: the setting and the right, what an older server finds, who is told, and the log.
use super::*;
use serde_json::{Value, json};
use sw_api::{Event, IssueKey, PutGrant, PutUser, Resource, Role, SpeakerHealth};

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}
fn body(name: &str, speaker: Option<&str>) -> Value {
    let mut body = json!({
        "name": name, "enabled": true,
        "endpoints": { "main": "rtsp://127.0.0.1/main", "sub": "rtsp://127.0.0.1/sub" },
        "settings": { "main": [], "sub": [] }
    });
    if let Some(speaker) = speaker {
        body["speaker"] = json!(speaker);
    }
    body
}
fn put(c: &mut Control, id: &Id, body: Value) -> Result<sw_api::Item<Value>> {
    owner(c, |a| {
        let condition = match a.resource(ResourceKind::Camera, id) {
            Ok(item) => Condition::Match(item.version.into()),
            Err(_) => Condition::Create,
        };
        a.put_resource(ResourceKind::Camera, id, condition, body)
    })
}
/// The camera answers that it has a speaker, or whatever `state` says.
fn answer(c: &mut Control, id: &Id, state: &str) {
    owner(c, |a| {
        let address = a.speaker_target(id)?.unwrap().address;
        let speaker = SpeakerHealth {
            state: state.into(),
            offered: vec!["AAC".into()],
            reason: None,
            turned_off: None,
        };
        a.speaker_found(id, &address, &speaker)
    })
    .unwrap();
}
/// What the catalog and the stored item say: whether it can be talked through, and the setting.
fn says(c: &mut Control, id: &Id) -> (bool, String) {
    owner(c, |a| {
        let catalog = a.resource(ResourceKind::Catalog, id)?.value;
        let camera = a.resource(ResourceKind::Camera, id)?.value;
        Ok((
            catalog["talk"].as_bool().unwrap(),
            camera["speaker"].as_str().unwrap().to_owned(),
        ))
    })
    .unwrap()
}
fn grant(camera: &Id, live: bool, talk: bool) -> PutGrant {
    PutGrant {
        camera_id: camera.clone(),
        live,
        playback: true,
        sound: false,
        talk,
    }
}
fn person(c: &mut Control, name: &str, role: Role, grants: Vec<PutGrant>) -> Id {
    let user = id().unwrap();
    owner(c, |a| {
        let put = PutUser {
            can_switch_mode: None,
            may_send_links: None,
            name: name.into(),
            email: None,
            role,
            grants,
        };
        a.put_user(&user, Condition::Create, put)
    })
    .unwrap();
    user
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
/// The secret of a phone this person signed in on.
fn phone(c: &mut Control, user: &Id) -> String {
    let (pairing, redeeming) = (id().unwrap(), id().unwrap());
    // Only somebody signed in pairs another device.
    let (code, _) = owner(c, |a| a.pair(user, receipt(&pairing))).unwrap();
    let input = json!({"code":code.expose(),"name":"Phone","delivery":"bearer"});
    let input = serde_json::from_value(input).unwrap();
    let issued = c.redeem(input, receipt(&redeeming), "test").unwrap();
    issued.response.token.unwrap().expose().to_owned()
}
fn bearer(value: &str) -> Credential<'_> {
    Credential::Token {
        value,
        cookie: false,
    }
}
fn may(c: &mut Control, token: &str, camera: &Id) -> std::result::Result<(), NoTalk> {
    c.read(bearer(token), "test", |a| a.may_talk(camera))
        .unwrap()
}

#[test]
fn a_camera_is_talked_through_when_it_has_a_speaker_and_until_it_is_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = id().unwrap();
    put(&mut c, &camera, body("Front", None)).unwrap();
    // On, but nothing is known of a speaker yet.
    assert_eq!(says(&mut c, &camera), (false, "on".into()));
    let known =
        |c: &mut Control| owner(c, |a| Ok(a.speaker_target(&camera)?.unwrap().known)).unwrap();
    assert!(!known(&mut c));
    answer(&mut c, &camera, "no");
    assert!(known(&mut c));
    assert_eq!(says(&mut c, &camera), (false, "on".into()));
    answer(&mut c, &camera, "yes");
    assert_eq!(says(&mut c, &camera), (true, "on".into()));

    let refused = put(&mut c, &camera, body("Front", Some("loud")));
    assert_eq!(refused.unwrap_err().code(), Some("malformed"));
    put(&mut c, &camera, body("Front", Some("off"))).unwrap();
    assert_eq!(says(&mut c, &camera), (false, "off".into()));
    // Neither an older client's write nor a settings file changes it, and a file may not ask.
    put(&mut c, &camera, body("Porch", None)).unwrap();
    assert_eq!(says(&mut c, &camera), (false, "off".into()));
    let (_, text) = owner(&mut c, |a| a.export_config_schema(2)).unwrap();
    assert!(!text.contains("speaker"), "{text}");
    let import = |c: &mut Control, text: &str| {
        owner(c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), text)
        })
    };
    import(&mut c, &text.replace("\"Porch\"", "\"Door\"")).unwrap();
    assert_eq!(says(&mut c, &camera), (false, "off".into()));
    let asking = text.replace("name = \"Porch\"", "name = \"Porch\"\nspeaker = \"on\"");
    assert_ne!(asking, text);
    assert_eq!(
        import(&mut c, &asking).unwrap_err().code(),
        Some("malformed")
    );
    put(&mut c, &camera, body("Door", Some("on"))).unwrap();
    assert_eq!(says(&mut c, &camera), (true, "on".into()));

    // The server turns it off by itself and says why, until a person has set it again.
    let why = |c: &mut Control| owner(c, |a| Ok(a.speaker(&camera)?.turned_off)).unwrap();
    owner(&mut c, |a| a.turn_speaker_off(&camera)).unwrap();
    assert_eq!(says(&mut c, &camera), (false, "off".into()));
    assert_eq!(why(&mut c).as_deref(), Some("recording_broke"));
    put(&mut c, &camera, body("Door", Some("off"))).unwrap();
    assert_eq!(why(&mut c).as_deref(), Some("recording_broke"));
    put(&mut c, &camera, body("Door", Some("on"))).unwrap();
    assert_eq!((says(&mut c, &camera).0, why(&mut c)), (true, None));

    // At another address it is asked again, and an answer that was on its way from the old one is dropped.
    let old = owner(&mut c, |a| Ok(a.speaker_target(&camera)?.unwrap().address)).unwrap();
    let mut moved = body("Door", None);
    moved["endpoints"]["sub"] = json!("rtsp://127.0.0.1/elsewhere");
    put(&mut c, &camera, moved).unwrap();
    assert!(!known(&mut c));
    owner(&mut c, |a| {
        let mut late = a.speaker(&camera)?;
        late.state = "no".into();
        a.speaker_found(&camera, &old, &late)
    })
    .unwrap();
    assert!(!known(&mut c));
    assert_eq!(says(&mut c, &camera), (true, "on".into()));
}

#[test]
fn talking_is_a_right_of_its_own_and_a_key_never_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (front, back) = (id().unwrap(), id().unwrap());
    for camera in [&front, &back] {
        put(&mut c, camera, body("Camera", None)).unwrap();
    }
    answer(&mut c, &front, "yes");
    let admin = person(&mut c, "Admin", Role::Admin, vec![]);
    // Seeing and hearing a camera doesn't include talking through it.
    let mut hears = grant(&front, true, false);
    hears.sound = true;
    let watcher = person(&mut c, "Watcher", Role::Viewer, vec![hears]);
    let talker = person(
        &mut c,
        "Talker",
        Role::Viewer,
        vec![grant(&front, true, true)],
    );
    let blind = person(
        &mut c,
        "Blind",
        Role::Viewer,
        vec![grant(&front, false, true)],
    );
    let [admin, watcher, talking, blind] =
        [&admin, &watcher, &talker, &blind].map(|user| phone(&mut c, user));
    assert_eq!(may(&mut c, &admin, &front), Ok(()));
    assert_eq!(may(&mut c, &admin, &back), Err(NoTalk::NoSpeaker));
    assert_eq!(may(&mut c, &watcher, &front), Err(NoTalk::Forbidden));
    assert_eq!(may(&mut c, &talking, &front), Ok(()));
    assert_eq!(may(&mut c, &talking, &back), Err(NoTalk::Forbidden));
    assert_eq!(may(&mut c, &blind, &front), Err(NoTalk::Forbidden));

    let key = |c: &mut Control, talk| {
        let action = id().unwrap();
        owner(c, |a| {
            let key = IssueKey {
                user_id: talker.clone(),
                name: "Key".into(),
                expires_us: None,
                grants: vec![grant(&front, true, talk)],
            };
            a.key(key, receipt(&action))
        })
    };
    assert_eq!(key(&mut c, true).unwrap_err().code(), Some("invalid_value"));
    let issued = key(&mut c, false).unwrap().token.unwrap();
    assert_eq!(may(&mut c, issued.expose(), &front), Err(NoTalk::Forbidden));

    put(&mut c, &front, body("Camera", Some("off"))).unwrap();
    assert_eq!(may(&mut c, &admin, &front), Err(NoTalk::Off));
    assert_eq!(may(&mut c, &talking, &front), Err(NoTalk::Off));
}

/// Everything an older server reads that any of this could be in, and its journal.
fn kept(c: &Control) -> String {
    let read = |sql: &str| -> Vec<String> {
        let mut q = c.db.prepare(sql).unwrap();
        let rows = q.query_map([], |r| r.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    };
    let mut rows = read(
        "SELECT value FROM control_items WHERE kind IN ('camera','catalog','health','user','key') AND value IS NOT NULL",
    );
    rows.extend(read("SELECT changes FROM control_journal"));
    rows.join("\n")
}

#[test]
fn an_older_server_finds_nothing_it_does_not_know_and_what_it_saves_keeps_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (camera, other) = (id().unwrap(), id().unwrap());
    put(&mut c, &camera, body("Drive", None)).unwrap();
    put(&mut c, &other, body("Porch", None)).unwrap();
    answer(&mut c, &camera, "yes");
    put(&mut c, &camera, body("Drive", Some("off"))).unwrap();
    person(&mut c, "Admin", Role::Admin, vec![]);
    let viewer = person(
        &mut c,
        "Sam",
        Role::Viewer,
        vec![grant(&camera, true, true), grant(&other, true, false)],
    );
    let text = kept(&c);
    for word in ["speaker", "\"talk\"", "AAC"] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    // It saves the camera and the person as it knows them.
    for (kind, id) in [("camera", &camera), ("user", &viewer)] {
        c.db.execute(
            "UPDATE control_items SET version=version+1,value=json_set(value,'$.name','New') WHERE kind=? AND id=?",
            [kind, id.as_str()],
        )
        .unwrap();
    }
    drop(c);
    let mut c = Control::open(dir.path()).unwrap();
    assert_eq!(says(&mut c, &camera), (false, "off".into()));
    let talks = |c: &mut Control| {
        owner(c, |a| {
            Ok(a.user(&viewer)?
                .value
                .grants
                .iter()
                .map(|g| g.talk)
                .collect::<Vec<_>>())
        })
        .unwrap()
    };
    assert_eq!(talks(&mut c), [true, false]);
    // It takes the camera away from the person and gives it back: the right to talk doesn't come back with it.
    let whole: String =
        c.db.query_row(
            "SELECT value FROM control_items WHERE kind='user' AND id=?",
            [viewer.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    for value in [r#"{"name":"New","role":"viewer","grants":[]}"#, &whole] {
        c.db.execute(
            "UPDATE control_items SET version=version+1,value=? WHERE kind='user' AND id=?",
            [value, viewer.as_str()],
        )
        .unwrap();
    }
    assert_eq!(talks(&mut c), [false, false]);
}

#[test]
fn who_talks_is_shown_to_those_who_see_the_camera_and_written_down_for_administrators() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera = id().unwrap();
    put(&mut c, &camera, body("Front", None)).unwrap();
    answer(&mut c, &camera, "yes");
    let admin = person(&mut c, "Admin", Role::Admin, vec![]);
    let sam = person(
        &mut c,
        "Sam",
        Role::Viewer,
        vec![grant(&camera, true, true)],
    );
    let past = person(
        &mut c,
        "Past",
        Role::Viewer,
        vec![grant(&camera, false, false)],
    );
    let [admin, sam, past] = [&admin, &sam, &past].map(|user| phone(&mut c, user));
    let shown = |c: &mut Control, token: &str| -> Vec<String> {
        let snapshot = c.read(bearer(token), "test", |a| a.snapshot(200, None));
        let items = snapshot.unwrap().items;
        let names = items.into_iter().filter_map(|e| match e.resource {
            Resource::Talking { data } => Some(data.name),
            _ => None,
        });
        names.collect()
    };
    let cursor = |c: &mut Control, token: &str| {
        c.read(bearer(token), "test", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap()
    };
    let changes = |c: &mut Control, token: &str, (generation, at): &(Id, u64)| {
        let mut ops = vec![];
        let mut at = *at;
        while let (Some(event), next) = c
            .read(bearer(token), "test", |a| a.next_event(generation, at, at))
            .unwrap()
        {
            let Event::Transaction { changes, .. } = event else {
                panic!("a reset")
            };
            ops.extend(
                changes
                    .iter()
                    .map(|c| serde_json::to_value(c).unwrap()["op"].clone()),
            );
            at = next;
        }
        ops
    };
    let (watching, playing) = (cursor(&mut c, &sam), cursor(&mut c, &past));
    let began = c
        .authorized(bearer(&sam), "test", |a| a.talk_began(&camera))
        .unwrap()
        .unwrap();
    assert_eq!(shown(&mut c, &admin), ["Sam"]);
    assert_eq!(shown(&mut c, &sam), ["Sam"]);
    assert!(shown(&mut c, &past).is_empty());
    let log = |c: &mut Control, token: &str| {
        c.read(bearer(token), "test", |a| a.talks(&camera, 50, None))
            .map(|page| page.items)
    };
    assert!(log(&mut c, &admin).unwrap()[0]["duration_us"].is_null());
    owner(&mut c, |a| a.talk_ended(&camera, began.seq, 2_500_000)).unwrap();
    assert!(shown(&mut c, &admin).is_empty());
    assert_eq!(changes(&mut c, &sam, &watching), ["upsert", "remove"]);
    assert!(changes(&mut c, &past, &playing).is_empty());
    assert_eq!(log(&mut c, &sam).unwrap_err().code(), Some("forbidden"));

    // One that a stopped server left behind isn't going on after its next start, and older than 90 days it is gone.
    c.authorized(bearer(&admin), "test", |a| a.talk_began(&camera))
        .unwrap()
        .unwrap();
    c.nobody_is_talking().unwrap();
    assert!(shown(&mut c, &sam).is_empty());
    let rows = log(&mut c, &admin).unwrap();
    let told: Vec<_> = rows
        .iter()
        .map(|r| (&r["by_name"], &r["by_device"], &r["duration_us"]))
        .collect();
    assert_eq!(
        told,
        [
            (&json!("Admin"), &json!("Phone"), &Value::Null),
            (&json!("Sam"), &json!("Phone"), &json!(2_500_000))
        ]
    );
    c.db.execute(
        "UPDATE control_talks SET at_us=at_us-? WHERE by_name='Sam'",
        [sw_api::TALKS_KEPT_US],
    )
    .unwrap();
    assert_eq!(log(&mut c, &admin).unwrap().len(), 1);
}
