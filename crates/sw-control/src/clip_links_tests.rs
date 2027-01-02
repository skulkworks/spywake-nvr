//! Who may send a clip with a link.
use super::modes_tests::{bearer, owner, receipt, with_kim};
use super::*;
use sw_api::{Grant, IssueKey, PutGrant, PutUser, Role};

const CAMERA: &str = "00000000-0000-4000-8000-00000000000a";

fn refused<T>(result: Result<T>) -> &'static str {
    match result {
        Err(Error::Rule(code)) => code,
        Err(_) => "another error",
        Ok(_) => "allowed",
    }
}

fn save(c: &mut Control, kim: &Id, may_send_links: Option<bool>, playback: bool) {
    save_hearing(c, kim, may_send_links, playback, false);
}

fn save_hearing(
    c: &mut Control,
    kim: &Id,
    may_send_links: Option<bool>,
    playback: bool,
    sound: bool,
) {
    let grants = vec![PutGrant {
        camera_id: CAMERA.to_owned().try_into().unwrap(),
        live: true,
        playback,
        sound,
        talk: false,
    }];
    let user = PutUser {
        name: "Kim".into(),
        email: None,
        role: Role::Viewer,
        grants,
        can_switch_mode: None,
        may_send_links,
    };
    owner(c, |a| {
        let version = u64::from(a.user(kim)?.version);
        a.put_user(kim, Condition::Match(version), user)
    })
    .unwrap();
}

#[test]
fn links_are_for_administrators_and_whom_they_allow_it_of_cameras_they_may_play_back() {
    let (_dir, mut c, kim, device) = with_kim();
    let camera: Id = CAMERA.to_owned().try_into().unwrap();
    owner(&mut c, |a| {
        let body = serde_json::json!({
            "name": "Driveway", "enabled": true, "credential_id": null, "template_id": null,
            "endpoints": {"main": "rtsp://127.0.0.1:554/main", "sub": null},
            "settings": {"main": [], "sub": []}
        });
        a.put_resource(ResourceKind::Camera, &camera, Condition::Create, body)
    })
    .unwrap();
    let may = |c: &mut Control, token| {
        let said = c.read(token, "10.0.0.2", |a| Ok(a.session().may_send_links));
        let source = c.read(token, "10.0.0.2", |a| a.clip_source(&camera, false));
        (said.unwrap(), refused(source))
    };
    // The server itself goes by the person, when whoever asked is no longer there.
    let goes_on = |c: &mut Control, person: &Id| {
        refused(c.read(Credential::Owner, "server", |a| {
            a.clip_source_for(person, &camera, false)
        }))
    };
    assert_eq!(may(&mut c, Credential::Owner), (true, "allowed"));
    let owner_itself = c.installation().clone();
    assert_eq!(goes_on(&mut c, &owner_itself), "allowed");

    save(&mut c, &kim, None, true);
    assert_eq!(may(&mut c, bearer(&device)), (false, "forbidden"));
    assert_eq!(goes_on(&mut c, &kim), "forbidden");
    save(&mut c, &kim, Some(true), true);
    assert_eq!(may(&mut c, bearer(&device)), (true, "allowed"));
    assert_eq!(goes_on(&mut c, &kim), "allowed");
    // A client that knows nothing of the right leaves it as it is. Live alone isn't enough.
    save(&mut c, &kim, None, false);
    assert_eq!(may(&mut c, bearer(&device)), (true, "not_found"));
    assert_eq!(goes_on(&mut c, &kim), "forbidden");

    // An integration key never may, whoever it belongs to.
    save(&mut c, &kim, None, true);
    let key = owner(&mut c, |a| {
        let all = Grant {
            camera_id: camera.clone(),
            live: true,
            playback: true,
            sound: false,
            talk: false,
        };
        let grants = vec![serde_json::from_value(serde_json::to_value(all)?)?];
        let key = IssueKey {
            user_id: kim.clone(),
            name: "Key".into(),
            expires_us: None,
            grants,
        };
        a.key(key, receipt(&id()?))
    })
    .unwrap();
    assert_eq!(may(&mut c, bearer(&key)), (false, "forbidden"));
    save(&mut c, &kim, Some(false), true);
    assert_eq!(may(&mut c, bearer(&device)), (false, "forbidden"));
}

#[test]
fn a_clip_has_sound_only_for_whoever_may_hear_the_recordings() {
    let (_dir, mut c, kim, device) = with_kim();
    let camera: Id = CAMERA.to_owned().try_into().unwrap();
    owner(&mut c, |a| {
        let body = serde_json::json!({
            "name": "Driveway", "enabled": true, "credential_id": null, "template_id": null,
            "endpoints": {"main": "rtsp://127.0.0.1:554/main", "sub": null},
            "settings": {"main": [], "sub": []}
        });
        a.put_resource(ResourceKind::Camera, &camera, Condition::Create, body)
    })
    .unwrap();
    // Whether they may hear it, and send it with sound, themselves and once they are gone.
    let may = |c: &mut Control, token| {
        let hears = c.read(token, "10.0.0.2", |a| Ok(a.may_hear_recorded(&camera)));
        let now = c.read(token, "10.0.0.2", |a| a.clip_source(&camera, true));
        let later = c.read(Credential::Owner, "server", |a| {
            a.clip_source_for(&kim, &camera, true)
        });
        (hears.unwrap(), refused(now), refused(later))
    };
    assert!(may(&mut c, Credential::Owner).0);
    save_hearing(&mut c, &kim, Some(true), true, false);
    let no = (false, "forbidden", "forbidden");
    assert_eq!(may(&mut c, bearer(&device)), no);
    save_hearing(&mut c, &kim, None, true, true);
    assert_eq!(may(&mut c, bearer(&device)), (true, "allowed", "allowed"));
    // Hearing it live is something else.
    save_hearing(&mut c, &kim, None, false, true);
    assert!(!may(&mut c, bearer(&device)).0);

    // A key goes by its own grant, and never by more than its person has.
    save_hearing(&mut c, &kim, None, true, true);
    let mut key = |sound| {
        let grant = PutGrant {
            camera_id: camera.clone(),
            live: false,
            playback: true,
            sound,
            talk: false,
        };
        let key = IssueKey {
            user_id: kim.clone(),
            name: "Key".into(),
            expires_us: None,
            grants: vec![grant],
        };
        owner(&mut c, |a| a.key(key, receipt(&id()?))).unwrap()
    };
    let (deaf, hearing) = (key(false), key(true));
    assert!(!may(&mut c, bearer(&deaf)).0);
    assert!(may(&mut c, bearer(&hearing)).0);
    save_hearing(&mut c, &kim, None, true, false);
    assert!(!may(&mut c, bearer(&hearing)).0);
}
