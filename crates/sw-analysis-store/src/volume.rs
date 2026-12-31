//! The image directory's identity.
//!
//! The store has a random ID (`store_identity.store_id`), and its image directory holds a marker file, `.sw-images`,
//! with that ID: the directory is **verified** exactly when its marker holds this store's ID. A marker holding another
//! valid ID is another store's and is never taken over; an empty or unreadable one counts as absent. The store also
//! records whether it has ever **held pictures** (`held_pictures`: a pack row, or a removed camera's files pending;
//! every pack append sets it) and whether its directory was ever verified (`verified_once`).
//!
//! A store that has held pictures and whose directory is not verified is **unverified**, whatever rows it holds now,
//! and then nothing writes an image and nothing deletes an image row or file: picture appends fail with
//! [`StoreError::ImageVolumeAway`], retention waits, a removed camera keeps its rows and files until the directory is
//! verified, and repair waits.
//!
//! The store writes a marker itself only while it has never been verified: a store that has
//! never held pictures marks a directory with no marker, and one that has held pictures (a store from before the
//! marker) only from a pack whose row was there when the store was opened and whose file is there with at least its
//! committed length. A verified store that later finds its marker missing or another store's stays unverified until the
//! marker comes back, or the owner trusts the directory (`spywake analysis images trust`,
//! [`AnalysisStore::trust_image_directory`]).
//!
//! A marker is published atomically: written and synced under a temporary name in the
//! image directory, the evidence read again through that same directory (the temporary file still there shows it is the
//! same one), and only then renamed into place and the directory synced. A crash before the rename leaves no marker,
//! and the next attempt removes the stray temporary file.
use crate::packs::try_resolve_pack_path;
use crate::{AnalysisStore, StoreError};
use rusqlite::Connection;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// The marker file in the image directory: it holds the store's ID.
pub(crate) const MARKER: &str = ".sw-images";
/// The marker's provisional copy, renamed into place once the evidence is read again.
pub(crate) const MARKER_TEMP: &str = ".sw-images.tmp";

/// Where a store keeps its image packs: the application data directory's `analysis` folder, or a storage
/// location's directory configured for the stills.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRoot {
    /// The image directory.
    pub dir: PathBuf,
    /// For a storage location's directory, the file that stamps it as that location. The store never creates such a
    /// directory and never marks it by itself: the move puts the store's marker there, and
    /// the owner's trust may, while the stamp holds its tag. `None` for the data directory's folder.
    pub stamp: Option<LocationStamp>,
}

/// The file in a storage location's directory that stamps it as that location, and the tag it holds (registered by the
/// configuration for this location at this path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocationStamp {
    /// The file's name.
    pub name: String,
    /// What it holds.
    pub tag: String,
}

impl ImageRoot {
    /// The application data directory's folder `dir`.
    pub fn data(dir: &Path) -> ImageRoot {
        ImageRoot {
            dir: dir.to_path_buf(),
            stamp: None,
        }
    }

    /// A storage location's directory `dir`, stamped by the file `name` in it holding `tag`.
    pub fn location(dir: &Path, name: &str, tag: &str) -> ImageRoot {
        ImageRoot {
            dir: dir.to_path_buf(),
            stamp: Some(LocationStamp {
                name: name.to_owned(),
                tag: tag.to_owned(),
            }),
        }
    }
}

/// Whether `dir` holds `stamp`: a regular file (not a link) of that name holding its tag. Always `true` without a stamp.
pub(crate) fn stamp_holds(dir: &Path, stamp: Option<&LocationStamp>) -> bool {
    let Some(stamp) = stamp else {
        return true;
    };
    let path = dir.join(&stamp.name);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut text = String::new();
    File::open(&path)
        .and_then(|f| f.take(256).read_to_string(&mut text))
        .is_ok()
        && text.trim() == stamp.tag
}

/// The store's image directory and the ID its marker must hold ([`AnalysisStore::image_volume`]).
#[derive(Clone, Debug)]
pub struct ImageVolume {
    root: PathBuf,
    pub(crate) id: String,
}

impl ImageVolume {
    /// The image directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the image directory holds this store's marker now: `false` when it is missing, unreadable, a symlink or
    /// holds anything else (another store's ID, or the volume is away and its mount point is empty).
    pub fn is_present(&self) -> bool {
        holds(&self.root, &self.id)
    }

    /// The marker's file name in the image directory and the ID it must hold, for a caller that checks the directory
    /// through a descriptor of its own (the probe reads the directory's space and identity through the one it
    /// checked).
    pub fn marker(&self) -> (&'static str, &str) {
        (MARKER, &self.id)
    }
}

/// Why the image directory is not verified, for the owner ([`AnalysisStore::image_directory_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageDirectory {
    /// The directory holds this store's marker.
    Verified,
    /// The directory is missing, not a directory, or empty: its volume is most likely not mounted.
    NotMounted,
    /// The directory is there with something in it, but not verified as the store's: for a store never verified, none
    /// of its pictures from before this start were found in it; for one verified before, its marker is missing or
    /// another store's.
    NotVerified {
        /// The directory was verified as the store's before.
        verified_once: bool,
    },
}

impl ImageDirectory {
    /// A short code for the diagnostics: `verified`, `not_mounted` or `not_verified`.
    pub fn code(&self) -> &'static str {
        match self {
            ImageDirectory::Verified => "verified",
            ImageDirectory::NotMounted => "not_mounted",
            ImageDirectory::NotVerified { .. } => "not_verified",
        }
    }

    /// One sentence for the log and the diagnostics; `None` when verified.
    pub fn explain(&self, root: &Path) -> Option<String> {
        let root = root.display();
        match self {
            ImageDirectory::Verified => None,
            ImageDirectory::NotMounted => Some(format!(
                "the image directory {root} is missing or not mounted"
            )),
            ImageDirectory::NotVerified {
                verified_once: false,
            } => Some(format!(
                "the image directory {root} is mounted, but none of this store's pictures were found in it; run `spywake analysis images trust` if this is the right directory"
            )),
            ImageDirectory::NotVerified {
                verified_once: true,
            } => Some(format!(
                "the image directory {root} is mounted, but its marker is missing or another store's; run `spywake analysis images trust` if this is the right directory"
            )),
        }
    }
}

/// What the image directory holds of the store ([`AnalysisStore::survey_image_directory`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageSurvey {
    /// The marker: `None` when there is none (or it is empty or unreadable), `Some(true)` when it holds this store's ID,
    /// `Some(false)` when it holds another store's.
    pub marker: Option<bool>,
    /// The store's packs whose file is there with at least its committed length.
    pub present: u64,
    /// The store's packs whose file is not there.
    pub missing: u64,
    /// The store's packs whose file is there but shorter than its committed length.
    pub short: u64,
}

/// The store's identity row.
struct Identity {
    id: String,
    held_pictures: bool,
    verified_once: bool,
}

impl AnalysisStore {
    /// The image directory and the store's ID, which its marker must hold.
    pub fn image_volume(&self) -> Result<ImageVolume, StoreError> {
        Ok(ImageVolume {
            root: self.image_root.clone(),
            id: identity(&self.conn)?.id,
        })
    }

    /// Whether the store has ever held pictures (a pack row, or a removed camera's files pending).
    pub fn held_pictures(&self) -> Result<bool, StoreError> {
        Ok(identity(&self.conn)?.held_pictures)
    }

    /// The store has held pictures and its image directory does not hold its marker now: no image is written or
    /// deleted ([`AnalysisStore::check_image_volume`] marks a directory that has none, on evidence).
    pub fn images_unverified(&self) -> Result<bool, StoreError> {
        let ident = identity(&self.conn)?;
        Ok(ident.held_pictures && !holds(&self.image_root, &ident.id))
    }

    /// Whether the image directory is verified as the store's, so that a pack or directory missing from it is gone
    /// rather than out of sight. A store never verified marks a directory with no marker (an empty or unreadable one
    /// counts as none) first: at once when it has never held pictures, and otherwise only from a pack whose row was
    /// there when the store was opened and whose file is there with at least its committed length, read again through
    /// the directory before the marker is published. A directory with another store's marker is never marked, and a
    /// store verified before never marks one again. Startup repair, a removed camera's file cleanup and retention wait
    /// while this is `false` for a store that has held pictures.
    pub fn check_image_volume(&mut self) -> Result<bool, StoreError> {
        let ident = identity(&self.conn)?;
        if holds(&self.image_root, &ident.id) {
            note_verified(&self.conn, &ident)?;
            return Ok(true);
        }
        // A store verified before stays unverified until its marker comes back, and another
        // store's marker is never taken over.
        if ident.verified_once || read_marker(&self.image_root).is_some() {
            return Ok(false);
        }
        let verified = if ident.held_pictures {
            match self.a_committed_pack_from_before_the_open()? {
                Some((abs, bytes)) => self.publish(&ident.id, false, &|| has_length(&abs, bytes)),
                None => false,
            }
        } else {
            self.publish(&ident.id, false, &|| true)
        };
        if verified {
            note_verified(&self.conn, &ident)?;
        }
        Ok(verified)
    }

    /// Whether pictures may be written now: the directory is verified, or the store has never held pictures nor been
    /// verified and marks a directory that has no marker. A store that has held pictures writes none until a check
    /// finds the evidence ([`AnalysisStore::check_image_volume`], run by startup repair), so nothing is written onto
    /// an empty mount point while the volume is away.
    pub(crate) fn volume_for_writing(&mut self) -> Result<bool, StoreError> {
        let ident = identity(&self.conn)?;
        if holds(&self.image_root, &ident.id) {
            note_verified(&self.conn, &ident)?;
            return Ok(true);
        }
        if ident.held_pictures || ident.verified_once || read_marker(&self.image_root).is_some() {
            return Ok(false);
        }
        let verified = self.publish(&ident.id, false, &|| true);
        if verified {
            note_verified(&self.conn, &ident)?;
        }
        Ok(verified)
    }

    /// At open: a store that has never held pictures nor been verified marks a directory with no marker, and a store
    /// whose directory holds its marker records that it was verified. Best effort: a directory that cannot be marked
    /// now is checked again by [`AnalysisStore::check_image_volume`] and at the first picture.
    pub(crate) fn mark_at_open(&mut self) -> Result<(), StoreError> {
        let ident = identity(&self.conn)?;
        let verified = holds(&self.image_root, &ident.id)
            || (!ident.held_pictures
                && !ident.verified_once
                && read_marker(&self.image_root).is_none()
                && self.publish(&ident.id, false, &|| true));
        if verified {
            note_verified(&self.conn, &ident)?;
        }
        Ok(())
    }

    /// Why the image directory is not verified, if it is not: not mounted (missing, not a directory, or empty) or
    /// mounted but not the store's.
    pub fn image_directory_state(&self) -> Result<ImageDirectory, StoreError> {
        directory_state(&self.conn, &self.image_root)
    }

    /// What the image directory holds of the store: its marker, and how many of the store's packs are there, missing
    /// or short. For the owner to decide whether to trust the directory.
    pub fn survey_image_directory(&self) -> Result<ImageSurvey, StoreError> {
        let ident = identity(&self.conn)?;
        let mut survey = ImageSurvey {
            marker: read_marker(&self.image_root).map(|found| found == ident.id),
            ..ImageSurvey::default()
        };
        let mut stmt = self.conn.prepare("SELECT path, bytes FROM packs")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let bytes = u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0);
            let len = try_resolve_pack_path(&self.image_root, &path)?
                .and_then(|abs| fs::symlink_metadata(abs).ok())
                .filter(fs::Metadata::is_file)
                .map(|m| m.len());
            match len {
                Some(len) if len >= bytes => survey.present += 1,
                Some(_) => survey.short += 1,
                None => survey.missing += 1,
            }
        }
        Ok(survey)
    }

    /// The owner's decision that the image directory is the store's: publishes the store's marker there, replacing
    /// whatever marker it holds, and records the directory as verified. Repair, retention and the writer resume.
    pub fn trust_image_directory(&mut self) -> Result<(), StoreError> {
        let ident = identity(&self.conn)?;
        if !self.publish(&ident.id, true, &|| true) {
            return Err(StoreError::Io(std::io::Error::other(format!(
                "could not write the marker in the image directory {}",
                self.image_root.display()
            ))));
        }
        note_verified(&self.conn, &ident)
    }

    /// Publishes the marker with `id`: written and synced under [`MARKER_TEMP`] (a stray one from an interrupted
    /// attempt removed first), then the evidence read again, and the temporary file found still there with `id`
    /// (so the directory is the one it was written into), and only then renamed into place, the directory synced. A
    /// marker holding another store's ID that appeared meanwhile is kept unless `replace` (the owner's trust). Whether
    /// the directory's marker holds `id` afterwards.
    fn publish(&mut self, id: &str, replace: bool, evidence: &dyn Fn() -> bool) -> bool {
        let root = self.image_root.clone();
        // A storage location's directory is never created and never marked by the store itself, only by the owner's
        // trust while its stamp holds its tag.
        let stamp = self.location_stamp.clone();
        if stamp.is_some() && !replace || !stamp_holds(&root, stamp.as_ref()) {
            return false;
        }
        // The data directory's folder is made only for a store that has never held a picture nor been verified (a
        // new installation), one level only: a missing folder of a store that has held pictures, or a link to a volume
        // that is away, is never made again.
        let fresh = identity(&self.conn).is_ok_and(|i| !i.held_pictures && !i.verified_once);
        let temp = root.join(MARKER_TEMP);
        let written = (|| -> std::io::Result<()> {
            if stamp.is_none() && fresh {
                match fs::create_dir(&root) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            match fs::remove_file(&temp) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            writeln!(file, "{id}")?;
            file.sync_all()
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temp);
            return false;
        }
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Marked, &root);
        }
        // Read again just before the rename: the temporary file still there (the same directory), and a location's
        // stamp still holding its tag.
        let same_directory = read_id(&temp).as_deref() == Some(id);
        let foreign = read_marker(&root).is_some_and(|found| found != id);
        if !same_directory
            || !evidence()
            || (foreign && !replace)
            || !stamp_holds(&root, stamp.as_ref())
        {
            let _ = fs::remove_file(&temp);
            return false;
        }
        if fs::rename(&temp, root.join(MARKER)).is_err() {
            let _ = fs::remove_file(&temp);
            return holds(&root, id);
        }
        #[cfg(unix)]
        let _ = File::open(&root).and_then(|dir| dir.sync_all());
        holds(&root, id)
    }

    /// The path and committed length of a pack whose row was there when the store was opened and whose file is there
    /// with at least that length.
    fn a_committed_pack_from_before_the_open(&self) -> Result<Option<(PathBuf, u64)>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, bytes FROM packs WHERE id <= ?1 AND bytes > 0 ORDER BY id")?;
        let mut rows = stmt.query([self.packs_at_open])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let bytes = u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0);
            if let Some(abs) = try_resolve_pack_path(&self.image_root, &path)?
                && has_length(&abs, bytes)
            {
                return Ok(Some((abs, bytes)));
            }
        }
        Ok(None)
    }
}

impl crate::StoreReader {
    /// [`AnalysisStore::image_directory_state`] through a reader's connection: it only reads, so a probe of the
    /// directory runs off the store's thread.
    pub fn image_directory_state(&self) -> Result<ImageDirectory, StoreError> {
        directory_state(&self.conn, &self.image_root)
    }

    /// [`AnalysisStore::image_volume`] through a reader's connection, for a probe that checks the marker itself.
    pub fn image_volume(&self) -> Result<ImageVolume, StoreError> {
        Ok(ImageVolume {
            root: self.image_root.clone(),
            id: identity(&self.conn)?.id,
        })
    }
}

/// Why the image directory `root` of the store on `conn` is not verified, if it is not.
fn directory_state(conn: &Connection, root: &Path) -> Result<ImageDirectory, StoreError> {
    let ident = identity(conn)?;
    if holds(root, &ident.id) {
        return Ok(ImageDirectory::Verified);
    }
    let mounted = fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some());
    Ok(if mounted {
        ImageDirectory::NotVerified {
            verified_once: ident.verified_once,
        }
    } else {
        ImageDirectory::NotMounted
    })
}

/// Whether `root` holds the marker of the store on `conn` now: read again right before a destructive commit or unlink,
/// so a volume that went away since the first check changes nothing.
pub(crate) fn still_present(conn: &Connection, root: &Path) -> Result<bool, StoreError> {
    Ok(holds(root, &identity(conn)?.id))
}

/// The store's identity row.
fn identity(conn: &Connection) -> Result<Identity, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT store_id, held_pictures, verified_once FROM store_identity WHERE singleton = 1",
    )?;
    Ok(stmt.query_row([], |r| {
        Ok(Identity {
            id: r.get(0)?,
            held_pictures: r.get(1)?,
            verified_once: r.get(2)?,
        })
    })?)
}

/// Records that the directory was verified, once.
fn note_verified(conn: &Connection, ident: &Identity) -> Result<(), StoreError> {
    if !ident.verified_once {
        conn.execute(
            "UPDATE store_identity SET verified_once = 1 WHERE singleton = 1",
            [],
        )?;
    }
    Ok(())
}

/// The store's ID.
pub(crate) fn store_id(conn: &Connection) -> Result<String, StoreError> {
    Ok(identity(conn)?.id)
}

/// Test builds only (`test-fixtures`): an image drive whose writes do not answer. While the file
/// `SW_TEST_IMAGES_WRITE_STALL` names exists, every call that writes or deletes in the image directory waits: opening a
/// pack to append to it, the syncs of sealing, the repair's cuts and sweep, and the unlinks of retention and of a
/// removed camera's cleanup. Reads have their own hooks, in the server. With `SW_TEST_DRIVE_DELAY_MS` set, the drive
/// is slow instead of stuck: while the file exists each such call waits that long once, and then
/// goes on. A release build has neither this nor its calls.
#[cfg(feature = "test-fixtures")]
pub(crate) fn write_stall() {
    if let Some(stall) = std::env::var_os("SW_TEST_IMAGES_WRITE_STALL") {
        let delay = std::env::var("SW_TEST_DRIVE_DELAY_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .map(std::time::Duration::from_millis);
        while Path::new(&stall).exists() {
            if let Some(delay) = delay {
                std::thread::sleep(delay);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Whether `root`'s marker holds `id`.
pub(crate) fn holds(root: &Path, id: &str) -> bool {
    read_marker(root).as_deref() == Some(id)
}

/// Whether `abs` is a regular file of at least `bytes` bytes.
fn has_length(abs: &Path, bytes: u64) -> bool {
    fs::symlink_metadata(abs).is_ok_and(|m| m.is_file() && m.len() >= bytes)
}

/// The ID in the directory's marker; `None` when there is none, or it is not a regular file holding an ID (empty,
/// unreadable or anything else counts as no marker).
pub(crate) fn read_marker(root: &Path) -> Option<String> {
    read_id(&root.join(MARKER))
}

/// The ID a regular file at `path` holds (32 hex digits, a line end allowed); `None` otherwise.
fn read_id(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(64).read_to_string(&mut text).ok()?;
    let id = text.trim();
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use crate::store::Seam;
    use crate::{AnalysisStore, Image, ImageRoot, StoreError};
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    const SEC: i64 = 1_000_000;
    const HOUR: i64 = 3_600 * SEC;

    fn preview(store: &mut AnalysisStore, camera: &str, at: i64) {
        let image = Image {
            width: 64,
            height: 36,
            bytes: b"picture".to_vec(),
        };
        store
            .append_preview(camera, at, image, "image/webp")
            .unwrap();
    }

    fn count(store: &AnalysisStore, table: &str) -> i64 {
        store
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    fn open(dir: &TempDir) -> (PathBuf, AnalysisStore) {
        let root = dir.path().join("analysis");
        let store = AnalysisStore::open(&dir.path().join("analysis.sqlite"), &root).unwrap();
        (root, store)
    }

    fn away(result: Result<impl std::fmt::Debug, StoreError>) -> bool {
        matches!(result, Err(StoreError::ImageVolumeAway(_)))
    }

    /// Turns the store into one never verified (a store from before the marker).
    fn never_verified(store: &AnalysisStore) {
        store
            .conn
            .execute("UPDATE store_identity SET verified_once = 0", [])
            .unwrap();
    }

    /// Calls `f` at `at`, once.
    fn at(store: &mut AnalysisStore, at: Seam, f: impl FnOnce(&Path) + Send + 'static) {
        let mut f = Some(f);
        store.seam = Some(Box::new(move |seam, root: &Path| {
            if seam == at
                && let Some(f) = f.take()
            {
                f(root);
            }
        }));
    }

    /// A new pack is created only in a directory that holds the store's marker at that
    /// moment, and only its folders below the root are created: a volume that goes away after the directory was found
    /// verified (its path missing now) is never made again on the disk underneath.
    #[test]
    fn a_new_pack_is_never_created_once_the_root_has_gone() {
        let dir = TempDir::new().unwrap();
        let (root, mut store) = open(&dir);
        preview(&mut store, "front", 10 * SEC);
        let aside = dir.path().join("aside");
        let moved = aside.clone();
        at(&mut store, Seam::NewPack, move |root| {
            fs::rename(root, &moved).unwrap();
        });
        let image = Image {
            width: 64,
            height: 36,
            bytes: b"picture".to_vec(),
        };
        assert!(away(store.append_preview(
            "front",
            HOUR + 10 * SEC,
            image,
            "image/webp"
        )));
        assert!(!root.exists(), "the image directory was made again");
        assert_eq!(count(&store, "packs"), 1);
        assert_eq!(count(&store, "previews"), 1);
    }

    /// The owner's trust of a location publishes the marker only while the stamp still holds
    /// its tag when the marker is renamed into place: a drive swapped after the first check gets no marker.
    #[test]
    fn a_marker_is_not_published_when_the_stamp_goes_before_the_rename() {
        let dir = TempDir::new().unwrap();
        let images = dir.path().join("images");
        fs::create_dir(&images).unwrap();
        fs::write(images.join(".stamp"), "tag").unwrap();
        let root = ImageRoot::location(&images, ".stamp", "tag");
        let mut store =
            AnalysisStore::open_images(&dir.path().join("analysis.sqlite"), &root).unwrap();
        at(&mut store, Seam::Marked, |root| {
            fs::remove_file(root.join(".stamp")).unwrap();
        });
        assert!(store.trust_image_directory().is_err());
        assert!(!images.join(super::MARKER).exists());
        assert!(!images.join(super::MARKER_TEMP).exists());
    }

    /// A marker removed between repair's check and its commit (a detach after the marker was
    /// read) leaves every row: a file found missing then is no evidence.
    #[test]
    fn repair_commits_nothing_when_the_marker_goes_before_its_commit() {
        let dir = TempDir::new().unwrap();
        let (root, mut store) = open(&dir);
        preview(&mut store, "front", 10 * SEC);
        preview(&mut store, "front", HOUR + 10 * SEC);
        fs::remove_file(root.join("preview/front/1970-01-01/01.pack")).unwrap();
        at(&mut store, Seam::Commit, |root| {
            fs::remove_file(root.join(super::MARKER)).unwrap();
        });

        assert!(away(store.repair_packs()));
        assert_eq!(count(&store, "packs"), 2);
        assert_eq!(count(&store, "previews"), 2);
    }

    /// Repair reads the marker again before its transaction opens, so a drive that does not answer that read
    /// holds no write lock: another connection (the pictures' writer) writes meanwhile without waiting.
    #[test]
    fn repair_holds_no_write_lock_while_it_reads_the_marker() {
        let dir = TempDir::new().unwrap();
        let (root, mut store) = open(&dir);
        preview(&mut store, "front", 10 * SEC);
        preview(&mut store, "front", HOUR + 10 * SEC);
        // A pack found missing: the transaction deletes its rows.
        fs::remove_file(root.join("preview/front/1970-01-01/01.pack")).unwrap();
        let db = dir.path().join("analysis.sqlite");
        at(&mut store, Seam::Commit, move |_| {
            let other = rusqlite::Connection::open(&db).unwrap();
            other.busy_timeout(std::time::Duration::ZERO).unwrap();
            other
                .execute(
                    "UPDATE store_identity SET held_pictures = held_pictures",
                    [],
                )
                .unwrap();
        });
        assert_eq!(store.repair_packs().unwrap().missing_files, 1);
        assert_eq!(count(&store, "previews"), 1);
    }

    /// The root replaced after repair's check by a directory holding a shorter file at the same
    /// path (and no marker of the store's) commits nothing: the rows past the shorter length stay.
    #[test]
    fn repair_commits_nothing_after_reading_a_short_pack_on_a_replaced_root() {
        let dir = TempDir::new().unwrap();
        let (root, mut store) = open(&dir);
        preview(&mut store, "front", 10 * SEC);
        preview(&mut store, "front", 20 * SEC);
        at(&mut store, Seam::Checked, |root| {
            let away = root.with_file_name("away");
            fs::rename(root, &away).unwrap();
            let pack = root.join("preview/front/1970-01-01/00.pack");
            fs::create_dir_all(pack.parent().unwrap()).unwrap();
            fs::write(&pack, b"pic").unwrap();
        });

        assert!(away(store.repair_packs()));
        assert_eq!(count(&store, "previews"), 2);
        assert_eq!(
            fs::read(
                root.with_file_name("away")
                    .join("preview/front/1970-01-01/00.pack")
            )
            .unwrap()
            .len(),
            14
        );
    }

    /// A marker removed between a removed camera's check and the clearing of its pending files
    /// leaves them pending: a directory not found then is no evidence that it is gone.
    #[test]
    fn a_removed_cameras_files_stay_pending_when_the_marker_goes_before_the_clear() {
        let dir = TempDir::new().unwrap();
        let (_root, mut store) = open(&dir);
        preview(&mut store, "gone", 10 * SEC);
        at(&mut store, Seam::Commit, |root| {
            fs::remove_file(root.join(super::MARKER)).unwrap();
        });

        assert!(away(store.remove_camera("gone")));
        assert_eq!(store.removed_files_pending().unwrap(), ["gone"]);
    }

    /// A legacy store's marker is written only on a pack read again through the directory after
    /// the marker went in. The pack gone between the write and the read again (the volume detached, say) undoes the
    /// marker, and the store stays unverified.
    #[test]
    fn marking_a_legacy_store_is_undone_when_its_pack_goes_before_the_read_again() {
        let dir = TempDir::new().unwrap();
        let (root, mut store) = open(&dir);
        preview(&mut store, "front", 10 * SEC);
        drop(store);
        fs::remove_file(root.join(super::MARKER)).unwrap();
        let (_, mut store) = open(&dir);
        never_verified(&store);
        at(&mut store, Seam::Marked, |root| {
            fs::remove_file(root.join("preview/front/1970-01-01/00.pack")).unwrap();
        });

        assert!(!store.check_image_volume().unwrap());
        assert!(!root.join(super::MARKER).exists(), "the marker stayed");
        assert!(store.images_unverified().unwrap());
        assert_eq!(count(&store, "packs"), 1);
    }

    /// A crash after the marker's provisional copy is written and before it is renamed into place
    /// (here the check stops there) leaves no marker, so the store stays unverified; the next attempt removes the stray
    /// copy and marks the directory.
    #[test]
    fn a_crash_before_the_marker_is_renamed_leaves_the_store_unverified() {
        let dir = TempDir::new().unwrap();
        let (root, mut store) = open(&dir);
        preview(&mut store, "front", 10 * SEC);
        drop(store);
        fs::remove_file(root.join(super::MARKER)).unwrap();
        let (_, mut store) = open(&dir);
        never_verified(&store);
        at(&mut store, Seam::Marked, |_| panic!("the process stops"));
        let crashed =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.check_image_volume()));
        assert!(crashed.is_err());
        drop(store);
        assert!(root.join(super::MARKER_TEMP).is_file());
        assert!(
            !root.join(super::MARKER).exists(),
            "the marker was published"
        );

        let (_, mut store) = open(&dir);
        assert!(store.images_unverified().unwrap());
        assert!(store.check_image_volume().unwrap());
        assert!(!root.join(super::MARKER_TEMP).exists());
        assert!(store.image_volume().unwrap().is_present());
    }
}
