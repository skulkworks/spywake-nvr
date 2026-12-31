//! What a discovered device already is: the lookups behind each read of a discovery job.
use super::*;
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use serde_json::json;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn camera_at(c: &mut Control, name: &str, host: &str) -> Id {
    let camera = id().unwrap();
    let body = json!({"name":name,"enabled":false,"endpoints":{"main":format!("rtsp://{host}/main"),"sub":null},"settings":{"main":[],"sub":[]}});
    owner(c, |a| {
        a.put_resource(ResourceKind::Camera, &camera, Condition::Create, body)
    })
    .unwrap();
    camera
}

/// The statements run while `op` runs, as SQLite reports them.
fn statements<T>(c: &mut Control, op: impl FnOnce(&mut Control) -> T) -> (T, Vec<String>) {
    let seen = Arc::new(Mutex::new(vec![]));
    let into = seen.clone();
    c.db.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |e: TraceEvent<'_>| {
            if let TraceEvent::Stmt(_, sql) = e {
                into.lock().unwrap().push(sql.to_owned());
            }
        }),
    )
    .unwrap();
    let out = op(c);
    c.db.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    let seen = seen.lock().unwrap().clone();
    (out, seen)
}

/// 256 devices against 50 cameras: the cameras are read once and every key in one statement, whatever the count.
#[test]
fn a_read_of_many_devices_runs_one_statement_for_the_cameras_and_one_for_the_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let mut cameras = vec![];
    for i in 0..50 {
        cameras.push(camera_at(
            &mut c,
            &format!("Camera {i:02}"),
            &format!("192.0.2.{i}"),
        ));
    }
    // Ten of them came from discovery, under their keys.
    let mut keyed = vec![];
    for i in 0..10 {
        let camera = id().unwrap();
        let body = json!({"name":format!("Found {i}"),"enabled":false,"endpoints":{"main":format!("rtsp://198.51.100.{i}/"),"sub":null},"settings":{"main":[],"sub":[]}});
        let key = format!("urn:uuid:00000000-0000-4000-8000-{i:012}");
        owner(&mut c, |a| a.add_discovered(&key, &camera, body)).unwrap();
        keyed.push((key, camera));
    }
    let devices: Vec<(String, Vec<IpAddr>)> = (0..256)
        .map(|i| {
            let ip: IpAddr = format!("192.0.2.{}", i % 100).parse().unwrap();
            let key = match keyed.get(i) {
                Some((key, _)) => key.clone(),
                None => format!("urn:uuid:10000000-0000-4000-8000-{i:012}"),
            };
            (key, vec![ip])
        })
        .collect();
    // A read that only checks access, for the statements every read runs.
    let ((), base) = statements(&mut c, |c| {
        c.read(Credential::Owner, "unix", |a| a.admin()).unwrap()
    });
    let (known, sql) = statements(&mut c, |c| {
        c.read(Credential::Owner, "unix", |a| a.known_cameras(&devices))
            .unwrap()
    });
    let keys = sql
        .iter()
        .filter(|s| s.contains("control_discovered"))
        .count();
    assert_eq!(keys, 1, "{sql:#?}");
    assert_eq!(sql.len(), base.len() + 2, "{sql:#?}");
    for (i, found) in known.iter().enumerate() {
        let expected = match (keyed.get(i), i % 100) {
            (Some((_, camera)), _) => Some(camera.clone()),
            (None, n) if n < 50 => Some(cameras[n].clone()),
            _ => None,
        };
        assert_eq!(found.as_ref().map(|k| k.0.clone()), expected, "device {i}");
    }
}

/// A key match is the same device; an address alone is only likely, and two devices answering from
/// one address both match the camera there by address.
#[test]
fn a_key_match_is_certain_and_devices_sharing_an_address_are_each_an_address_match() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let shed = camera_at(&mut c, "Shed", "192.0.2.18:8554");
    let found = id().unwrap();
    let body = json!({"name":"Porch","enabled":false,"endpoints":{"main":"rtsp://192.0.2.30/","sub":null},"settings":{"main":[],"sub":[]}});
    owner(&mut c, |a| a.add_discovered("urn:uuid:porch", &found, body)).unwrap();
    let at = |ip: &str| vec![ip.parse::<IpAddr>().unwrap()];
    let devices = vec![
        ("urn:uuid:porch".to_owned(), at("192.0.2.18")),
        ("urn:uuid:new-a".to_owned(), at("192.0.2.18")),
        ("urn:uuid:new-b".to_owned(), at("192.0.2.18")),
        ("urn:uuid:new-c".to_owned(), at("192.0.2.99")),
    ];
    let known = c
        .read(Credential::Owner, "unix", |a| a.known_cameras(&devices))
        .unwrap();
    use sw_api::CameraMatch::{Address, Key};
    assert_eq!(
        known,
        vec![
            Some((found, "Porch".to_owned(), Key)),
            Some((shed.clone(), "Shed".to_owned(), Address)),
            Some((shed, "Shed".to_owned(), Address)),
            None,
        ]
    );
}

/// A login a camera accepted during an add is saved with that camera, in one transaction: a
/// camera that can't be saved leaves no login, and a camera already created for the same device is returned without
/// saving another.
#[test]
fn a_login_saved_with_an_add_goes_only_with_its_camera() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let camera_value = |main: &str| json!({"name":"Gate","enabled":false,"endpoints":{"main":main,"sub":null},"settings":{"main":[],"sub":[]}});
    fn new(login: &Id) -> credentials::NewLogin<'_> {
        credentials::NewLogin {
            id: login,
            name: "Synthetic at 192.0.2.40",
            username: "fixture",
            reference: "synthetic-reference",
        }
    }
    let (login, camera) = (id().unwrap(), id().unwrap());
    // A camera its checks refuse: its stream address has a query parameter the server doesn't take.
    let refused = owner(&mut c, |a| {
        a.add_discovered_with(
            "urn:uuid:gate",
            &camera,
            camera_value("rtsp://192.0.2.40/?extra=1"),
            new(&login),
        )
    });
    assert!(refused.is_err(), "{refused:?}");
    assert!(owner(&mut c, |a| a.saved_credentials()).unwrap().is_empty());
    let ((made, _), saved) = owner(&mut c, |a| {
        a.add_discovered_with(
            "urn:uuid:gate",
            &camera,
            camera_value("rtsp://192.0.2.40/"),
            new(&login),
        )
    })
    .unwrap();
    assert!(saved);
    assert_eq!(made, camera);
    let logins = owner(&mut c, |a| a.saved_credentials()).unwrap();
    assert_eq!(logins.len(), 1);
    assert_eq!(
        (
            &logins[0].id,
            logins[0].name.as_str(),
            logins[0].username.as_str(),
            logins[0].reference.as_deref()
        ),
        (
            &login,
            "Synthetic at 192.0.2.40",
            "fixture",
            Some("synthetic-reference")
        )
    );
    let value = owner(&mut c, |a| a.raw_item(ResourceKind::Camera, &camera))
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(value["credential_id"], login.as_str());
    // The same device again, with another login: the camera made before, and no login saved.
    let other = id().unwrap();
    let ((again, _), saved) = owner(&mut c, |a| {
        a.add_discovered_with(
            "urn:uuid:gate",
            &id().unwrap(),
            camera_value("rtsp://192.0.2.40/"),
            new(&other),
        )
    })
    .unwrap();
    assert!(!saved);
    assert_eq!(again, camera);
    assert_eq!(owner(&mut c, |a| a.saved_credentials()).unwrap().len(), 1);
}
