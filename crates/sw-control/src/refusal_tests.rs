//! Each check of a storage location refuses with `invalid_value` and its own reason, through the real write.
use super::*;
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path};

fn storage(name: &str, directory: &str, purpose: &str) -> Value {
    json!({"name": name, "directory": directory, "purpose": purpose, "reserve_bytes": 0})
}

fn put(c: &mut Control, id: &Id, condition: Condition, body: Value) -> Result<sw_api::Item<Value>> {
    c.authorized(Credential::Owner, "local", |a| {
        a.put_resource(ResourceKind::Storage, id, condition, body)
    })
}

/// The reason and field of a refused write, which must be `invalid_value`.
fn reason(result: Result<sw_api::Item<Value>>) -> (&'static str, Option<String>) {
    match result {
        Err(e @ Error::Invalid { .. }) => {
            assert_eq!(e.code(), Some("invalid_value"));
            let Error::Invalid {
                reason,
                message,
                field,
            } = e
            else {
                unreachable!()
            };
            assert!(
                !message.is_empty()
                    && ["/private", "/var", "/usr", "/Volumes", "relative"]
                        .iter()
                        .all(|p| !message.contains(p)),
                "a message names no path: {message}"
            );
            (reason, field)
        }
        other => panic!("not refused with a reason: {other:?}"),
    }
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn each_storage_location_check_refuses_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let drives = tempfile::tempdir().unwrap();
    let base = drives.path().canonicalize().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let folder = |name: &str| {
        let p = base.join(name);
        std::fs::create_dir(&p).unwrap();
        p
    };
    let directory = Some("directory".to_owned());
    let refused =
        |c: &mut Control, body: Value| reason(put(c, &id().unwrap(), Condition::Create, body));

    // The checks that need no drive.
    assert_eq!(
        refused(&mut c, storage("Disk", "relative/footage", "footage")),
        ("not_absolute", directory.clone())
    );
    let plain = format!("{}/a/../b", path(&base));
    assert_eq!(
        refused(&mut c, storage("Disk", &plain, "footage")),
        ("folder_not_plain", directory.clone())
    );
    assert_eq!(
        refused(&mut c, storage("Disk", "/Volumes", "footage")),
        ("folder_too_shallow", directory.clone())
    );
    assert_eq!(
        refused(&mut c, storage("Disk", "/usr/local/footage", "footage")),
        ("system_folder", directory.clone())
    );

    // The checks of the folder itself.
    assert_eq!(
        refused(
            &mut c,
            storage("Disk", path(&base.join("missing")), "footage")
        ),
        ("folder_missing", directory.clone())
    );
    let real = folder("real");
    let link = base.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(
        refused(&mut c, storage("Disk", path(&link), "footage")),
        ("folder_link", directory.clone())
    );
    let file = base.join("file");
    std::fs::write(&file, b"not a folder").unwrap();
    assert_eq!(
        refused(&mut c, storage("Disk", path(&file), "footage")),
        ("not_a_folder", directory.clone())
    );
    let closed = folder("closed");
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(
        refused(&mut c, storage("Disk", path(&closed), "footage")),
        ("folder_no_access", directory.clone())
    );
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
    let full = folder("full");
    std::fs::write(full.join("holiday.mp4"), b"someone else's file").unwrap();
    assert_eq!(
        refused(&mut c, storage("Disk", path(&full), "footage")),
        ("folder_not_empty", directory.clone())
    );
    let read_only = folder("read-only");
    std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert_eq!(
        refused(&mut c, storage("Disk", path(&read_only), "footage")),
        ("folder_not_writable", directory.clone())
    );
    std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o755)).unwrap();

    // The checks against the other locations.
    let first = folder("first");
    let location = id().unwrap();
    put(
        &mut c,
        &location,
        Condition::Create,
        storage("First", path(&first), "footage"),
    )
    .unwrap();
    assert_eq!(
        refused(&mut c, storage("Again", path(&first), "footage")),
        ("folder_taken", directory.clone())
    );
    let index = folder("index");
    put(
        &mut c,
        &id().unwrap(),
        Condition::Create,
        storage("Index", path(&index), "index"),
    )
    .unwrap();
    assert_eq!(
        refused(
            &mut c,
            storage("Index two", path(&folder("index-two")), "index")
        ),
        ("purpose_taken", Some("purpose".to_owned()))
    );

    // The name.
    let spare = folder("spare");
    assert_eq!(
        refused(&mut c, storage("  ", path(&spare), "footage")),
        ("name_empty", Some("name".to_owned()))
    );
    assert_eq!(
        refused(&mut c, storage(&"n".repeat(257), path(&spare), "footage")),
        ("name_too_long", Some("name".to_owned()))
    );

    // A known location whose folder lost its markers (another drive at the same path), or whose markers are not files.
    std::fs::rename(&first, base.join("first-unplugged")).unwrap();
    std::fs::create_dir(&first).unwrap();
    assert_eq!(
        reason(put(
            &mut c,
            &location,
            Condition::Match(1),
            storage("Renamed", path(&first), "footage")
        )),
        ("markers_missing", directory.clone())
    );
    std::fs::remove_dir(&first).unwrap();
    std::fs::rename(base.join("first-unplugged"), &first).unwrap();
    std::fs::remove_file(first.join(".sw-volume")).unwrap();
    std::fs::create_dir(first.join(".sw-volume")).unwrap();
    assert_eq!(
        reason(put(
            &mut c,
            &location,
            Condition::Match(1),
            storage("Renamed", path(&first), "footage")
        )),
        ("markers_damaged", directory.clone())
    );

    // A new location's folder stamped for it, but marked as another location's volume.
    let marked = folder("marked");
    let fresh = id().unwrap();
    let tag: String = mac(
        &c.digest_key,
        &[
            b"location",
            fresh.as_str().as_bytes(),
            path(&marked).as_bytes(),
        ],
    )
    .unwrap()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::write(
        marked.join(locations::stamp_name(&c.installation, &fresh)),
        &tag,
    )
    .unwrap();
    std::fs::write(marked.join(".sw-volume"), "another-tag\n").unwrap();
    assert_eq!(
        reason(put(
            &mut c,
            &fresh,
            Condition::Create,
            storage("Marked", path(&marked), "footage")
        )),
        ("folder_other_location", directory.clone())
    );
}

/// A known location's marker that is a symbolic link, or that isn't text, is a damaged
/// marker, never a link in the folder's path or an error of its drive; a link in the folder's own path stays a link.
#[test]
fn a_damaged_marker_reads_as_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let drives = tempfile::tempdir().unwrap();
    let base = drives.path().canonicalize().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let first = base.join("first");
    std::fs::create_dir(&first).unwrap();
    let location = id().unwrap();
    put(
        &mut c,
        &location,
        Condition::Create,
        storage("First", path(&first), "footage"),
    )
    .unwrap();
    let marker = first.join(".sw-volume");
    let kept = std::fs::read(&marker).unwrap();
    let rename = |c: &mut Control| {
        reason(put(
            c,
            &location,
            Condition::Match(1),
            storage("Renamed", path(&first), "footage"),
        ))
    };
    let directory = Some("directory".to_owned());

    // The marker is a link to a copy of itself.
    let copy = base.join("copy-of-marker");
    std::fs::write(&copy, &kept).unwrap();
    std::fs::remove_file(&marker).unwrap();
    std::os::unix::fs::symlink(&copy, &marker).unwrap();
    assert_eq!(rename(&mut c), ("markers_damaged", directory.clone()));

    // The marker holds bytes that aren't text.
    std::fs::remove_file(&marker).unwrap();
    std::fs::write(&marker, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    assert_eq!(rename(&mut c), ("markers_damaged", directory.clone()));

    // Put back, it is the location's again: the rename goes through.
    std::fs::write(&marker, &kept).unwrap();
    put(
        &mut c,
        &location,
        Condition::Match(1),
        storage("Renamed", path(&first), "footage"),
    )
    .unwrap();
}
