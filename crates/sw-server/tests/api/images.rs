//! The analysis stills on a storage location of their own (purpose `images`), against the analysis test hook and
//! fakecam's streams. The location is set, changed and removed only by `spywake analysis images move` with the server
//! stopped, and the server reads it at start; the pictures are stored and served from it; a
//! location that is away does not hold up the start, and analysis carries on without its pictures.
use super::Service;
use super::analysis::{
    CAMERA_A, SEC, add_camera, add_camera_with, analysed, analysis_state, coverage, get, incidents,
    now_us, script, wait, walk,
};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A new empty directory outside the data directory (another disk, as far as the server can tell).
fn drive(name: &str) -> (tempfile::TempDir, PathBuf) {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().canonicalize().unwrap().join(name);
    std::fs::create_dir(&dir).unwrap();
    (base, dir)
}

fn storage(directory: &Path, name: &str) -> Value {
    json!({"name":name,"directory":directory,"purpose":"images","reserve_bytes":0})
}

/// Writes `/v0/storage/{id}` (created when it is not there) and returns the status and error code.
fn put_storage(s: &Service, owner: &str, id: &str, body: &Value) -> (u16, Option<String>) {
    let path = format!("/v0/storage/{id}");
    let current = s.request("GET", &path, &[("Authorization", owner)], None);
    let tag = current.header("ETag").map(str::to_owned);
    let condition = match &tag {
        Some(tag) => ("If-Match", tag.as_str()),
        None => ("If-None-Match", "*"),
    };
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", owner), condition],
        Some(body),
    );
    (r.status, r.json["code"].as_str().map(str::to_owned))
}

/// Sets the images location to `dir` with the server stopped, as the owner does, and starts the server again.
fn move_to(s: &mut Service, dir: &Path) {
    s.stop();
    let out = s.cli(&["analysis", "images", "move", dir.to_str().unwrap(), "--yes"]);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    s.restart(true);
}

/// The configured images location's ID.
fn images_id(s: &Service, owner: &str) -> String {
    get(s, owner, "/v0/storage")["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["value"]["purpose"] == "images")
        .expect("no images location")["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Stored preview times of camera A after `from_us`.
fn pictures(s: &Service, owner: &str, from_us: i64) -> Vec<i64> {
    let p: sw_api::Pictures = serde_json::from_value(get(
        s,
        owner,
        &format!(
            "/v0/cameras/{CAMERA_A}/pictures?start_us={from_us}&end_us={}",
            now_us() + 10 * SEC
        ),
    ))
    .unwrap();
    p.times_us.into_iter().map(i64::from).collect()
}

fn picture(s: &Service, owner: &str, at_us: i64) -> crate::api::Reply {
    s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}/picture?at_us={at_us}&tolerance_us=0"),
        &[("Authorization", owner)],
        None,
    )
}

/// Every file under `dir` whose name ends in `.pack`.
fn packs(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "pack") {
                out.push(path);
            }
        }
    }
    out
}

/// The server's local diagnostics.
fn diagnostics(s: &Service) -> Value {
    let out = s.cli(&["status", "--diagnostic"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The images location `id` in `/v0/status`, and the storage component's state.
fn status(s: &Service, owner: &str, id: &str) -> (Option<Value>, String) {
    let status = get(s, owner, "/v0/status");
    let space = status["storage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == id)
        .cloned();
    (
        space,
        status["components"]["storage"].as_str().unwrap().to_owned(),
    )
}

/// Waits for an object incident of camera A that starts after `from_us` and has ended.
fn ended_incident(s: &Service, owner: &str, from_us: i64) -> Value {
    wait(40, "an ended object incident", || {
        incidents(s, owner, CAMERA_A).into_iter().find(|i| {
            i["kind"] == "object"
                && !i["end_us"].is_null()
                && i["start_us"].as_i64().unwrap() >= from_us - 5 * SEC
        })
    })
}

/// The images location is set by the move, with the server stopped, also with no pictures yet; through `/storage` an
/// images location is never added, moved or removed (409 `images_offline`, nothing written into the directory), while
/// its name can change. The stills and snapshots are stored in it and served from it, none in the data directory, and
/// the status lists it as mounted.
#[test]
fn stills_and_snapshots_are_stored_in_and_served_from_the_images_location() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let (_first_drive, first) = drive("first");
    let new_id = "00000000-0000-4000-8000-0000000001a1";
    assert_eq!(
        put_storage(&s, &owner, new_id, &storage(&first, "Stills")),
        (409, Some("images_offline".to_owned()))
    );
    assert_eq!(std::fs::read_dir(&first).unwrap().count(), 0);
    let (_drive, images) = drive("images");
    move_to(&mut s, &images);
    let id = images_id(&s, &owner);
    // Through the API: no other directory, no second location, no removal; a new name is fine.
    assert_eq!(
        put_storage(&s, &owner, &id, &storage(&first, "Stills"))
            .1
            .as_deref(),
        Some("images_offline")
    );
    assert_eq!(
        put_storage(&s, &owner, new_id, &storage(&first, "More")).0,
        422
    );
    assert_eq!(std::fs::read_dir(&first).unwrap().count(), 0);
    let item = get(&s, &owner, &format!("/v0/storage/{id}"));
    let tag = format!("\"{}\"", item["version"]);
    let r = s.request(
        "DELETE",
        &format!("/v0/storage/{id}"),
        &[("Authorization", &owner), ("If-Match", &tag)],
        None,
    );
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (409, Some("images_offline")),
        "{}",
        r.json
    );
    assert!(
        r.json["message"]
            .as_str()
            .unwrap()
            .contains("spywake analysis images move"),
        "{}",
        r.json
    );
    assert_eq!(
        put_storage(&s, &owner, &id, &storage(&images, "Pictures")).0,
        200
    );

    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    let incident = wait(40, "an incident with a snapshot", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| !i["end_us"].is_null() && !i["snapshot"].is_null())
    });
    let snapshot = incident["snapshot"]["id"].as_str().unwrap().to_owned();
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200);
    assert!(r.bytes.starts_with(b"RIFF"));
    let at = wait(20, "a stored preview picture", || {
        pictures(&s, &owner, t0 - 60 * SEC).first().copied()
    });
    let r = picture(&s, &owner, at);
    assert_eq!(r.status, 200, "{}", r.json);

    // The pictures are in the location's directory, under the store's marker; none in the data directory.
    assert!(images.join(".sw-images").is_file());
    let stored = packs(&images);
    assert!(
        stored
            .iter()
            .any(|p| p.starts_with(images.join("preview").join(CAMERA_A))),
        "{stored:?}"
    );
    assert!(
        stored
            .iter()
            .any(|p| p.starts_with(images.join("snapshot").join(CAMERA_A))),
        "{stored:?}"
    );
    assert!(packs(&s.dir.path().join("analysis")).is_empty());
    assert!(packs(&first).is_empty());

    let (space, component) = wait(20, "the status to show the location mounted", || {
        let (space, component) = status(&s, &owner, &id);
        (space.as_ref()?["mounted"] == true).then_some((space, component))
    });
    let space = space.unwrap();
    assert!(space["free_bytes"].as_u64().is_some(), "{space}");
    assert_eq!(component, "ready");
    // The location's row counts the pictures kept and names its drive; the data directory has no images row.
    let space = wait(20, "the status to count the pictures", || {
        let (space, _) = status(&s, &owner, &id);
        space.filter(|space| space["images_bytes"].as_u64().is_some_and(|n| n > 0))
    });
    assert_eq!(
        space["volume_id"].as_str().map(str::len),
        Some(32),
        "{space}"
    );
    assert_eq!(
        (&space["footage_partial"], &space["written_24h_bytes"]),
        (&json!(false), &Value::Null),
        "{space}"
    );
    assert_eq!(get(&s, &owner, "/v0/status")["data_images"], Value::Null);
    let d = diagnostics(&s);
    assert_eq!(d["analysis"]["images"]["directory"], json!(images), "{d}");
    assert_eq!(d["analysis"]["images"]["location_id"], json!(id), "{d}");
}

/// The images location away at start (its directory gone, and its first check not answering): the server starts and
/// records all the same; analysis runs and publishes its incidents, its pictures are not stored (counted), nothing is
/// written in the location's place or anywhere else, reads of stored pictures answer `unavailable`, and the status says
/// the location is not mounted. Once the location is back, pictures are stored there again.
#[test]
fn an_images_location_away_at_start_holds_up_nothing_and_pictures_resume_when_it_is_back() {
    let cam = Fakecam::start(&[]);
    let (_stall_dir, stall_base) = drive("stall");
    let stall = stall_base.join("stalled");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_IMAGES_STALL", stall.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    let (_drive, images) = drive("images");
    move_to(&mut s, &images);
    let id = images_id(&s, &owner);
    // Recorded continuously, so the recording after the restart does not depend on analysis.
    let continuous = json!([{"key":"mode","value":"continuous"}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, continuous, json!([]));
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let before = wait(30, "a stored preview picture", || {
        pictures(&s, &owner, now_us() - 120 * SEC).first().copied()
    });
    s.stop();

    // The volume is away, and the first look at its place does not answer.
    let aside = images.with_file_name("images-away");
    std::fs::rename(&images, &aside).unwrap();
    std::fs::write(&stall, b"").unwrap();
    s.restart(true);
    let restarted = now_us();
    wait(30, "footage recorded after the restart", || {
        coverage(&s, &owner, CAMERA_A, restarted)
            .iter()
            .any(|(_, end)| *end > restarted + 3 * SEC)
            .then_some(())
    });
    // Not looked at yet: pending, and not mounted; not answering once the look has gone 5 s
    // without an answer, which degrades the storage.
    let d = diagnostics(&s);
    let state = d["analysis"]["images"]["state"].clone();
    assert!(state == "pending" || state == "not_answering", "{d}");
    let (space, _) = status(&s, &owner, &id);
    assert_eq!(space.as_ref().unwrap()["mounted"], false, "{space:?}");
    wait(20, "the image directory shown not answering", || {
        (diagnostics(&s)["analysis"]["images"]["state"] == "not_answering").then_some(())
    });
    let (space, component) = status(&s, &owner, &id);
    assert_eq!(space.as_ref().unwrap()["mounted"], false, "{space:?}");
    assert_eq!(component, "degraded", "{space:?}");
    // Its row says why.
    assert_eq!(
        space.as_ref().unwrap()["fault"]["code"],
        "not_answering",
        "{space:?}"
    );
    std::fs::remove_file(&stall).unwrap();

    // Analysis carries on without its pictures.
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    ended_incident(&s, &owner, t0);
    let r = picture(&s, &owner, before);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable"))
    );
    let skipped = wait(20, "pictures counted as not stored", || {
        let n = diagnostics(&s)["analysis"]["images_skipped"].as_u64()?;
        (n > 0).then_some(n)
    });
    assert!(skipped > 0);
    let (space, component) = wait(20, "the status to show the location away", || {
        let (space, component) = status(&s, &owner, &id);
        (space.as_ref()?["mounted"] == false).then_some((space, component))
    });
    assert_eq!(component, "degraded", "{space:?}");
    assert_eq!(
        space.as_ref().unwrap()["fault"]["code"],
        "not_mounted",
        "{space:?}"
    );
    let d = diagnostics(&s);
    assert_eq!(
        d["analysis"]["image_directory"]["state"], "not_mounted",
        "{d}"
    );
    assert_eq!(d["analysis"]["images"]["state"], "away", "{d}");
    assert!(!images.exists(), "the location's place was written to");
    assert!(packs(&s.dir.path().join("analysis")).is_empty());

    // Back: pictures are stored in it again, and the old ones are served.
    std::fs::rename(&aside, &images).unwrap();
    let back = now_us();
    let after = wait(40, "a picture stored once the location is back", || {
        pictures(&s, &owner, back).first().copied()
    });
    assert_eq!(picture(&s, &owner, after).status, 200);
    assert_eq!(picture(&s, &owner, before).status, 200);
    wait(20, "the status to show the location mounted", || {
        let (space, component) = status(&s, &owner, &id);
        (space?["mounted"] == true && component == "ready").then_some(())
    });
    let d = diagnostics(&s);
    assert_eq!(d["analysis"]["images"]["state"], "verified", "{d}");
}

/// The CLI's output, both streams.
fn said(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The `packs` table's rows, path and length.
fn pack_rows(s: &Service) -> Vec<(String, i64)> {
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let mut stmt = db
        .prepare("SELECT path, bytes FROM packs ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A camera analysed until it has an ended incident with a snapshot and a stored preview: the snapshot's ID and the
/// preview's time.
fn pictures_stored(s: &Service, owner: &str, cam: &Fakecam) -> (String, i64) {
    add_camera(s, owner, cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(s, owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(s, &[walk(t0, t0 + 5 * SEC)]);
    let incident = wait(40, "an incident with a snapshot", || {
        incidents(s, owner, CAMERA_A)
            .into_iter()
            .find(|i| !i["end_us"].is_null() && !i["snapshot"].is_null())
    });
    let snapshot = incident["snapshot"]["id"].as_str().unwrap().to_owned();
    let before = wait(20, "a stored preview picture", || {
        pictures(s, owner, t0 - 60 * SEC).first().copied()
    });
    (snapshot, before)
}

/// After a move, with the server started again: the images location is `dir`, the old pictures are served, and a new
/// one is stored in `dir`.
fn served_from(s: &Service, owner: &str, dir: &Path, snapshot: &str, before: i64) {
    let list = get(s, owner, "/v0/storage");
    let location = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["value"]["purpose"] == "images")
        .cloned()
        .expect("no images location");
    assert_eq!(location["value"]["directory"], json!(dir));
    assert_eq!(location["value"]["name"], "Images");
    assert_eq!(picture(s, owner, before).status, 200);
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200);
    wait(40, "analysis running", || {
        (analysis_state(s, owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let restarted = now_us();
    let stored = packs(dir).len();
    wait(40, "a picture stored after the move", || {
        pictures(s, owner, restarted).first().copied()
    });
    assert!(packs(dir).len() >= stored);
}

/// A move that copies: `spywake analysis images move` refuses while the server runs, refuses a destination that is
/// not empty (touching nothing in it) and a store whose packs are not all whole (listing them, repairing nothing). With
/// the server stopped it claims a new directory, copies, switches and deletes the old copies; a cleanup that stops part
/// way after the switch is finished by running the command again, which says so. The server then serves the old
/// pictures and stores new ones in the new directory; moving them back to the data directory removes the location.
#[test]
fn images_move_moves_the_pictures_with_the_server_stopped() {
    use std::os::unix::fs::PermissionsExt;
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let (snapshot, before) = pictures_stored(&s, &owner, &cam);
    let data = s.dir.path().join("analysis");
    assert!(!packs(&data).is_empty());

    let (_disk, disk) = drive("disk");
    let target = disk.join("images");
    let target_arg = target.to_str().unwrap();
    let out = s.cli(&["analysis", "images", "move", target_arg, "--yes"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("the server is running"),
        "{}",
        said(&out)
    );

    s.stop();
    // A destination with something in it.
    let busy = disk.join("busy");
    std::fs::create_dir(&busy).unwrap();
    std::fs::write(busy.join("notes.txt"), b"mine").unwrap();
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        busy.to_str().unwrap(),
        "--yes",
    ]);
    assert!(!out.status.success());
    assert!(said(&out).contains("not empty"), "{}", said(&out));
    assert_eq!(std::fs::read_dir(&busy).unwrap().count(), 1);

    // A pack shorter than its rows: refused and listed, nothing repaired, nothing written at the destination.
    let rows = pack_rows(&s);
    let (short, length) = rows.last().unwrap().clone();
    let short_path = data.join(&short);
    let whole = std::fs::read(&short_path).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&short_path)
        .unwrap()
        .set_len(u64::try_from(length).unwrap() - 1)
        .unwrap();
    let out = s.cli(&["analysis", "images", "move", target_arg, "--yes"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains(&format!("{short} (short)")),
        "{}",
        said(&out)
    );
    assert!(said(&out).contains("never repairs"), "{}", said(&out));
    assert_eq!(pack_rows(&s), rows);
    assert!(!target.exists());
    std::fs::write(&short_path, &whole).unwrap();

    // The move, its cleanup stopped part way: an old folder whose entries cannot be removed.
    let moved_packs = packs(&data).len();
    let stuck = short_path.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = s.cli(&["analysis", "images", "move", target_arg, "--yes"]);
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains(&format!("moved {moved_packs} packs")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "switched: the pictures are used from {}",
            target.display()
        )),
        "{text}"
    );
    assert!(text.contains("Run the same command again"), "{text}");
    assert!(
        data.join(".sw-images").is_file(),
        "the old marker went first"
    );
    assert!(target.join(".sw-images-move").is_file());

    // The rerun with the old directory away (its drive unplugged): nothing is finished, the record stays.
    let aside = s.dir.path().join("analysis-away");
    std::fs::rename(&data, &aside).unwrap();
    let out = s.cli(&["analysis", "images", "move", target_arg, "--yes"]);
    std::fs::rename(&aside, &data).unwrap();
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("finished deleting"), "{text}");
    assert!(text.contains("could not all be deleted"), "{text}");
    assert!(
        text.contains("can be reached to finish deleting them"),
        "{text}"
    );
    assert!(target.join(".sw-images-move").is_file());
    assert!(!packs(&data).is_empty());

    let out = s.cli(&["analysis", "images", "move", target_arg, "--yes"]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("finished deleting the old copies"), "{text}");
    assert!(packs(&data).is_empty(), "old copies left: {text}");
    assert!(!data.join(".sw-images").exists());
    assert!(!target.join(".sw-images-move").exists());
    assert_eq!(packs(&target).len(), moved_packs);
    assert!(target.join(".sw-images").is_file());
    let out = s.cli(&["analysis", "images", "move", target_arg, "--yes"]);
    assert!(!out.status.success());
    assert!(said(&out).contains("already in"), "{}", said(&out));

    s.restart(true);
    served_from(&s, &owner, &target, &snapshot, before);
    assert!(packs(&data).is_empty(), "a picture went to the old folder");

    // Back to the data directory: the location goes.
    s.stop();
    let out = s.cli(&["analysis", "images", "move", "--to-data-directory", "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(packs(&target).is_empty());
    assert!(!packs(&data).is_empty());
    s.restart(true);
    let list = get(&s, &owner, "/v0/storage");
    assert!(
        !list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["value"]["purpose"] == "images"),
        "{list}"
    );
    assert_eq!(picture(&s, &owner, before).status, 200);
}

/// The trial's move: the data directory's `analysis` folder is a link to a folder on the footage disk, and that folder
/// becomes the images location. The move finds it is the same directory, copies and deletes nothing, records and stamps
/// the location, and names the link to remove; with the link removed, the server serves the pictures from the location
/// and stores new ones there.
#[test]
fn images_move_to_the_folder_a_link_leads_to_copies_nothing() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let (_disk, disk) = drive("disk");
    let linked = disk.join("analysis");
    let link = s.dir.path().join("analysis");
    s.stop();
    std::fs::rename(&link, &linked).unwrap();
    std::os::unix::fs::symlink(&linked, &link).unwrap();
    s.restart(true);
    let (snapshot, before) = pictures_stored(&s, &owner, &cam);

    s.stop();
    let mut files: Vec<_> = packs(&linked);
    files.sort();
    let marker = std::fs::read(linked.join(".sw-images")).unwrap();
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        linked.to_str().unwrap(),
        "--yes",
    ]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("nothing was copied"), "{text}");
    let named = s.dir.path().canonicalize().unwrap().join("analysis");
    assert!(
        text.contains(&format!(
            "the link {} is not used any more",
            named.display()
        )),
        "{text}"
    );
    let mut after = packs(&linked);
    after.sort();
    assert_eq!(after, files, "packs were copied or deleted");
    assert_eq!(std::fs::read(linked.join(".sw-images")).unwrap(), marker);
    assert!(!linked.join(".sw-images-move").exists());

    std::fs::remove_file(&link).unwrap();
    s.restart(true);
    served_from(&s, &owner, &linked, &snapshot, before);
    assert!(!link.exists(), "the data directory's folder was made again");
}

/// A data directory with no analysis store yet (a fresh install): the move shows an empty survey, records the
/// location, and the server started afterwards finds it verified. `images trust` still
/// refuses there: there is nothing to trust.
#[test]
fn images_move_on_a_data_directory_with_no_analysis_store_records_the_location() {
    let (mut s, owner) = analysed();
    s.stop();
    for name in [
        "analysis.sqlite",
        "analysis.sqlite-wal",
        "analysis.sqlite-shm",
    ] {
        let _ = std::fs::remove_file(s.dir.path().join(name));
    }
    let _ = std::fs::remove_dir_all(s.dir.path().join("analysis"));
    let out = s.cli(&["analysis", "images", "trust", "--yes"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("no analysis store yet"),
        "{}",
        said(&out)
    );

    let (_disk, disk) = drive("disk");
    let target = disk.join("images");
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        target.to_str().unwrap(),
        "--yes",
    ]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("0 present, 0 missing, 0 shorter"), "{text}");
    assert!(target.join(".sw-images").is_file());

    s.restart(true);
    let id = images_id(&s, &owner);
    wait(20, "the status to show the location mounted", || {
        let (space, _) = status(&s, &owner, &id);
        (space?["mounted"] == true).then_some(())
    });
}

/// A relative destination is the caller's: run from another working directory, the move puts the pictures there, not
/// under the data directory.
#[test]
fn images_move_takes_a_relative_destination_from_the_callers_directory() {
    let (mut s, owner) = analysed();
    s.stop();
    let (_disk, disk) = drive("disk");
    let out = s.cli_in(&disk, &["analysis", "images", "move", "images", "--yes"]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(disk.join("images/.sw-images").is_file(), "{text}");
    assert!(!s.dir.path().join("images").exists(), "{text}");

    s.restart(true);
    let id = images_id(&s, &owner);
    let storage = get(&s, &owner, &format!("/v0/storage/{id}"));
    assert_eq!(
        storage["value"]["directory"],
        disk.join("images").display().to_string()
    );
}

/// The same-directory move on a store that holds no pictures yet, with no marker at the link's target: the move
/// publishes the marker there itself, after the location's stamp, and the server started afterwards finds the location
/// verified. With another store's marker there instead, it refuses with `images_away` and changes nothing.
#[test]
fn images_move_to_the_folder_a_link_leads_to_marks_it_for_a_store_with_no_pictures() {
    let (mut s, owner) = analysed();
    let (_disk, disk) = drive("disk");
    let linked = disk.join("analysis");
    let link = s.dir.path().join("analysis");
    s.stop();
    std::fs::rename(&link, &linked).unwrap();
    std::os::unix::fs::symlink(&linked, &link).unwrap();
    assert!(packs(&linked).is_empty());
    let marker = std::fs::read(linked.join(".sw-images")).ok();
    let _ = std::fs::remove_file(linked.join(".sw-images"));

    // Another store's marker there: refused, nothing changed.
    std::fs::write(
        linked.join(".sw-images"),
        "0123456789abcdef0123456789abcdef\n",
    )
    .unwrap();
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        linked.to_str().unwrap(),
        "--yes",
    ]);
    let text = said(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("does not hold this analysis store's marker"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(linked.join(".sw-images")).unwrap(),
        "0123456789abcdef0123456789abcdef\n"
    );
    std::fs::remove_file(linked.join(".sw-images")).unwrap();

    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        linked.to_str().unwrap(),
        "--yes",
    ]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("nothing was copied"), "{text}");
    let published = std::fs::read(linked.join(".sw-images")).expect("no marker published");
    if let Some(marker) = marker {
        assert_eq!(published, marker);
    }

    std::fs::remove_file(&link).unwrap();
    s.restart(true);
    let id = images_id(&s, &owner);
    wait(20, "the status to show the location mounted", || {
        let (space, _) = status(&s, &owner, &id);
        (space?["mounted"] == true).then_some(())
    });
}

/// A claim record that names the ID of a registered location of another kind (here a footage location, whose stamp the
/// directory also holds) is refused with `location_in_use`: the footage location is never turned into the images
/// location.
#[test]
fn images_move_never_takes_over_a_registered_location() {
    const SECOND: &str = "11111111-0000-4000-8000-000000000026";
    let (mut s, owner) = analysed();
    let (_disk, disk) = drive("disk");
    let footage = disk.join("footage");
    std::fs::create_dir(&footage).unwrap();
    let body =
        json!({"name":"Second disk","directory":footage,"purpose":"footage","reserve_bytes":1024});
    assert_eq!(put_storage(&s, &owner, SECOND, &body).0, 201);
    s.stop();

    let store = std::fs::read_to_string(s.dir.path().join("analysis/.sw-images")).unwrap();
    let target = disk.join("images");
    std::fs::create_dir(&target).unwrap();
    for entry in std::fs::read_dir(&footage).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".sw-location-")
        {
            std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
    let source = s.dir.path().canonicalize().unwrap().join("analysis");
    std::fs::write(
        target.join(".sw-images-move"),
        format!(
            "store {}\nsource {}\nlocation {SECOND}\n",
            store.trim(),
            source.display()
        ),
    )
    .unwrap();
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        target.to_str().unwrap(),
        "--yes",
    ]);
    let text = said(&out);
    assert!(!out.status.success(), "{text}");
    assert!(text.contains("registered already"), "{text}");
    assert!(!target.join(".sw-images").exists());

    s.restart(true);
    let item = get(&s, &owner, &format!("/v0/storage/{SECOND}"));
    assert_eq!(item["value"]["purpose"], "footage", "{item}");
    assert!(
        get(&s, &owner, "/v0/storage")["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["value"]["purpose"] != "images")
    );
}

/// A pack check that is held up (a slow drive under it) holds up the analysis thread, not what the diagnostics say of
/// the image directory: they follow the probe, as the status does.
#[test]
fn the_diagnostics_follow_the_probe_while_the_pack_check_is_held_up() {
    let (_stall_dir, stall_base) = drive("stall");
    let stall = stall_base.join("stalled");
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "500"),
        ("SW_TEST_REPAIR_STALL", stall.to_str().unwrap()),
    ]);
    s.owner();
    let (_drive, images) = drive("images");
    move_to(&mut s, &images);
    s.stop();
    std::fs::write(&stall, b"").unwrap();
    s.restart(true);
    let d = wait(20, "the diagnostics to show the directory verified", || {
        let d = diagnostics(&s);
        (d["analysis"]["images"]["state"] == "verified").then_some(d)
    });
    assert_eq!(d["analysis"]["images"]["checked"], false, "{d}");
    std::fs::remove_file(&stall).unwrap();
    wait(20, "the pack check to pass", || {
        (diagnostics(&s)["analysis"]["images"]["checked"] == true).then_some(())
    });
    s.stop();
}

/// Location stamps in `dir` (`.sw-location-...`).
fn stamps(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".sw-location-"))
        .collect();
    found.sort();
    found
}

/// The trial's move killed inside its transaction, after the location's stamp and volume files are written and before
/// the switch commits: run again, it takes the ID of the stamp its first attempt left (unregistered, in a folder holding
/// the store's marker), succeeds, and leaves one stamp. A second unregistered stamp there is refused and named, and
/// nothing is deleted.
#[test]
fn an_interrupted_move_to_the_folder_a_link_leads_to_succeeds_when_run_again() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let (_disk, disk) = drive("disk");
    let linked = disk.join("analysis");
    let link = s.dir.path().join("analysis");
    s.stop();
    std::fs::rename(&link, &linked).unwrap();
    std::os::unix::fs::symlink(&linked, &link).unwrap();
    s.restart(true);
    let (snapshot, before) = pictures_stored(&s, &owner, &cam);
    s.stop();
    let target = linked.to_str().unwrap();
    let args = ["analysis", "images", "move", target, "--yes"];

    let out = s.cli_env(&[("SW_TEST_MOVE_EXIT_BEFORE_SWITCH", "1")], &args);
    assert_eq!(out.status.code(), Some(3), "{}", said(&out));
    let left = stamps(&linked);
    assert_eq!(left.len(), 1, "{left:?}");

    // A second unregistered stamp: which attempt is this move's cannot be told; refused, named, nothing deleted.
    // The same installation's prefix, another (unregistered) location ID: the stamp names end in a 36-character ID.
    let stray = linked.join(format!(
        "{}22222222-0000-4000-8000-000000000003",
        &left[0][..left[0].len() - 36]
    ));
    std::fs::write(&stray, b"0123456789abcdef0123456789abcdef").unwrap();
    let out = s.cli(&args);
    let text = said(&out);
    assert!(!out.status.success(), "{text}");
    assert!(text.contains("more than one location stamp"), "{text}");
    assert!(text.contains(&left[0]), "{text}");
    assert_eq!(stamps(&linked).len(), 2);
    std::fs::remove_file(&stray).unwrap();

    let out = s.cli(&args);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("nothing was copied"), "{text}");
    assert_eq!(stamps(&linked), left);

    std::fs::remove_file(&link).unwrap();
    s.restart(true);
    let id = images_id(&s, &owner);
    assert!(left[0].ends_with(&id), "{left:?} {id}");
    served_from(&s, &owner, &linked, &snapshot, before);
}

/// The copying move killed inside its transaction, after the copy and before the switch: run again, it accepts the
/// folder it claimed and takes the ID its record names, as before (unchanged).
#[test]
fn an_interrupted_copying_move_succeeds_when_run_again_with_the_same_location() {
    let (mut s, owner) = analysed();
    s.stop();
    let (_disk, disk) = drive("disk");
    let target = disk.join("images");
    let args = [
        "analysis",
        "images",
        "move",
        target.to_str().unwrap(),
        "--yes",
    ];
    let out = s.cli_env(&[("SW_TEST_MOVE_EXIT_BEFORE_SWITCH", "1")], &args);
    assert_eq!(out.status.code(), Some(3), "{}", said(&out));
    let left = stamps(&target);
    assert_eq!(left.len(), 1, "{left:?}");
    let out = s.cli(&args);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(stamps(&target), left);
    s.restart(true);
    let id = images_id(&s, &owner);
    assert!(left[0].ends_with(&id), "{left:?} {id}");
}

/// The cleanup after a switch never cleans the directory in use: a move record there that names that directory (here
/// through a link to it) as the old copies' place is removed, and nothing is deleted.
#[test]
fn the_cleanup_never_cleans_the_directory_in_use() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let (_disk, disk) = drive("disk");
    let target = disk.join("images");
    let (snapshot, before) = pictures_stored(&s, &owner, &cam);
    move_to(&mut s, &target);
    s.stop();
    let files = packs(&target);
    assert!(!files.is_empty());
    let marker = std::fs::read_to_string(target.join(".sw-images")).unwrap();
    let alias = disk.join("alias");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    std::fs::write(
        target.join(".sw-images-move"),
        format!("store {}\nsource {}\n", marker.trim(), alias.display()),
    )
    .unwrap();
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        target.to_str().unwrap(),
        "--yes",
    ]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("nothing was deleted, and the record was removed"),
        "{text}"
    );
    assert!(!target.join(".sw-images-move").exists());
    assert_eq!(packs(&target).len(), files.len());
    assert!(target.join(".sw-images").is_file());
    s.restart(true);
    served_from(&s, &owner, &target, &snapshot, before);
}

/// A drive that stops answering holds up nothing else: once the probe has verified the
/// directory, with its next look and two picture reads stalled, the API's reads, `/v0/status` and the diagnostics answer
/// at once, a third picture read is refused (`unavailable` once the look has gone 5 s without an answer, or
/// `rate_limited` before) while the API's reads are not, and the server stops within a few seconds.
#[test]
fn a_drive_that_does_not_answer_holds_up_nothing_else() {
    use std::time::{Duration, Instant};
    let cam = Fakecam::start(&[]);
    let (_stall_dir, stall_base) = drive("stall");
    let (look, read) = (stall_base.join("look"), stall_base.join("read"));
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_IMAGES_MS", "1000"),
        ("SW_TEST_IMAGES_STALL", look.to_str().unwrap()),
        ("SW_TEST_PICTURE_STALL", read.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    let (_drive, images) = drive("images");
    move_to(&mut s, &images);
    let id = images_id(&s, &owner);
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "the location measured", || {
        status(&s, &owner, &id).0?["free_bytes"].as_u64()
    });
    s.stop();

    std::fs::write(&read, b"").unwrap();
    s.restart(true);
    wait(20, "the location verified", || {
        status(&s, &owner, &id).0?["free_bytes"].as_u64()
    });
    // The drive stops answering: the probe's next look (a second apart here) stalls.
    std::fs::write(&look, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let quick = |what: &str, f: &dyn Fn()| {
        let t = Instant::now();
        f();
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "{what} took {:?}",
            t.elapsed()
        );
    };
    let api = |s: &Service| {
        for path in ["/v0/storage", "/v0/cameras"] {
            quick(path, &|| {
                let r = s.request("GET", path, &[("Authorization", &owner)], None);
                assert_eq!(r.status, 200, "{path}");
            });
        }
        quick("GET /v0/status", &|| {
            let (space, _) = status(s, &owner, &id);
            assert!(space.is_some(), "the location is not in the status");
        });
        quick("the diagnostics", &|| {
            assert!(diagnostics(s)["analysis"]["images"].is_object());
        });
    };
    // Two picture reads take the picture pool and stall (their clients give up after 5 s; the server's reads go on).
    std::thread::scope(|scope| {
        let stalled: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    let _ = std::panic::catch_unwind(|| picture(&s, &owner, now_us()));
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs(1));
        api(&s);
        for read in stalled {
            read.join().unwrap();
        }
    });
    // A third waits for a picture permit at most a few seconds, and is refused; the API is not. By now the probe's look
    // has gone 5 s without an answer, so the directory shows as not answering and the read is refused at once as
    // unavailable; a read that came while the look's last answer stood would wait for a permit and be refused
    // as rate limited.
    wait(20, "the image directory shown not answering", || {
        (diagnostics(&s)["analysis"]["images"]["state"] == "not_answering").then_some(())
    });
    let t = Instant::now();
    let r = picture(&s, &owner, now_us());
    assert!(
        matches!(
            (r.status, r.json["code"].as_str()),
            (503, Some("unavailable")) | (429, Some("rate_limited"))
        ),
        "{} {:?} after {:?}",
        r.status,
        r.json,
        t.elapsed()
    );
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    api(&s);
    assert!(
        s.stop_within(Duration::from_secs(10)),
        "the server did not stop with the drive stalled"
    );
}

/// The image directory's health is published apart from its optional figures. With the look
/// that counts the pictures' bytes held up (an injected hang, from the start), the directory is still verified, never
/// not answering, previews and snapshots are served, and the figures are unknown; once the hang ends, they appear.
/// Expired figures stay expired. Held again past the probe's 5 s timeout, the published figures
/// go null; when that held look then fails (an injected failure), they stay null rather than coming back; only a look
/// that measures publishes them again.
#[test]
fn a_hang_in_the_image_figures_leaves_them_unknown_and_pictures_keep_serving() {
    let started = std::time::Instant::now();
    let cam = Fakecam::start(&[]);
    let (_stall_dir, stall_base) = drive("stall");
    let stall = stall_base.join("stalled");
    let fail = stall_base.join("failing");
    std::fs::write(&stall, b"").unwrap();
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_IMAGE_FIGURES_STALL", stall.to_str().unwrap()),
        ("SW_TEST_IMAGE_FIGURES_FAIL", fail.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    let (snapshot, before) = pictures_stored(&s, &owner, &cam);
    // Past the time after which a look that has not answered makes a probe not answering (5 s).
    if let Some(left) = std::time::Duration::from_secs(7).checked_sub(started.elapsed()) {
        std::thread::sleep(left);
    }
    let d = diagnostics(&s);
    assert_eq!(d["analysis"]["images"]["state"], "verified", "{d}");
    assert_eq!(picture(&s, &owner, before).status, 200);
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", owner.as_str())],
        None,
    );
    assert_eq!(r.status, 200);
    let status = get(&s, &owner, "/v0/status");
    let images = &status["data_images"];
    assert_eq!(images["mounted"], true, "{status}");
    for figure in ["images_bytes", "volume_id", "free_bytes", "used_bytes"] {
        assert_eq!(images[figure], Value::Null, "{figure}: {status}");
    }
    assert_ne!(status["components"]["storage"], "degraded", "{status}");

    std::fs::remove_file(&stall).unwrap();
    let published = || {
        let status = get(&s, &owner, "/v0/status");
        let images = &status["data_images"];
        images["images_bytes"].as_u64().is_some_and(|n| n > 0)
            && images["volume_id"].is_string()
            && images["free_bytes"].is_u64()
    };
    let unknown = || {
        let status = get(&s, &owner, "/v0/status");
        let images = &status["data_images"];
        ["images_bytes", "volume_id", "free_bytes", "used_bytes"]
            .iter()
            .all(|f| images[*f].is_null())
    };
    wait(40, "the figures once the hang ends", || {
        published().then_some(())
    });

    // Held again: past 5 s the published figures expire.
    std::fs::write(&stall, b"").unwrap();
    wait(40, "the figures expired while held", || {
        unknown().then_some(())
    });
    // The held look then fails: the figures stay null, and the expired answer never comes back.
    std::fs::write(&fail, b"").unwrap();
    std::fs::remove_file(&stall).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while std::time::Instant::now() < until {
        assert!(unknown(), "expired figures came back after a failed look");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(diagnostics(&s)["analysis"]["images"]["state"], "verified");
    // A look that measures publishes them again.
    std::fs::remove_file(&fail).unwrap();
    wait(40, "the figures measured again", || {
        published().then_some(())
    });
    s.stop();
}

/// When the thread for the image directory's optional figures cannot be started (an injected
/// refusal, `SW_TEST_REFUSE_THREADS`), the server still starts, the directory's health is still probed (verified),
/// previews and snapshots are served, the figures are null, and the refusal is logged once.
#[test]
fn an_image_figures_thread_that_cannot_start_leaves_the_figures_null_and_the_server_running() {
    let cam = Fakecam::start(&[]);
    let (_refuse_dir, refuse_base) = drive("refuse");
    let refuse = refuse_base.join("threads");
    std::fs::write(&refuse, "images-figures\n").unwrap();
    let s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_REFUSE_THREADS", refuse.to_str().unwrap()),
    ]);
    let mut s = s;
    let (_, owner) = s.owner();
    let (snapshot, before) = pictures_stored(&s, &owner, &cam);
    let d = diagnostics(&s);
    assert_eq!(d["analysis"]["images"]["state"], "verified", "{d}");
    assert_eq!(picture(&s, &owner, before).status, 200);
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", owner.as_str())],
        None,
    );
    assert_eq!(r.status, 200);
    let status = get(&s, &owner, "/v0/status");
    let images = &status["data_images"];
    assert_eq!(images["mounted"], true, "{status}");
    for figure in ["images_bytes", "volume_id", "free_bytes", "used_bytes"] {
        assert_eq!(images[figure], Value::Null, "{figure}: {status}");
    }
    let log = s.log();
    assert_eq!(
        log.matches("the image directory's figures are not read")
            .count(),
        1,
        "{log}"
    );
    s.stop();
}
