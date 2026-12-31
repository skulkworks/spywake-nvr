//! Copies of events against the running binary: the settings, a folder on the server's own disk refused with its reason,
//! the two keys of online storage in no answer that shouldn't have them, and nothing of it for a viewer.
use super::Service;
use super::review1::device_for;
use serde_json::json;

const PLACE: &str = "/v0/backup-places/00000000-0000-4000-8000-0000000000b1";

#[test]
fn copies_are_set_by_an_admin_and_never_on_the_disk_they_are_meant_to_survive() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let admin = [("Authorization", owner.as_str())];
    let info = s.request("GET", "/v0/info", &admin, None).json;
    let capabilities = info["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("backup.v1")));

    let read = s.request("GET", "/v0/backup", &admin, None);
    let mut settings = read.json["value"].clone();
    assert_eq!(settings["classes"], json!([1, 2, 3]));
    settings["motion"] = json!(true);
    let tag = read.header("ETag").unwrap().to_owned();
    let write = [("Authorization", owner.as_str()), ("If-Match", &tag)];
    let r = s.request("PUT", "/v0/backup", &write, Some(&settings));
    assert_eq!((r.status, &r.json["value"]), (200, &settings));

    let folder = s.dir.path().canonicalize().unwrap().join("copies");
    std::fs::create_dir(&folder).unwrap();
    let place = json!({
        "name": "Attic", "enabled": true, "kind": "folder",
        "settings": {"directory": folder, "keep_days": 90},
    });
    let create = [("Authorization", owner.as_str()), ("If-None-Match", "*")];
    let r = s.request("PUT", PLACE, &create, Some(&place));
    assert_eq!(
        (r.status, r.json["reason"].as_str()),
        (422, Some("same_drive")),
        "{}",
        r.json
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    let places = s.request("GET", "/v0/backup-places", &admin, None);
    assert_eq!(places.json["items"], json!([]));

    let user = "11111111-0000-4000-8000-0000000000dd";
    let body = json!({"name": "Viewer", "role": "viewer", "grants": []});
    let r = s.request("PUT", &format!("/v0/users/{user}"), &create, Some(&body));
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, user);
    let viewer = [("Authorization", viewer.as_str())];
    for path in ["/v0/backup", "/v0/backup-places"] {
        assert_eq!(s.request("GET", path, &viewer, None).status, 403, "{path}");
    }
}

#[test]
fn the_storage_key_and_the_backup_key_are_never_answered_again() {
    const SECRET: &str = "not-a-real-storage-key";
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let admin = [("Authorization", owner.as_str())];
    let act = |key: &'static str| [("Authorization", owner.as_str()), ("Idempotency-Key", key)];

    // Nobody listens there: it is tried out, and said.
    let store = json!({
        "endpoint": "http://127.0.0.1:9", "bucket": "copies", "access_key_id": "id", "keep_days": 90,
    });
    let asked = json!({"settings": store, "secret_access_key": SECRET});
    let r = s.request(
        "POST",
        &format!("{PLACE}/test"),
        &act("00000000-0000-4000-8000-000000000001"),
        Some(&asked),
    );
    assert_eq!(
        (r.status, &r.json["error"], &r.json["can_add"]),
        (200, &json!("connect"), &json!(false)),
        "{}",
        r.json
    );
    let place = json!({
        "name": "Store", "enabled": true, "kind": "s3", "settings": store, "secret_access_key": SECRET,
    });
    let create = [("Authorization", owner.as_str()), ("If-None-Match", "*")];
    let made = s.request("PUT", PLACE, &create, Some(&place));
    assert_eq!(made.status, 201, "{}", made.json);
    assert_eq!(made.json["value"]["settings"]["credential_set"], true);

    let r = s.request(
        "POST",
        "/v0/backup-key",
        &act("00000000-0000-4000-8000-000000000002"),
        None,
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let key = r.json["key"].as_str().unwrap().to_owned();
    let confirm = "/v0/backup-key/confirm";
    let r = s.request(
        "POST",
        confirm,
        &act("00000000-0000-4000-8000-000000000003"),
        Some(&json!({"last": "XXXXXXXX"})),
    );
    assert_eq!(
        (r.status, r.json["reason"].as_str()),
        (422, Some("key_mistyped"))
    );
    let last = json!({"last": key[key.len() - 8..].to_lowercase()});
    let r = s.request(
        "POST",
        confirm,
        &act("00000000-0000-4000-8000-000000000004"),
        Some(&last),
    );
    assert_eq!(r.status, 200, "{}", r.json);

    let mut said = made.bytes.clone();
    for path in [
        "/v0/backup-places",
        PLACE,
        "/v0/status",
        "/v0/configuration?schema=2",
    ] {
        let r = s.request("GET", path, &admin, None);
        assert_eq!(r.status, 200, "{path}");
        said.extend_from_slice(&r.bytes);
    }
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("copies"));
    for hidden in [SECRET, &key] {
        assert!(!said.contains(hidden), "a key was answered");
    }

    let user = "11111111-0000-4000-8000-0000000000dd";
    let body = json!({"name": "Viewer", "role": "viewer", "grants": []});
    s.request("PUT", &format!("/v0/users/{user}"), &create, Some(&body));
    let viewer = device_for(&mut s, &owner, user);
    let viewer = [
        ("Authorization", viewer.as_str()),
        ("Idempotency-Key", "00000000-0000-4000-8000-000000000005"),
    ];
    assert_eq!(
        s.request("POST", "/v0/backup-key", &viewer, None).status,
        403
    );
}
