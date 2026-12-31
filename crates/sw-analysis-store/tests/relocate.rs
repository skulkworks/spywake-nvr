//! The image packs on a storage location. A location's directory is never created and never written to while it
//! is away (no fallback to another disk), reads of pictures while it is away say so, and a move copies the packs and the
//! marker, then deletes the old copies only once the new directory holds them all.
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use sw_analysis_store::{
    AnalysisStore, Image, ImageRoot, MOVE_RECORD, RetentionLimits, StoreError, StoreReader,
    UnsoundPack,
};
use sw_geom::Us;
use tempfile::TempDir;

const SEC: Us = 1_000_000;
const HOUR: Us = 3_600 * SEC;
const STAMP: &str = ".sw-location-test";
const TAG: &str = "0123456789abcdef0123456789abcdef";

fn image(bytes: &[u8]) -> Image {
    Image {
        width: 64,
        height: 36,
        bytes: bytes.to_vec(),
    }
}

fn preview(store: &mut AnalysisStore, camera: &str, at: Us) -> Result<(), StoreError> {
    store.append_preview(camera, at, image(b"picture"), "image/webp")
}

fn away(result: Result<impl std::fmt::Debug, StoreError>) -> bool {
    matches!(result, Err(StoreError::ImageVolumeAway(_)))
}

/// A storage location's directory as control registers it: there, with its stamp.
fn location(base: &Path, name: &str) -> ImageRoot {
    let dir = base.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(STAMP), TAG).unwrap();
    ImageRoot::location(&dir, STAMP, TAG)
}

/// A move's destination: claimed by the store's move (its record written first), then stamped as the location, as the
/// move command does.
fn claim(store: &AnalysisStore, base: &Path, name: &str) -> ImageRoot {
    let dir = base.join(name);
    store.stage_move(&dir, None).unwrap();
    fs::write(dir.join(STAMP), TAG).unwrap();
    ImageRoot::location(&dir, STAMP, TAG)
}

fn rows(db: &Path, table: &str) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// Every file under `dir`, relative to it, sorted.
fn files(dir: &Path) -> Vec<String> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path.strip_prefix(dir).unwrap().display().to_string());
            }
        }
    }
    out.sort();
    out
}

/// A store whose pictures are in the data directory's folder, with two previews an hour apart and a snapshot.
fn store_with_pictures(dir: &TempDir) -> (PathBuf, PathBuf, AnalysisStore) {
    let db = dir.path().join("analysis.sqlite");
    let root = dir.path().join("analysis");
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    preview(&mut store, "front", 10 * SEC).unwrap();
    preview(&mut store, "front", HOUR + 10 * SEC).unwrap();
    preview(&mut store, "back", 20 * SEC).unwrap();
    (db, root, store)
}

/// Opening at a location touches nothing in its directory: an absent volume's path is not created, and the store never
/// marks a location by itself, at open, at a check or at a picture: the move does, or the
/// owner's trust while the stamp holds its tag.
#[test]
fn opening_at_a_location_touches_nothing_in_its_directory() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let absent = dir.path().join("volume/images");
    let store = AnalysisStore::open_images(&db, &ImageRoot::location(&absent, STAMP, TAG)).unwrap();
    drop(store);
    assert!(!dir.path().join("volume").exists());

    let root = location(dir.path(), "images");
    let mut store = AnalysisStore::open_images(&db, &root).unwrap();
    assert!(!store.check_image_volume().unwrap());
    assert!(away(preview(&mut store, "front", 10 * SEC)));
    assert_eq!(files(&root.dir), vec![STAMP.to_owned()]);
    store.trust_image_directory().unwrap();
    assert!(root.dir.join(".sw-images").is_file());
    preview(&mut store, "front", 10 * SEC).unwrap();
}

/// The stamp counts only with the tag the configuration registered for the location: a file of that name holding
/// anything else (another location's, or a copy left on another drive) is not the location, and the owner's trust
/// writes no marker there; nor when the stamp goes while the marker is being published.
#[test]
fn a_location_is_marked_only_while_its_stamp_holds_its_tag() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let root = location(dir.path(), "images");
    fs::write(root.dir.join(STAMP), b"another tag").unwrap();
    let mut store = AnalysisStore::open_images(&db, &root).unwrap();
    assert!(store.trust_image_directory().is_err());
    assert!(!root.dir.join(".sw-images").exists());
    fs::write(root.dir.join(STAMP), TAG).unwrap();
    store.trust_image_directory().unwrap();
    assert!(root.dir.join(".sw-images").is_file());
}

/// A location that is away when a store that has never held pictures first writes one: nothing is created or written
/// anywhere (the path's parent stays empty, nothing goes to another disk), the append fails as away, and the store
/// writes into the directory once it is there with its stamp and the store's marker.
#[test]
fn a_location_away_is_never_created_or_written_to() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let mount = dir.path().join("mount");
    fs::create_dir(&mount).unwrap();
    let root = ImageRoot::location(&mount.join("images"), STAMP, TAG);
    let mut store = AnalysisStore::open_images(&db, &root).unwrap();

    assert!(away(preview(&mut store, "front", 10 * SEC)));
    assert!(away(store.repair_packs()));
    assert_eq!(
        fs::read_dir(&mount).unwrap().count(),
        0,
        "written under the mount point"
    );
    assert_eq!(rows(&db, "previews"), 0);

    // The directory there but without its stamp (an empty mount point where the volume was): still nothing.
    fs::create_dir(&root.dir).unwrap();
    assert!(away(preview(&mut store, "front", 20 * SEC)));
    assert!(
        files(&root.dir).is_empty(),
        "written onto the empty mount point"
    );
    assert!(!store.check_image_volume().unwrap());

    // The volume is back, stamped as the location and marked (by the move; here the owner's trust).
    fs::write(root.dir.join(STAMP), TAG).unwrap();
    assert!(away(preview(&mut store, "front", 30 * SEC)));
    store.trust_image_directory().unwrap();
    preview(&mut store, "front", 30 * SEC).unwrap();
    assert!(root.dir.join(".sw-images").is_file());
    assert_eq!(rows(&db, "previews"), 1);
}

/// Reads of stored pictures while the image directory does not hold the store's marker fail as away (the API answers
/// `unavailable`), not as "not stored"; with the marker there, a missing pack is "not stored" as before.
#[test]
fn reads_while_the_location_is_away_say_so() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let root = location(dir.path(), "images");
    let mut store = AnalysisStore::open_images(&db, &root).unwrap();
    store.trust_image_directory().unwrap();
    preview(&mut store, "front", 10 * SEC).unwrap();
    let reader = StoreReader::open(&db, &root.dir).unwrap();
    assert!(reader.preview_at("front", 10 * SEC, 0).unwrap().is_some());

    let aside = dir.path().join("aside");
    fs::rename(&root.dir, &aside).unwrap();
    assert!(away(reader.preview_at("front", 10 * SEC, 0)));
    // The times are in the database, and still listed.
    assert_eq!(
        reader.preview_times("front", 0, HOUR, 10).unwrap(),
        [10 * SEC]
    );

    fs::rename(&aside, &root.dir).unwrap();
    fs::remove_file(root.dir.join("preview/front/1970-01-01/00.pack")).unwrap();
    assert!(reader.preview_at("front", 10 * SEC, 0).unwrap().is_none());
}

/// A move: the packs and the marker are copied and read back, the store opened at the new directory serves every
/// picture, and the old copies go only then, the old marker last, then the move record.
#[test]
fn a_move_copies_the_packs_and_the_marker_then_removes_the_old_copies() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    let before = files(&old);
    let new = claim(&store, dir.path(), "images");

    let copied = store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    assert_eq!(copied.packs, 3);
    assert_eq!(copied.bytes, 3 * 7);
    drop(store);
    let mut moved = files(&new.dir);
    moved.retain(|f| f != STAMP && f != MOVE_RECORD);
    assert_eq!(
        moved, before,
        "the new directory does not hold the same files"
    );
    assert_eq!(
        fs::read(new.dir.join(".sw-images")).unwrap(),
        fs::read(old.join(".sw-images")).unwrap()
    );

    let mut store = AnalysisStore::open_images(&db, &new).unwrap();
    assert!(store.check_image_volume().unwrap());
    let cleanup = store.remove_images_from(&old).unwrap();
    assert_eq!((cleanup.packs, cleanup.left), (3, 0));
    assert!(files(&old).is_empty());
    assert!(old.is_dir(), "the old directory itself was removed");
    assert!(!new.dir.join(MOVE_RECORD).exists());
    let reader = store.reader().unwrap();
    for (camera, at) in [
        ("front", 10 * SEC),
        ("front", HOUR + 10 * SEC),
        ("back", 20 * SEC),
    ] {
        assert!(
            reader.preview_at(camera, at, 0).unwrap().is_some(),
            "{camera} {at}"
        );
    }
    preview(&mut store, "front", 2 * HOUR).unwrap();
    assert!(new.dir.join("preview/front/1970-01-01/02.pack").is_file());
}

/// The old copies stay unless the new directory holds every pack whole, and a move copies only into a directory it
/// claimed, never its own.
#[test]
fn the_old_copies_stay_unless_the_new_directory_holds_them_all() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    assert!(matches!(
        store.stage_move(&old, None),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        store.copy_images(&old, None),
        Err(StoreError::InvalidInput(_))
    ));
    // A location the move did not claim.
    let other = location(dir.path(), "other");
    assert!(matches!(
        store.copy_images(&other.dir, other.stamp.as_ref()),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(files(&other.dir), [STAMP]);

    let new = claim(&store, dir.path(), "images");
    store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    drop(store);
    fs::remove_file(new.dir.join("preview/back/1970-01-01/00.pack")).unwrap();
    let mut store = AnalysisStore::open_images(&db, &new).unwrap();
    assert!(matches!(
        store.remove_images_from(&old),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(old.join(".sw-images").is_file());
    assert_eq!(files(&old).len(), 4);
}

/// A copy refused part way (a pack shorter than its stored pictures) leaves the old directory whole and in use, and the
/// new one without the marker: a store opened there is not verified, and its check, retention and repair change
/// nothing.
#[test]
fn a_copy_that_fails_part_way_leaves_the_old_copy_in_use() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    let new = claim(&store, dir.path(), "images");
    // The last pack copied is cut short: its bytes were not all there.
    fs::OpenOptions::new()
        .write(true)
        .open(old.join("preview/back/1970-01-01/00.pack"))
        .unwrap()
        .set_len(3)
        .unwrap();
    assert!(store.copy_images(&new.dir, new.stamp.as_ref()).is_err());
    assert!(!new.dir.join(".sw-images").exists());
    drop(store);

    let mut moved = AnalysisStore::open_images(&db, &new).unwrap();
    assert!(!moved.check_image_volume().unwrap());
    assert!(away(moved.repair_packs()));
    assert!(away(preview(&mut moved, "front", 3 * HOUR)));
    drop(moved);
    let mut store = AnalysisStore::open(&db, &old).unwrap();
    assert!(store.check_image_volume().unwrap());
    assert_eq!(rows(&db, "packs"), 3);
    assert!(
        store
            .reader()
            .unwrap()
            .preview_at("front", 10 * SEC, 0)
            .unwrap()
            .is_some()
    );
}

/// After a move, retention removes packs from the new directory: the preview cap and the free-space reserve are the
/// image directory's, and the old one is not touched.
#[test]
fn retention_after_a_move_works_on_the_new_directory() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    store.seal_due(3 * HOUR).unwrap();
    let new = claim(&store, dir.path(), "images");
    store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    drop(store);
    let mut store = AnalysisStore::open_images(&db, &new).unwrap();
    // Left in the old directory: a move stopped after its switch.
    let report = store
        .retain(
            &["front".to_owned(), "back".to_owned()],
            &|_| Some(0),
            3 * HOUR,
            RetentionLimits {
                preview_max_bytes: 7,
                analysis_max_age_us: i64::MAX,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.packs_removed, 2);
    let mut kept = files(&new.dir);
    kept.retain(|f| f.ends_with(".pack"));
    assert_eq!(kept, ["preview/front/1970-01-01/01.pack"]);
    assert_eq!(files(&old).len(), 4, "the old directory was touched");
}

/// A store verified before (in the data folder, as every running server's is) never marks a new location's directory
/// by itself, even while it holds no pictures: only the move puts its marker there.
#[test]
fn a_store_verified_before_never_marks_a_new_location_by_itself() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let data = dir.path().join("analysis");
    drop(AnalysisStore::open(&db, &data).unwrap());
    assert!(
        data.join(".sw-images").is_file(),
        "the data folder was not marked"
    );

    let root = location(dir.path(), "images");
    let mut store = AnalysisStore::open_images(&db, &root).unwrap();
    assert!(!store.holds_pictures().unwrap());
    assert!(!store.check_image_volume().unwrap());
    assert!(away(preview(&mut store, "front", 10 * SEC)));
    assert_eq!(files(&root.dir), vec![STAMP.to_owned()]);
}

/// A move claims only an empty or new directory (made one level, under a folder that is there), or one this same move
/// claimed before; a directory with anything else in it, another store's record or a record from another source is
/// refused, and nothing is written there.
#[test]
fn a_move_claims_only_an_empty_or_new_directory_or_its_own() {
    let dir = TempDir::new().unwrap();
    let (_db, _old, store) = store_with_pictures(&dir);

    let busy = dir.path().join("busy");
    fs::create_dir(&busy).unwrap();
    fs::write(busy.join("notes.txt"), b"mine").unwrap();
    assert!(matches!(
        store.stage_move(&busy, None),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(files(&busy), ["notes.txt"]);

    assert!(matches!(
        store.stage_move(&dir.path().join("no/such"), None),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(!dir.path().join("no").exists());

    let new = dir.path().join("images");
    store.stage_move(&new, None).unwrap();
    assert_eq!(files(&new), [MOVE_RECORD]);
    // The same move again (an earlier attempt), with its copies there: accepted.
    fs::create_dir_all(new.join("preview")).unwrap();
    store.stage_move(&new, None).unwrap();

    // A record naming another source, and one of another store.
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let record = fs::read_to_string(new.join(MOVE_RECORD)).unwrap();
    let source = record.lines().nth(1).unwrap().to_owned();
    fs::write(
        elsewhere.join(MOVE_RECORD),
        record.replace(&source, "source /somewhere/else"),
    )
    .unwrap();
    assert!(matches!(
        store.stage_move(&elsewhere, None),
        Err(StoreError::InvalidInput(_))
    ));
    let id = record.lines().next().unwrap().to_owned();
    fs::write(
        elsewhere.join(MOVE_RECORD),
        record.replace(&id, "store 0123456789abcdef0123456789abcdef"),
    )
    .unwrap();
    assert!(matches!(
        store.stage_move(&elsewhere, None),
        Err(StoreError::InvalidInput(_))
    ));
}

/// A file already at a copy's place in the destination (here a hard link to the source pack, which an earlier attempt
/// could leave, with uncommitted bytes past the pack's length) is replaced by a new file, never opened and written
/// through: the source pack keeps every byte.
#[test]
fn a_file_at_the_destination_is_replaced_never_written_through() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    let source = old.join("preview/back/1970-01-01/00.pack");
    let mut tail = fs::OpenOptions::new().append(true).open(&source).unwrap();
    std::io::Write::write_all(&mut tail, b"uncommitted").unwrap();
    drop(tail);
    let before = fs::read(&source).unwrap();

    let new = claim(&store, dir.path(), "images");
    fs::create_dir_all(new.dir.join("preview/back/1970-01-01")).unwrap();
    fs::hard_link(&source, new.dir.join("preview/back/1970-01-01/00.pack")).unwrap();
    store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    assert_eq!(
        fs::read(&source).unwrap(),
        before,
        "the source pack was written through"
    );
    assert_eq!(
        fs::read(new.dir.join("preview/back/1970-01-01/00.pack")).unwrap(),
        b"picture"
    );
    drop(store);
    let store = AnalysisStore::open_images(&db, &new).unwrap();
    assert!(store.unsound_packs().unwrap().is_empty());
}

/// The cleanup deletes only the packs the store lists, only while the old directory holds the store's marker: with the
/// marker gone it deletes nothing and keeps the move record; with it back it deletes the listed packs, keeps a file the
/// store did not write, and removes the marker and the record.
#[test]
fn the_cleanup_deletes_only_listed_packs_while_the_old_directory_is_the_stores() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    fs::write(old.join("preview/front/1970-01-01/keep.txt"), b"mine").unwrap();
    let new = claim(&store, dir.path(), "images");
    store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    drop(store);
    let marker = fs::read(old.join(".sw-images")).unwrap();

    let mut store = AnalysisStore::open_images(&db, &new).unwrap();
    fs::remove_file(old.join(".sw-images")).unwrap();
    assert!(away(store.remove_images_from(&old)));
    assert_eq!(
        files(&old).len(),
        4,
        "deleted while the old directory was not the store's"
    );
    assert_eq!(store.staged_move(&new.dir).unwrap(), Some(old.clone()));

    fs::write(old.join(".sw-images"), &marker).unwrap();
    let cleanup = store.remove_images_from(&old).unwrap();
    assert_eq!((cleanup.packs, cleanup.left), (3, 1));
    assert_eq!(files(&old), ["preview/front/1970-01-01/keep.txt"]);
    assert_eq!(store.staged_move(&new.dir).unwrap(), None);
    // Run again: nothing left to do.
    assert_eq!(store.remove_images_from(&old).unwrap().packs, 0);
}

/// The old directory's marker goes last: a cleanup that cannot delete a pack keeps the marker (and the record), so the
/// old directory is still known as the store's for the rerun that finishes it.
#[cfg(unix)]
#[test]
fn the_old_marker_goes_last() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    let new = claim(&store, dir.path(), "images");
    store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    drop(store);
    let stuck = old.join("preview/front/1970-01-01");
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
    let mut store = AnalysisStore::open_images(&db, &new).unwrap();
    let result = store.remove_images_from(&old);
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert!(
        old.join(".sw-images").is_file(),
        "the old marker went before its packs"
    );
    assert!(new.dir.join(MOVE_RECORD).is_file());
    store.remove_images_from(&old).unwrap();
    assert!(files(&old).is_empty());
}

/// The survey before a move only reads: it lists the packs missing or shorter than their rows, and changes neither the
/// rows nor the files.
#[test]
fn the_survey_before_a_move_lists_unsound_packs_and_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let (db, old, store) = store_with_pictures(&dir);
    fs::remove_file(old.join("preview/back/1970-01-01/00.pack")).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(old.join("preview/front/1970-01-01/01.pack"))
        .unwrap()
        .set_len(3)
        .unwrap();
    let before = files(&old);
    let mut unsound = store.unsound_packs().unwrap();
    unsound.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        unsound,
        [
            UnsoundPack {
                path: "preview/back/1970-01-01/00.pack".to_owned(),
                missing: true
            },
            UnsoundPack {
                path: "preview/front/1970-01-01/01.pack".to_owned(),
                missing: false
            },
        ]
    );
    assert_eq!(rows(&db, "packs"), 3);
    assert_eq!(files(&old), before);
}

/// A claim interrupted before its record was whole leaves only the record's temporary file,
/// which counts as nothing: the retry claims the directory again, and the record it leaves is whole and names the
/// location the move is for.
#[test]
fn a_claim_interrupted_before_its_record_was_whole_is_claimed_again() {
    let dir = TempDir::new().unwrap();
    let (_db, old, store) = store_with_pictures(&dir);
    let new = dir.path().join("images");
    fs::create_dir(&new).unwrap();
    fs::write(new.join(".sw-images-move.tmp"), b"store ").unwrap();
    store.stage_move(&new, Some("loc-1")).unwrap();
    assert_eq!(files(&new), [MOVE_RECORD]);
    let record = store.move_record(&new).unwrap().unwrap();
    assert_eq!(
        (record.source, record.location.as_deref()),
        (old, Some("loc-1"))
    );
}

/// After the switch, an old directory that is not there (its drive away) is not a cleanup
/// finished: nothing is taken for done and the move record stays; once the directory is back, the cleanup deletes the
/// old copies and then the record.
#[test]
fn a_cleanup_with_the_old_directory_away_keeps_the_record_until_it_is_back() {
    let dir = TempDir::new().unwrap();
    let (db, old, mut store) = store_with_pictures(&dir);
    let new = claim(&store, dir.path(), "images");
    store.copy_images(&new.dir, new.stamp.as_ref()).unwrap();
    drop(store);
    let aside = dir.path().join("aside");
    fs::rename(&old, &aside).unwrap();
    let mut store = AnalysisStore::open_images(&db, &new).unwrap();
    assert!(away(store.remove_images_from(&old)));
    assert_eq!(store.staged_move(&new.dir).unwrap(), Some(old.clone()));
    fs::rename(&aside, &old).unwrap();
    assert_eq!(store.remove_images_from(&old).unwrap().packs, 3);
    assert_eq!(store.staged_move(&new.dir).unwrap(), None);
    assert!(files(&old).is_empty());
}

/// The same-directory move commits only a directory that holds the store's marker: a store that holds no pictures gets
/// it published, while the location's stamp holds its tag; a store that holds pictures, or a directory holding another
/// store's marker, is refused as away and nothing is written.
#[test]
fn a_move_in_place_marks_only_a_store_with_no_pictures() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let root = location(dir.path(), "images");
    let stamp = root.stamp.clone();
    let mut store = AnalysisStore::open_images(&db, &root).unwrap();
    fs::write(root.dir.join(".sw-images"), format!("{TAG}\n")).unwrap();
    assert!(away(store.check_in_place(&root.dir)));
    assert!(away(store.mark_in_place(&root.dir, stamp.as_ref())));
    assert_eq!(
        fs::read_to_string(root.dir.join(".sw-images")).unwrap(),
        format!("{TAG}\n")
    );
    fs::remove_file(root.dir.join(".sw-images")).unwrap();

    fs::write(root.dir.join(STAMP), b"another tag").unwrap();
    assert!(!store.check_in_place(&root.dir).unwrap());
    assert!(store.mark_in_place(&root.dir, stamp.as_ref()).is_err());
    assert_eq!(files(&root.dir), vec![STAMP.to_owned()]);
    fs::write(root.dir.join(STAMP), TAG).unwrap();
    store.mark_in_place(&root.dir, stamp.as_ref()).unwrap();
    assert!(store.check_in_place(&root.dir).unwrap());
    preview(&mut store, "front", 10 * SEC).unwrap();

    let other = TempDir::new().unwrap();
    let (_, root, mut store) = store_with_pictures(&other);
    fs::remove_file(root.join(".sw-images")).unwrap();
    assert!(away(store.mark_in_place(&root, None)));
    assert!(!root.join(".sw-images").exists());
}
