//! Dedicated store for full-size timed stills.
//!
//! Timed stills live in their own SQLite database (`timed-stills.sqlite`, schema version 2) beside
//! `analysis.sqlite` and store their hourly pack files under `<image_root>/timed/<camera>/<YYYY-MM-DD>/<HH>.pack`.
//! Keeping a separate database and pack subtree means timed-still writes, sealing, repair, retention,
//! camera removal, and relocation are all owned by one thread (the timed hand) and never share a
//! SQLite write lock or pack directory sweep with the analysis store.

use crate::error::StoreError;
use crate::packs::{
    Image, PackAppend, PackRepair, StoredImage, StoredRow, create_below, hour_pack_rel_path,
    invalid_data, is_valid_hour_pack_name, is_valid_utc_date, open_pack_at, read_slice,
    remove_empty_pack_parents, resolve_below,
};
use crate::relocate::{
    ImageCleanup, ImageCopy, UnsoundPack, copy_checked, pack_rows, sync_dir, unsound,
};
use crate::retain::RetainBudget;
use crate::volume::{ImageRoot, LocationStamp, stamp_holds};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use sw_geom::Us;
use uuid::Uuid;

/// Current schema version of the dedicated timed-stills database.
pub const TIMED_SCHEMA_VERSION: i64 = 2;

/// Default SQLite busy timeout for the timed-stills writer connection.
///
/// Only the timed hand writes this database (HTTP endpoints and probes open read-only WAL
/// connections), so a normal 5 s timeout handles any transient WAL reader/checkpoint overlap.
pub const TIMED_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const US_PER_HOUR: Us = 3_600 * 1_000_000;
const TIMED_SEAL_GRACE_US: Us = 60 * 1_000_000;
const TIMED_DIR: &str = "timed";
const TIMED_MARKER: &str = ".sw-timed";
const TIMED_MARKER_TEMP: &str = ".sw-timed.tmp";
const MAX_READ_BYTES: i64 = 64 * 1024 * 1024;

/// Metadata of one stored timed still returned by [`TimedReader::timed_stills_range`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedStillEntry {
    /// Capture timestamp in microseconds.
    pub at_us: Us,
    /// Image width in pixels.
    pub width: u16,
    /// Image height in pixels.
    pub height: u16,
}

/// Per-camera timed-still totals reported in `/status.timed_stills`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimedStillsSummary {
    /// Stored timed-still count for this camera.
    pub count: u64,
    /// Total pack bytes on disk for this camera's timed stills.
    pub bytes: u64,
    /// Timestamp of the newest stored timed still for this camera, if any.
    pub newest_us: Option<Us>,
}

/// Outcome of [`TimedStore::append_timed_still`] / [`TimedStore::append_timed_still_checked`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimedAppendOutcome {
    /// The timed still was written and committed.
    Stored,
    /// A timed still already existed at `(camera, at_us)`; the first image was kept untouched.
    Duplicate,
    /// The camera is retired or removed; nothing was written.
    Closed,
    /// The caller's cancellation signal fired before commit; bytes and transaction were rolled back.
    Cancelled,
}

/// Counts removed by [`TimedStore::remove_camera`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimedRemoveReport {
    /// Timed-still rows removed.
    pub timed_stills: u64,
    /// Timed pack rows and files removed.
    pub packs: u64,
    /// File bytes freed by unlinking packs.
    pub bytes_freed: u64,
}

/// Test-only hooks for deterministic interleaving tests across crates.
#[cfg(feature = "test-fixtures")]
mod hooks {
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};

    type Hook = Box<dyn Fn(&Path) + Send + Sync>;

    fn after_write_slot() -> &'static Mutex<Option<Hook>> {
        static SLOT: OnceLock<Mutex<Option<Hook>>> = OnceLock::new();
        SLOT.get_or_init(|| Mutex::new(None))
    }

    fn before_commit_slot() -> &'static Mutex<Option<Hook>> {
        static SLOT: OnceLock<Mutex<Option<Hook>>> = OnceLock::new();
        SLOT.get_or_init(|| Mutex::new(None))
    }

    /// Installs (or clears when `None`) a callback invoked after writing timed-still bytes to the
    /// pack file and before starting the SQLite transaction.
    pub fn set_timed_after_write_hook(hook: Option<Hook>) {
        *after_write_slot().lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// Installs (or clears when `None`) a callback invoked after `BEGIN IMMEDIATE` and row inserts
    /// and immediately before the cancellation check and `COMMIT`.
    pub fn set_timed_before_commit_hook(hook: Option<Hook>) {
        *before_commit_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    pub(super) fn fire_after_write(root: &Path) {
        let guard = after_write_slot().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hook) = guard.as_ref() {
            hook(root);
        }
    }

    pub(super) fn fire_before_commit(root: &Path) {
        let guard = before_commit_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hook) = guard.as_ref() {
            hook(root);
        }
    }
}

#[cfg(feature = "test-fixtures")]
pub use hooks::{set_timed_after_write_hook, set_timed_before_commit_hook};

/// Single-owner writer store for full-size timed stills.
pub struct TimedStore {
    conn: Connection,
    db_path: PathBuf,
    image_root: PathBuf,
    image_stamp: Option<LocationStamp>,
    broken_packs: Arc<Mutex<HashSet<String>>>,
    #[cfg(test)]
    synced_packs: Vec<PathBuf>,
    #[cfg(test)]
    fail_truncate: bool,
}

/// Read-only reader for the dedicated timed-stills database and pack files.
pub struct TimedReader {
    conn: Connection,
    image_root: PathBuf,
}

fn configure_writer(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(TIMED_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

fn configure_reader(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(TIMED_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(())
}

fn read_schema_version(conn: &Connection) -> Result<Option<i64>, StoreError> {
    let has_meta: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_meta {
        return Ok(None);
    }
    let version: Option<i64> = conn
        .query_row(
            "SELECT schema_version FROM meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(version)
}

#[derive(Clone, Debug)]
struct Identity {
    id: String,
    held_pictures: bool,
    verified: bool,
}

fn read_identity(conn: &Connection) -> Result<Identity, StoreError> {
    conn.query_row(
        "SELECT id, held_pictures, verified FROM timed_identity WHERE singleton = 1",
        [],
        |r| {
            Ok(Identity {
                id: r.get(0)?,
                held_pictures: r.get::<_, i64>(1)? != 0,
                verified: r.get::<_, i64>(2)? != 0,
            })
        },
    )
    .map_err(StoreError::from)
}

fn timed_dir(image_root: &Path) -> PathBuf {
    image_root.join(TIMED_DIR)
}

fn read_marker(dir: &Path) -> Option<String> {
    let path = dir.join(TIMED_MARKER);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut text = String::new();
    File::open(&path)
        .and_then(|f| f.take(256).read_to_string(&mut text))
        .ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn marker_holds(image_root: &Path, id: &str) -> bool {
    read_marker(&timed_dir(image_root)).as_deref() == Some(id)
}

fn write_marker(image_root: &Path, id: &str) -> Result<(), StoreError> {
    let dir = timed_dir(image_root);
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(TIMED_MARKER_TEMP);
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    f.write_all(id.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, dir.join(TIMED_MARKER))?;
    sync_dir(&dir)?;
    Ok(())
}

fn is_valid_camera(camera: &str) -> bool {
    !camera.is_empty()
        && camera.len() <= 128
        && camera != "."
        && camera != ".."
        && camera
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn timed_pack_rel_path(camera: &str, at_us: Us) -> Result<String, StoreError> {
    if !is_valid_camera(camera) {
        return Err(StoreError::InvalidInput("invalid camera name"));
    }
    hour_pack_rel_path(TIMED_DIR, camera, at_us)
}

fn is_valid_timed_rel_path(rel_path: &str) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    parts.len() == 4
        && parts[0] == TIMED_DIR
        && is_valid_camera(parts[1])
        && is_valid_utc_date(parts[2])
        && is_valid_hour_pack_name(parts[3])
}

fn try_resolve_timed_path(
    image_root: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, StoreError> {
    if !is_valid_timed_rel_path(rel_path) {
        return Ok(None);
    }
    resolve_below(image_root, rel_path)
}

fn resolve_timed_path(image_root: &Path, rel_path: &str) -> Result<PathBuf, StoreError> {
    try_resolve_timed_path(image_root, rel_path)?
        .ok_or_else(|| invalid_data(format!("invalid timed pack path: {rel_path}")))
}

fn hour_seal_deadline(at_us: Us) -> Us {
    let period_start = at_us.div_euclid(US_PER_HOUR).saturating_mul(US_PER_HOUR);
    period_start
        .saturating_add(US_PER_HOUR)
        .saturating_add(TIMED_SEAL_GRACE_US)
}

impl TimedStore {
    /// Opens (or creates) the dedicated timed-stills database at `path` with packs under
    /// `<image_root>/timed/`.
    pub fn open(path: &Path, image_root: &Path) -> Result<Self, StoreError> {
        Self::open_images(path, &ImageRoot::data(image_root))
    }

    /// Opens (or creates) the dedicated timed-stills database at `path` for the images directory
    /// described by `images`.
    pub fn open_images(path: &Path, images: &ImageRoot) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        configure_writer(&conn)?;
        let version = read_schema_version(&conn)?;
        match version {
            Some(v) if v > TIMED_SCHEMA_VERSION => return Err(StoreError::TooNew(v)),
            Some(v) if v < 1 => return Err(StoreError::TooOld(v)),
            _ => {}
        }
        if version != Some(TIMED_SCHEMA_VERSION) {
            let tx = conn.unchecked_transaction()?;
            if version.is_none() {
                tx.execute_batch(include_str!("timed-schema.sql"))?;
                tx.execute(
                    "INSERT INTO meta(singleton, schema_version) VALUES (1, 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO timed_identity(singleton, id, held_pictures, verified)
                     VALUES (1, ?1, 0, 0)",
                    [Uuid::new_v4().to_string()],
                )?;
            }
            tx.execute_batch(include_str!("timed-schema-2.sql"))?;
            tx.execute(
                "UPDATE meta SET schema_version = ?1",
                [TIMED_SCHEMA_VERSION],
            )?;
            tx.commit()?;
        }
        Ok(Self {
            conn,
            db_path: path.to_path_buf(),
            image_root: images.dir.clone(),
            image_stamp: images.stamp.clone(),
            broken_packs: Arc::new(Mutex::new(HashSet::new())),
            #[cfg(test)]
            synced_packs: Vec::new(),
            #[cfg(test)]
            fail_truncate: false,
        })
    }

    /// Adjusts the SQLite busy timeout on this writer connection.
    pub fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        self.conn.busy_timeout(timeout)?;
        Ok(())
    }

    /// Opens a read-only [`TimedReader`] for this store.
    pub fn reader(&self) -> Result<TimedReader, StoreError> {
        TimedReader::open(&self.db_path, &self.image_root)
    }

    fn pack_broken(&self, rel_path: &str) -> bool {
        self.broken_packs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(rel_path)
    }

    fn stamp_present(&self) -> bool {
        stamp_holds(&self.image_root, self.image_stamp.as_ref())
    }

    /// Whether this store has ever stored timed stills (or still has rows in `timed_packs`).
    pub fn holds_pictures(&self) -> Result<bool, StoreError> {
        let ident = read_identity(&self.conn)?;
        if ident.held_pictures {
            return Ok(true);
        }
        let any: bool =
            self.conn
                .query_row("SELECT EXISTS(SELECT 1 FROM timed_packs)", [], |r| r.get(0))?;
        Ok(any)
    }

    /// Whether `<image_root>/timed/` currently holds this store's marker.
    pub fn images_marked(&self) -> Result<bool, StoreError> {
        let ident = read_identity(&self.conn)?;
        Ok(self.stamp_present() && marker_holds(&self.image_root, &ident.id))
    }

    /// Writes this store's timed marker into `<image_root>/timed/` (`spywake analysis images trust`).
    pub fn trust_image_directory(&mut self) -> Result<(), StoreError> {
        if !self.stamp_present() {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let ident = read_identity(&self.conn)?;
        write_marker(&self.image_root, &ident.id)?;
        self.conn.execute(
            "UPDATE timed_identity SET verified = 1 WHERE singleton = 1",
            [],
        )?;
        Ok(())
    }

    /// Whether this store has previously held timed stills or been verified, yet its timed marker
    /// or location stamp is currently missing.
    pub fn images_unverified(&self) -> Result<bool, StoreError> {
        let ident = read_identity(&self.conn)?;
        if !self.stamp_present() {
            return Ok(true);
        }
        Ok((ident.held_pictures || ident.verified) && !marker_holds(&self.image_root, &ident.id))
    }

    /// Verifies that the timed pack directory belongs to this store, initializing its marker on
    /// first use when the store has never held pictures and the images location is mounted.
    pub fn check_image_volume(&mut self) -> Result<bool, StoreError> {
        if !self.stamp_present() {
            return Ok(false);
        }
        let ident = read_identity(&self.conn)?;
        if marker_holds(&self.image_root, &ident.id) {
            if !ident.verified {
                self.conn.execute(
                    "UPDATE timed_identity SET verified = 1 WHERE singleton = 1",
                    [],
                )?;
            }
            return Ok(true);
        }
        if ident.held_pictures || ident.verified {
            return Ok(false);
        }
        // Fresh timed store: never create an external stamped root itself, only `timed/` inside it
        // once the root exists (or under the data directory's image root).
        if self.image_stamp.is_some()
            && !fs::symlink_metadata(&self.image_root).is_ok_and(|m| m.is_dir())
        {
            return Ok(false);
        }
        if let Some(other) = read_marker(&timed_dir(&self.image_root))
            && other != ident.id
        {
            return Ok(false);
        }
        write_marker(&self.image_root, &ident.id)?;
        self.conn.execute(
            "UPDATE timed_identity SET verified = 1 WHERE singleton = 1",
            [],
        )?;
        Ok(true)
    }

    fn still_present(&self) -> Result<bool, StoreError> {
        if !self.stamp_present() {
            return Ok(false);
        }
        let ident = read_identity(&self.conn)?;
        Ok(marker_holds(&self.image_root, &ident.id))
    }

    fn camera_closed(conn: &Connection, camera: &str) -> Result<bool, StoreError> {
        let closed: bool = conn
            .prepare_cached(
                "SELECT 1 FROM removed_cameras WHERE camera = ?1
                 UNION ALL
                 SELECT 1 FROM retired_cameras WHERE camera = ?1
                 LIMIT 1",
            )?
            .query_row([camera], |_| Ok(()))
            .optional()?
            .is_some();
        Ok(closed)
    }

    fn lookup_pack(&self, rel_path: &str) -> Result<Option<(i64, bool, i64)>, StoreError> {
        self.conn
            .prepare_cached("SELECT id, sealed, bytes FROM timed_packs WHERE path = ?1")?
            .query_row([rel_path], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))
            })
            .optional()
            .map_err(StoreError::from)
    }

    /// Appends a full-size timed still to `<image_root>/timed/<camera>/<YYYY-MM-DD>/<HH>.pack`.
    pub fn append_timed_still(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
    ) -> Result<TimedAppendOutcome, StoreError> {
        self.append_timed_still_checked(camera, at_us, image, media_type, || false)
    }

    /// Like [`TimedStore::append_timed_still`], checking `cancelled()` after writing bytes and
    /// immediately before committing the SQLite transaction. When `cancelled()` returns `true`, the
    /// transaction rolls back and the pack file is truncated back to its prior length.
    pub fn append_timed_still_checked(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<TimedAppendOutcome, StoreError> {
        if cancelled() {
            return Ok(TimedAppendOutcome::Cancelled);
        }
        if Self::camera_closed(&self.conn, camera)? {
            return Ok(TimedAppendOutcome::Closed);
        }
        let rel_path = timed_pack_rel_path(camera, at_us)?;
        let abs_path = resolve_timed_path(&self.image_root, &rel_path)?;
        if self.pack_broken(&rel_path) {
            return Err(invalid_data(
                "pack rollback truncation failed; waiting for repair",
            ));
        }
        if !self.check_image_volume()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }

        let existing = self.lookup_pack(&rel_path)?;
        if existing.is_some_and(|(_, sealed, _)| sealed) {
            return Err(StoreError::Sealed);
        }
        // First committed image at (camera, at_us) wins so immutable URLs never change bytes.
        let already_stored = self
            .conn
            .prepare_cached("SELECT 1 FROM timed_stills WHERE camera = ?1 AND at_us = ?2")?
            .query_row(params![camera, at_us], |_| Ok(()))
            .optional()?
            .is_some();
        if already_stored {
            return Ok(TimedAppendOutcome::Duplicate);
        }

        let len_u64 = u64::try_from(image.bytes.len())
            .map_err(|_| StoreError::InvalidInput("image too large"))?;
        let len_i64 =
            i64::try_from(len_u64).map_err(|_| StoreError::InvalidInput("image too large"))?;

        let (file, created) = self.open_pack_for_append(&rel_path, existing.map(|(_, _, b)| b))?;
        let mut append = PackAppend::start(
            file,
            rel_path.clone(),
            self.broken_packs.clone(),
            #[cfg(test)]
            std::mem::take(&mut self.fail_truncate),
        )?;
        let offset_u64 = append.start;
        let new_end_u64 = offset_u64
            .checked_add(len_u64)
            .ok_or(StoreError::InvalidInput("pack offset overflow"))?;
        let offset_i64 = i64::try_from(offset_u64)
            .map_err(|_| StoreError::InvalidInput("pack offset overflow"))?;
        let new_end_i64 = i64::try_from(new_end_u64)
            .map_err(|_| StoreError::InvalidInput("pack size overflow"))?;

        append.file.write_all(&image.bytes)?;
        if created && let Some(parent) = abs_path.parent() {
            sync_dir(parent)?;
        }
        #[cfg(feature = "test-fixtures")]
        hooks::fire_after_write(&self.image_root);

        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if Self::camera_closed(&tx, camera)? {
            return Ok(TimedAppendOutcome::Closed);
        }
        let already_stored = tx
            .prepare_cached("SELECT 1 FROM timed_stills WHERE camera = ?1 AND at_us = ?2")?
            .query_row(params![camera, at_us], |_| Ok(()))
            .optional()?
            .is_some();
        if already_stored {
            return Ok(TimedAppendOutcome::Duplicate);
        }
        let pack_id = match existing {
            Some((id, _, _)) => {
                tx.prepare_cached(
                    "UPDATE timed_packs
                     SET first_us = min(first_us, ?1),
                         last_us = max(last_us, ?1),
                         bytes = ?2
                     WHERE id = ?3",
                )?
                .execute(params![at_us, new_end_i64, id])?;
                id
            }
            None => tx
                .prepare_cached(
                    "INSERT INTO timed_packs(camera, path, first_us, last_us, bytes, sealed)
                     VALUES (?1, ?2, ?3, ?3, ?4, 0)
                     RETURNING id",
                )?
                .query_row(params![camera, rel_path, at_us, new_end_i64], |r| r.get(0))?,
        };
        tx.prepare_cached(
            "INSERT INTO timed_stills(camera, at_us, pack, offset, length, width, height, media_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(camera, at_us) DO NOTHING",
        )?
        .execute(params![
            camera,
            at_us,
            pack_id,
            offset_i64,
            len_i64,
            i64::from(image.width),
            i64::from(image.height),
            media_type,
        ])?;
        tx.prepare_cached("UPDATE timed_identity SET held_pictures = 1 WHERE held_pictures = 0")?
            .execute([])?;

        #[cfg(feature = "test-fixtures")]
        hooks::fire_before_commit(&self.image_root);

        if cancelled() {
            // Drop `tx` (SQLite rollback) and `append` (truncates uncommitted pack tail).
            return Ok(TimedAppendOutcome::Cancelled);
        }

        tx.commit()?;
        append.committed = true;
        Ok(TimedAppendOutcome::Stored)
    }

    fn open_pack_for_append(
        &self,
        rel_path: &str,
        existing_bytes: Option<i64>,
    ) -> Result<(File, bool), StoreError> {
        #[cfg(feature = "test-fixtures")]
        crate::volume::write_stall();
        let abs_path = resolve_timed_path(&self.image_root, rel_path)?;
        let present = || self.still_present();
        open_pack_at(
            &self.image_root,
            rel_path,
            &abs_path,
            existing_bytes,
            present,
        )
    }

    /// Seals timed packs whose UTC hour plus 60 s grace has elapsed, fsyncing each due pack before
    /// marking it `sealed = 1`. Open timed packs still inside their hour are untouched.
    pub fn seal_due(&mut self, now_us: Us) -> Result<(), StoreError> {
        if self.images_unverified()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let open_timed: Vec<(i64, String, Us)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, path, last_us FROM timed_packs WHERE sealed = 0 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut due_ids = Vec::new();
        for (id, path, last_us) in open_timed {
            let Some(abs_path) = try_resolve_timed_path(&self.image_root, &path)? else {
                continue;
            };
            if now_us < hour_seal_deadline(last_us) {
                continue;
            }
            match OpenOptions::new().append(true).open(&abs_path) {
                Ok(file) => {
                    file.sync_all()?;
                    #[cfg(test)]
                    self.synced_packs.push(abs_path.clone());
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::Io(e)),
            }
            due_ids.push(id);
        }
        if !due_ids.is_empty() {
            let tx = self.conn.transaction()?;
            {
                let mut stmt = tx.prepare("UPDATE timed_packs SET sealed = 1 WHERE id = ?1")?;
                for id in due_ids {
                    stmt.execute([id])?;
                }
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// Runs startup repair on `<image_root>/timed/` only: removes rows past EOF, deletes missing
    /// pack records, trims uncommitted tails, sweeps orphan pack files under `timed/`, and clears
    /// the broken-pack set.
    pub fn repair_packs(&mut self) -> Result<PackRepair, StoreError> {
        if !self.check_image_volume()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let timed_pack_rows: Vec<(i64, String, i64)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, path, bytes FROM timed_packs ORDER BY id ASC")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut report = PackRepair::default();
        let mut missing_ids = Vec::new();
        let mut existing = Vec::new();
        let mut known_paths = HashSet::new();
        let mut tails = Vec::new();

        for (id, rel_path, stored_bytes) in timed_pack_rows {
            let Some(abs_path) = try_resolve_timed_path(&self.image_root, &rel_path)? else {
                report.bad_rows = report.bad_rows.saturating_add(1);
                continue;
            };
            match fs::metadata(&abs_path) {
                Ok(meta) => {
                    if !meta.is_file() {
                        return Err(invalid_data(format!(
                            "timed pack path is not a regular file: {rel_path}"
                        )));
                    }
                    let file_len_i64 = i64::try_from(meta.len())
                        .map_err(|_| invalid_data("timed pack file exceeds i64 length"))?;
                    known_paths.insert(rel_path);
                    existing.push((id, abs_path, file_len_i64, stored_bytes));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => missing_ids.push(id),
                Err(e) => return Err(StoreError::Io(e)),
            }
        }

        if !self.still_present()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        {
            let tx = self.conn.transaction()?;
            {
                let mut del_stills = tx.prepare("DELETE FROM timed_stills WHERE pack = ?1")?;
                let mut del_pack = tx.prepare("DELETE FROM timed_packs WHERE id = ?1")?;
                for id in missing_ids {
                    del_stills.execute([id])?;
                    del_pack.execute([id])?;
                    report.missing_files = report.missing_files.saturating_add(1);
                }
            }
            {
                let mut trim_stills = tx.prepare(
                    "DELETE FROM timed_stills
                     WHERE pack = ?1
                       AND (offset < 0 OR length < 0 OR offset > ?2 OR length > ?2 - offset)",
                )?;
                let mut last_end = tx.prepare(
                    "SELECT coalesce(max(offset + length), 0) FROM timed_stills WHERE pack = ?1",
                )?;
                let mut update_bytes =
                    tx.prepare("UPDATE timed_packs SET bytes = ?1 WHERE id = ?2")?;
                for (id, abs_path, file_len_i64, stored_bytes) in existing {
                    if stored_bytes < 0 || file_len_i64 < stored_bytes {
                        let removed = trim_stills.execute(params![id, file_len_i64])?;
                        report.rows_past_end = report.rows_past_end.saturating_add(removed as u64);
                    }
                    let end: i64 = last_end.query_row([id], |r| r.get(0))?;
                    let end = end.clamp(0, file_len_i64);
                    if file_len_i64 > end {
                        report.tail_bytes = report
                            .tail_bytes
                            .saturating_add(u64::try_from(file_len_i64 - end).unwrap_or(0));
                        tails.push((abs_path, end));
                    }
                    if stored_bytes != end {
                        update_bytes.execute(params![end, id])?;
                    }
                }
            }
            tx.commit()?;
        }

        for (abs_path, end) in tails {
            if !self.still_present()? {
                return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
            }
            let file = OpenOptions::new().write(true).open(&abs_path)?;
            file.set_len(u64::try_from(end).unwrap_or(0))?;
        }

        // Sweep ONLY `<image_root>/timed/`.
        let root_timed = timed_dir(&self.image_root);
        match fs::symlink_metadata(&root_timed) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    report.ignored_entries = report.ignored_entries.saturating_add(1);
                } else {
                    sweep_timed_dir(
                        &self.image_root,
                        &root_timed,
                        &known_paths,
                        &mut report.orphan_files,
                        &mut report.ignored_entries,
                        &|| self.still_present(),
                    )?;
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::Io(e)),
        }

        self.broken_packs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(report)
    }

    /// Runs one bounded timed-still upkeep batch worked out fresh from the database:
    /// 1. Seals due hourly timed packs;
    /// 2. Deletes timed stills and sealed timed packs older than each camera's floor in
    ///    `age_floors` (up to `budget`);
    /// 3. Queries `SUM(bytes)` fresh and removes oldest sealed timed packs across all cameras while
    ///    over `max_bytes` (up to `budget`).
    ///
    /// Returns `Ok(true)` when more work remains for a follow-up batch, or `Ok(false)` when done.
    pub fn upkeep_batch(
        &mut self,
        now_us: Us,
        age_floors: &[(String, Us)],
        max_bytes: Option<u64>,
        budget: RetainBudget,
    ) -> Result<bool, StoreError> {
        if self.images_unverified()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        self.seal_due(now_us)?;

        let mut rows_used = 0u64;
        let mut packs_used = 0u64;

        // 1. Per-camera age deletion (only for cameras whose current footage read completed).
        for (camera, floor_us) in age_floors {
            if rows_used >= budget.rows || packs_used >= budget.packs {
                return Ok(true);
            }
            let room = budget.rows.saturating_sub(rows_used).max(1);
            let limit = i64::try_from(room).unwrap_or(i64::MAX);
            if !self.still_present()? {
                return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
            }
            let deleted: u64 = {
                let tx = self.conn.transaction()?;
                let n = tx.execute(
                    "DELETE FROM timed_stills
                     WHERE rowid IN (
                         SELECT rowid FROM timed_stills
                         WHERE camera = ?1 AND at_us < ?2
                         LIMIT ?3
                     )",
                    params![camera, floor_us, limit],
                )? as u64;
                tx.commit()?;
                n
            };
            rows_used = rows_used.saturating_add(deleted);
            if deleted >= room {
                return Ok(true);
            }

            // Remove sealed packs of this camera whose newest still is before the floor.
            while packs_used < budget.packs && rows_used < budget.rows {
                let candidate: Option<(i64, String)> = self
                    .conn
                    .prepare_cached(
                        "SELECT id, path FROM timed_packs
                         WHERE camera = ?1 AND sealed = 1 AND last_us < ?2
                         ORDER BY last_us ASC, id ASC
                         LIMIT 1",
                    )?
                    .query_row(params![camera, floor_us], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let Some((id, rel_path)) = candidate else {
                    break;
                };
                if !self.remove_pack_by_id(id, &rel_path)? {
                    break;
                }
                packs_used = packs_used.saturating_add(1);
                rows_used = rows_used.saturating_add(1);
            }
            if packs_used >= budget.packs || rows_used >= budget.rows {
                return Ok(true);
            }
        }

        // 2. Server-wide byte cap: query total bytes fresh from DB every batch (never cached).
        if let Some(cap) = max_bytes {
            let mut total: u64 = {
                let raw: i64 = self.conn.query_row(
                    "SELECT COALESCE(SUM(bytes), 0) FROM timed_packs",
                    [],
                    |r| r.get(0),
                )?;
                u64::try_from(raw).unwrap_or(0)
            };
            while total > cap {
                if packs_used >= budget.packs || rows_used >= budget.rows {
                    // Check if at least one sealed pack exists to prune in the next batch.
                    let has_sealed: bool = self
                        .conn
                        .query_row(
                            "SELECT 1 FROM timed_packs WHERE sealed = 1 LIMIT 1",
                            [],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                    return Ok(has_sealed);
                }
                let oldest: Option<(i64, String, u64)> = self
                    .conn
                    .prepare_cached(
                        "SELECT id, path, bytes FROM timed_packs
                         WHERE sealed = 1
                         ORDER BY last_us ASC, id ASC
                         LIMIT 1",
                    )?
                    .query_row([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                        ))
                    })
                    .optional()?;
                let Some((id, rel_path, bytes)) = oldest else {
                    break;
                };
                if !self.remove_pack_by_id(id, &rel_path)? {
                    break;
                }
                total = total.saturating_sub(bytes);
                packs_used = packs_used.saturating_add(1);
                rows_used = rows_used.saturating_add(1);
            }
        }

        Ok(false)
    }

    fn remove_pack_by_id(&mut self, id: i64, rel_path: &str) -> Result<bool, StoreError> {
        let Some(abs_path) = try_resolve_timed_path(&self.image_root, rel_path)? else {
            return Ok(false);
        };
        if !self.still_present()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM timed_stills WHERE pack = ?1", [id])?;
        tx.execute("DELETE FROM timed_packs WHERE id = ?1", [id])?;
        tx.commit()?;
        if !self.still_present()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        match fs::remove_file(&abs_path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::Io(e)),
        }
        remove_empty_pack_parents(&self.image_root, &abs_path);
        Ok(true)
    }

    /// Removes all timed stills and timed packs for `camera` and closes it to future writes.
    pub fn remove_camera(&mut self, camera: &str) -> Result<TimedRemoveReport, StoreError> {
        if !is_valid_camera(camera) {
            return Err(StoreError::InvalidInput("invalid camera name"));
        }
        let verified = self.check_image_volume()?;
        let packs: Vec<(i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, path FROM timed_packs WHERE camera = ?1")?;
            let rows = stmt.query_map([camera], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let had_packs = !packs.is_empty();
        if had_packs && !verified {
            // Close to future writes immediately, keep rows/files until volume returns.
            self.conn.execute(
                "INSERT INTO removed_cameras(camera, files_pending) VALUES (?1, 1)
                 ON CONFLICT(camera) DO UPDATE SET files_pending = 1",
                [camera],
            )?;
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }

        let mut report = TimedRemoveReport::default();
        {
            let tx = self.conn.transaction()?;
            tx.execute(
                "INSERT INTO removed_cameras(camera, files_pending) VALUES (?1, ?2)
                 ON CONFLICT(camera) DO UPDATE SET files_pending = excluded.files_pending",
                params![camera, i64::from(had_packs)],
            )?;
            tx.execute("DELETE FROM retired_cameras WHERE camera = ?1", [camera])?;
            report.timed_stills =
                tx.execute("DELETE FROM timed_stills WHERE camera = ?1", [camera])? as u64;
            report.packs =
                tx.execute("DELETE FROM timed_packs WHERE camera = ?1", [camera])? as u64;
            tx.commit()?;
        }

        if verified && had_packs {
            report.bytes_freed = self.remove_camera_dir(camera)?;
            self.conn.execute(
                "UPDATE removed_cameras SET files_pending = 0 WHERE camera = ?1",
                [camera],
            )?;
        }
        Ok(report)
    }

    /// Finishes removing `<image_root>/timed/<camera>/` for any removed cameras left pending while
    /// the images volume was away.
    pub fn remove_pending_camera_files(&mut self) -> Result<bool, StoreError> {
        let pending: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT camera FROM removed_cameras WHERE files_pending = 1")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if pending.is_empty() {
            return Ok(true);
        }
        if !self.check_image_volume()? {
            return Ok(false);
        }
        for camera in pending {
            if is_valid_camera(&camera) {
                let _ = self.remove_camera_dir(&camera)?;
            }
            self.conn.execute(
                "UPDATE removed_cameras SET files_pending = 0 WHERE camera = ?1",
                [&camera],
            )?;
        }
        Ok(true)
    }

    fn remove_camera_dir(&self, camera: &str) -> Result<u64, StoreError> {
        let cam_dir = timed_dir(&self.image_root).join(camera);
        let meta = match fs::symlink_metadata(&cam_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(StoreError::Io(e)),
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Ok(0);
        }
        let mut freed = 0u64;
        fn walk_remove(dir: &Path, freed: &mut u64) -> io::Result<()> {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let meta = fs::symlink_metadata(&path)?;
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    walk_remove(&path, freed)?;
                    let _ = fs::remove_dir(&path);
                } else if meta.is_file() {
                    *freed = freed.saturating_add(meta.len());
                    let _ = fs::remove_file(&path);
                }
            }
            Ok(())
        }
        walk_remove(&cam_dir, &mut freed)?;
        let _ = fs::remove_dir(&cam_dir);
        Ok(freed)
    }

    /// Every camera that currently holds timed packs/stills or pending removed-camera files.
    pub fn cameras(&self) -> Result<Vec<String>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT camera FROM (
                 SELECT camera FROM timed_packs
                 UNION SELECT camera FROM timed_stills
                 UNION SELECT camera FROM removed_cameras WHERE files_pending = 1
             ) ORDER BY camera",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Timed packs whose on-disk file is missing or shorter than its committed byte length.
    pub fn unsound_packs(&self) -> Result<Vec<UnsoundPack>, StoreError> {
        let find = |path: &str| try_resolve_timed_path(&self.image_root, path);
        unsound(pack_rows(&self.conn, "timed_packs")?, find)
    }

    /// Marks `<dest>/timed/` in place for a same-directory images relocation.
    pub fn mark_in_place(
        &mut self,
        dest: &Path,
        stamp: Option<&LocationStamp>,
    ) -> Result<(), StoreError> {
        if !stamp_holds(dest, stamp) {
            return Err(StoreError::ImageVolumeAway(dest.to_path_buf()));
        }
        let ident = read_identity(&self.conn)?;
        if !marker_holds(dest, &ident.id) {
            if let Some(other) = read_marker(&timed_dir(dest))
                && other != ident.id
            {
                return Err(StoreError::InvalidInput(
                    "timed directory belongs to another store",
                ));
            }
            write_marker(dest, &ident.id)?;
        }
        self.conn.execute(
            "UPDATE timed_identity SET verified = 1 WHERE singleton = 1",
            [],
        )?;
        Ok(())
    }

    /// Copies every timed pack into `<dest>/timed/...` (exclusive write, SHA-256 readback verify,
    /// atomic rename) and writes `<dest>/timed/.sw-timed` last.
    pub fn copy_images(
        &self,
        dest: &Path,
        stamp: Option<&LocationStamp>,
    ) -> Result<ImageCopy, StoreError> {
        if !stamp_holds(dest, stamp) {
            return Err(StoreError::ImageVolumeAway(dest.to_path_buf()));
        }
        let ident = read_identity(&self.conn)?;
        let rows = pack_rows(&self.conn, "timed_packs")?;
        if rows.is_empty() && !ident.held_pictures && !ident.verified {
            return Ok(ImageCopy::default());
        }
        if ident.held_pictures && !self.still_present()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }

        let mut copied = ImageCopy::default();
        for (rel_path, expected_bytes) in rows {
            let src = resolve_timed_path(&self.image_root, &rel_path)?;
            let dst = resolve_timed_path(dest, &rel_path)?;
            create_below(dest, Path::new(&rel_path).parent())?;
            copy_checked(&src, &dst, expected_bytes)?;
            if let Some(parent) = dst.parent() {
                sync_dir(parent)?;
            }
            copied.packs = copied.packs.saturating_add(1);
            copied.bytes = copied.bytes.saturating_add(expected_bytes);
        }

        write_marker(dest, &ident.id)?;
        Ok(copied)
    }

    /// Removes copied timed packs and `<old_root>/timed/.sw-timed` from `old_root` once this store
    /// is opened at the new location and verified.
    pub fn remove_images_from(&self, old_root: &Path) -> Result<ImageCleanup, StoreError> {
        let ident = read_identity(&self.conn)?;
        if !marker_holds(old_root, &ident.id) {
            return Ok(ImageCleanup::default());
        }
        let rows: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT path FROM timed_packs ORDER BY id ASC")?;
            let mapped = stmt.query_map([], |r| r.get(0))?;
            mapped.collect::<Result<_, _>>()?
        };
        // Ensure every timed pack exists at the new root before deleting from the old root.
        for rel_path in &rows {
            let new_abs = resolve_timed_path(&self.image_root, rel_path)?;
            if !fs::symlink_metadata(&new_abs).is_ok_and(|m| m.is_file()) {
                return Err(invalid_data(
                    "timed pack missing at destination before old-copy cleanup",
                ));
            }
        }
        let mut cleanup = ImageCleanup::default();
        for rel_path in &rows {
            if !marker_holds(old_root, &ident.id) {
                return Err(StoreError::ImageVolumeAway(old_root.to_path_buf()));
            }
            if let Some(old_abs) = try_resolve_timed_path(old_root, rel_path)? {
                match fs::remove_file(&old_abs) {
                    Ok(()) => {
                        cleanup.packs = cleanup.packs.saturating_add(1);
                        remove_empty_pack_parents(old_root, &old_abs);
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(StoreError::Io(e)),
                }
            }
        }
        let old_timed = timed_dir(old_root);
        let _ = fs::remove_file(old_timed.join(TIMED_MARKER));
        let _ = fs::remove_file(old_timed.join(TIMED_MARKER_TEMP));
        let _ = fs::remove_dir(&old_timed);
        if fs::symlink_metadata(&old_timed).is_ok()
            && let Ok(entries) = fs::read_dir(&old_timed)
        {
            cleanup.left = entries.count() as u64;
        }
        Ok(cleanup)
    }
}

fn sweep_timed_dir(
    image_root: &Path,
    dir: &Path,
    known: &HashSet<String>,
    orphans: &mut u64,
    ignored: &mut u64,
    present: &dyn Fn() -> Result<bool, StoreError>,
) -> Result<bool, StoreError> {
    let mut empty = true;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let path = entry.path();
        if dir == timed_dir(image_root) && (name == TIMED_MARKER || name == TIMED_MARKER_TEMP) {
            empty = false;
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            *ignored = ignored.saturating_add(1);
            empty = false;
            continue;
        }
        if meta.is_dir() {
            let child_empty = sweep_timed_dir(image_root, &path, known, orphans, ignored, present)?;
            if child_empty {
                let _ = fs::remove_dir(&path);
            } else {
                empty = false;
            }
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(image_root)
                .ok()
                .and_then(|p| p.to_str())
                .map(str::to_owned);
            if let Some(rel) = rel
                && is_valid_timed_rel_path(&rel)
            {
                if known.contains(&rel) {
                    empty = false;
                } else {
                    if !present()? {
                        return Err(StoreError::ImageVolumeAway(image_root.to_path_buf()));
                    }
                    match fs::remove_file(&path) {
                        Ok(()) => *orphans = orphans.saturating_add(1),
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        Err(e) => return Err(StoreError::Io(e)),
                    }
                }
            } else {
                *ignored = ignored.saturating_add(1);
                empty = false;
            }
        } else {
            *ignored = ignored.saturating_add(1);
            empty = false;
        }
    }
    Ok(empty)
}

impl TimedReader {
    /// Opens a read-only reader on the dedicated timed-stills database at `path`.
    pub fn open(path: &Path, image_root: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        configure_reader(&conn)?;
        match read_schema_version(&conn)? {
            Some(v) if v == TIMED_SCHEMA_VERSION => {}
            Some(v) if v > TIMED_SCHEMA_VERSION => return Err(StoreError::TooNew(v)),
            Some(v) => return Err(StoreError::TooOld(v)),
            None => return Err(StoreError::TooOld(0)),
        }
        Ok(Self {
            conn,
            image_root: image_root.to_path_buf(),
        })
    }

    /// Reads the timed still stored for `camera` at the exact timestamp `at_us`.
    pub fn timed_still_at(
        &self,
        camera: &str,
        at_us: Us,
    ) -> Result<Option<StoredImage>, StoreError> {
        self.timed_still_nearest(camera, at_us, 0)
    }

    /// Reads the timed still nearest to `at_us` within `tolerance_us` (earlier wins ties).
    pub fn timed_still_nearest(
        &self,
        camera: &str,
        at_us: Us,
        tolerance_us: Us,
    ) -> Result<Option<StoredImage>, StoreError> {
        if tolerance_us < 0 {
            return Err(StoreError::InvalidInput("negative tolerance"));
        }
        let lo = at_us.saturating_sub(tolerance_us);
        let hi = at_us.saturating_add(tolerance_us);
        let nearest = |sql: &str, from: Us, to: Us| {
            let mut stmt = self.conn.prepare_cached(sql)?;
            stmt.query_row(params![camera, from, to], StoredRow::read)
                .optional()
        };
        let before = nearest(
            "SELECT s.camera, s.at_us, s.media_type, s.width, s.height, s.offset, s.length, pk.path
             FROM timed_stills s
             JOIN timed_packs pk ON pk.id = s.pack
             WHERE s.camera = ?1 AND s.at_us >= ?2 AND s.at_us <= ?3
             ORDER BY s.at_us DESC
             LIMIT 1",
            lo,
            at_us,
        )?;
        let after = nearest(
            "SELECT s.camera, s.at_us, s.media_type, s.width, s.height, s.offset, s.length, pk.path
             FROM timed_stills s
             JOIN timed_packs pk ON pk.id = s.pack
             WHERE s.camera = ?1 AND s.at_us > ?2 AND s.at_us <= ?3
             ORDER BY s.at_us ASC
             LIMIT 1",
            at_us,
            hi,
        )?;
        // The first of two as near is the earlier one.
        let chosen = [before, after].into_iter().flatten();
        let Some(row) = chosen.min_by_key(|row| at_us.abs_diff(row.at_us)) else {
            return Ok(None);
        };
        if row.length > MAX_READ_BYTES {
            return Ok(None);
        }
        let Some(abs_path) = try_resolve_timed_path(&self.image_root, &row.pack_path)? else {
            return Ok(None);
        };
        let bytes = read_slice(&abs_path, row.offset, row.length)?;
        Ok(bytes.map(|bytes| row.with_bytes(bytes)))
    }

    /// Lists stored timed stills for `camera` in `[from_us, to_us)`, oldest first, returning up to
    /// `limit` items and whether more follow in the range.
    pub fn timed_stills_range(
        &self,
        camera: &str,
        from_us: Us,
        to_us: Us,
        limit: u32,
    ) -> Result<(Vec<TimedStillEntry>, bool), StoreError> {
        if limit == 0 || to_us <= from_us {
            return Ok((Vec::new(), false));
        }
        let fetch = i64::from(limit).saturating_add(1);
        let mut stmt = self.conn.prepare_cached(
            "SELECT at_us, width, height
             FROM timed_stills
             WHERE camera = ?1 AND at_us >= ?2 AND at_us < ?3
             ORDER BY at_us ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![camera, from_us, to_us, fetch], |r| {
            Ok(TimedStillEntry {
                at_us: r.get(0)?,
                width: u16::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                height: u16::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
            })
        })?;
        let mut entries: Vec<TimedStillEntry> = rows.collect::<Result<_, _>>()?;
        let has_more = entries.len() > limit as usize;
        if has_more {
            entries.truncate(limit as usize);
        }
        Ok((entries, has_more))
    }

    /// Per-camera count, byte total, and newest timestamp across all stored timed stills.
    pub fn timed_stills_summary(&self) -> Result<BTreeMap<String, TimedStillsSummary>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT camera, sum(stills), sum(bytes),
                    (SELECT max(at_us) FROM timed_stills s WHERE s.camera = p.camera)
             FROM timed_packs p GROUP BY camera",
        )?;
        let rows = stmt.query_map([], |r| {
            let summary = TimedStillsSummary {
                count: u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                bytes: u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                newest_us: r.get(3)?,
            };
            Ok((r.get(0)?, summary))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Total timed-still pack bytes across all cameras.
    pub fn picture_bytes(&self) -> Result<u64, StoreError> {
        let raw: i64 =
            self.conn
                .query_row("SELECT COALESCE(SUM(bytes), 0) FROM timed_packs", [], |r| {
                    r.get(0)
                })?;
        Ok(u64::try_from(raw).unwrap_or(0))
    }

    /// Total timed-still pack bytes for one camera.
    pub fn camera_picture_bytes(&self, camera: &str) -> Result<u64, StoreError> {
        let raw: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(bytes), 0) FROM timed_packs WHERE camera = ?1",
            [camera],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(raw).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn frame(bytes: &[u8]) -> Image {
        Image {
            width: 640,
            height: 360,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn seal_due_does_not_sync_open_timed_pack_until_hour_ends() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("analysis");
        let mut store = TimedStore::open(&dir.path().join("timed-stills.sqlite"), &root).unwrap();
        assert_eq!(
            store
                .append_timed_still("cam1", 10_000_000, frame(b"timed"), "image/webp")
                .unwrap(),
            TimedAppendOutcome::Stored
        );
        store.synced_packs.clear();

        store.seal_due(30_000_000).unwrap();
        assert!(store.synced_packs.is_empty());
        let sealed: i64 = store
            .conn
            .query_row("SELECT sealed FROM timed_packs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sealed, 0);

        store.seal_due(US_PER_HOUR + TIMED_SEAL_GRACE_US).unwrap();
        assert_eq!(
            store.synced_packs,
            vec![root.join("timed/cam1/1970-01-01/00.pack")]
        );
        let sealed: i64 = store
            .conn
            .query_row("SELECT sealed FROM timed_packs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sealed, 1);
    }

    #[test]
    fn a_timed_pack_whose_rollback_truncation_fails_refuses_further_appends_until_repair() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("timed-stills.sqlite");
        let root = dir.path().join("analysis");
        let mut store = TimedStore::open(&db, &root).unwrap();

        let first = b"first-still";
        assert_eq!(
            store
                .append_timed_still("cam1", 10_000_000, frame(first), "image/webp")
                .unwrap(),
            TimedAppendOutcome::Stored
        );
        let pack = root.join("timed/cam1/1970-01-01/00.pack");
        assert_eq!(fs::metadata(&pack).unwrap().len(), first.len() as u64);

        // Cancel after write with truncation failure injected -> pack marked broken, tail left.
        let aborted = b"aborted-timed-still";
        store.fail_truncate = true;
        let calls = std::cell::Cell::new(0u8);
        assert_eq!(
            store
                .append_timed_still_checked(
                    "cam1",
                    20_000_000,
                    frame(aborted),
                    "image/webp",
                    || {
                        let n = calls.get() + 1;
                        calls.set(n);
                        n >= 2
                    }
                )
                .unwrap(),
            TimedAppendOutcome::Cancelled
        );
        assert_eq!(
            fs::metadata(&pack).unwrap().len(),
            (first.len() + aborted.len()) as u64
        );

        let refused = store.append_timed_still("cam1", 30_000_000, frame(b"fresh"), "image/webp");
        assert!(matches!(refused, Err(StoreError::Io(_))));

        let report = store.repair_packs().unwrap();
        assert_eq!(report.tail_bytes, aborted.len() as u64);
        assert_eq!(fs::metadata(&pack).unwrap().len(), first.len() as u64);

        assert_eq!(
            store
                .append_timed_still("cam1", 30_000_000, frame(b"fresh"), "image/webp")
                .unwrap(),
            TimedAppendOutcome::Stored
        );
        let reader = store.reader().unwrap();
        assert_eq!(
            reader
                .timed_still_at("cam1", 10_000_000)
                .unwrap()
                .unwrap()
                .bytes,
            first
        );
        assert_eq!(
            reader
                .timed_still_at("cam1", 30_000_000)
                .unwrap()
                .unwrap()
                .bytes,
            b"fresh"
        );
    }
}
