use crate::{AnalysisStore, StoreError, StoreReader};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::Offset;
use rusqlite::{OptionalExtension, Row, params, types::Type};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_geom::{Rect, Us};
use uuid::Uuid;

const US_PER_HOUR: Us = 3_600_000_000;
const US_PER_DAY: Us = 86_400_000_000;
/// How long after the end of its UTC hour a preview pack is sealed: pictures still in the image queue from the hour's
/// last seconds land.
const PREVIEW_SEAL_GRACE_US: Us = 60_000_000;
/// How long after the end of its UTC day a snapshot pack is sealed. A motion incident's snapshots are held until the
/// incident is published, so one is stored up to the 10-minute motion cap (`IncidentSettings::motion_max_us`) after
/// its picture, plus the 3 s quiet gap that closes the interval, the writer's wait for an encode still in flight and
/// the encode itself. 15 minutes covers that with room, so motion that runs over midnight still stores its snapshot
/// in its own day's pack instead of being refused as sealed. A longer motion cap needs a longer grace.
pub const SNAPSHOT_SEAL_GRACE_US: Us = 15 * 60 * 1_000_000;
const FSYNC_INTERVAL: Duration = Duration::from_secs(1);
/// The widest a snapshot is stored when it is made (its analysis picture's width). A
/// main-stream rendition added later is wider than this, so it adds a width the snapshot did not have.
pub const SNAPSHOT_WIDTH: u16 = 640;

/// What a main-stream rendition of a snapshot is made from and checked against: its camera, its picture
/// time, and the sizes stored for it.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotSource {
    /// Camera identifier.
    pub camera: String,
    /// The snapshot's picture time, in microseconds.
    pub at_us: Us,
    /// The stored renditions' `(width, height)`, narrowest first: the snapshot's own widths and, once made, its
    /// main-stream rendition.
    pub sizes: Vec<(u16, u16)>,
}

/// Metadata for a new snapshot row to store alongside its encoded image renditions.
#[derive(Clone, Debug, PartialEq)]
pub struct NewSnapshot {
    /// Stable UUID identifying the snapshot.
    pub uuid: Uuid,
    /// UUID of the incident this snapshot belongs to.
    pub incident: Uuid,
    /// Camera identifier.
    pub camera: String,
    /// Picture timestamp in microseconds.
    pub at_us: Us,
    /// Encoded image MIME type (for example `"image/webp"`).
    pub media_type: String,
    /// JSON array of quantised bounding boxes stored on the snapshot row.
    pub boxes_json: String,
    /// The subject crop cut from the same picture, if the snapshot has one.
    pub subject: Option<NewSubject>,
}

/// A snapshot's subject crop: the region of the analysis picture it shows and its one encoded image.
#[derive(Clone, Debug, PartialEq)]
pub struct NewSubject {
    /// The region, in fractions of the analysis picture (top-left origin).
    pub region: Rect,
    /// The encoded crop.
    pub image: Image,
}

/// A stored subject crop's region and image size, as [`StoreReader::incident`] gives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoredSubject {
    /// The region, in fractions of the analysis picture (top-left origin).
    pub region: Rect,
    /// Image width in pixels.
    pub width: u16,
    /// Image height in pixels.
    pub height: u16,
}

/// An encoded still image together with its pixel dimensions.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    /// Image width in pixels.
    pub width: u16,
    /// Image height in pixels.
    pub height: u16,
    /// Encoded image bytes.
    pub bytes: Vec<u8>,
}

/// A stored still image read back from an image pack file.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredImage {
    /// Camera identifier.
    pub camera: String,
    /// Picture timestamp in microseconds.
    pub at_us: Us,
    /// Image width in pixels.
    pub width: u16,
    /// Image height in pixels.
    pub height: u16,
    /// Encoded image MIME type.
    pub media_type: String,
    /// Encoded image bytes read from the pack file.
    pub bytes: Vec<u8>,
}

/// Counts of inconsistencies fixed by [`AnalysisStore::repair_packs`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PackRepair {
    /// Preview, snapshot and subject crop image rows whose byte range exceeded the file length.
    pub rows_past_end: u64,
    /// Pack rows whose underlying file was missing on disk.
    pub missing_files: u64,
    /// Orphan pack files under `preview/` and `snapshot/` with no matching row in `packs`.
    pub orphan_files: u64,
    /// Unexpected entries (non-pack files or symlinks) left untouched under `preview/` and
    /// `snapshot/` (or if `preview` / `snapshot` itself is not a real directory).
    pub ignored_entries: u64,
    /// Pack rows whose stored path failed path validation and were skipped untouched.
    pub bad_rows: u64,
    /// Bytes cut from pack files past the end of their last stored picture (appends whose rows never committed).
    pub tail_bytes: u64,
}

impl AnalysisStore {
    /// Appends to the camera's pack for the UTC hour of `at_us` (file first, row second).
    ///
    /// Pack files live under `<image_root>/preview/<camera>/<YYYY-MM-DD>/<HH>.pack` and are
    /// fsynced at most once a second on append. Refuses with [`StoreError::Sealed`] if that
    /// hour's pack has already been sealed, with [`StoreError::InvalidInput`] if `camera` is not
    /// 1 to 64 bytes of `a`..=`z`, `0`..=`9`, `-` and `_` or `at_us` is outside the supported UTC
    /// calendar range, and with [`StoreError::Io`] (`InvalidData`) if an existing pack row's file
    /// is missing or shorter than its recorded `bytes` (until [`AnalysisStore::repair_packs`]
    /// runs). Writing a second preview at the same `(camera, at_us)` appends the new bytes and
    /// updates the existing index row to point at them. While the image directory is not verified as the
    /// store's the call fails with [`StoreError::ImageVolumeAway`] before any file is
    /// touched, so nothing is written onto an empty mount point.
    pub fn append_preview(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
    ) -> Result<(), StoreError> {
        // A removed or retired camera gets no rows or files again.
        if self.writes_closed(camera)? {
            return Ok(());
        }
        let rel_path = preview_pack_rel_path(camera, at_us)?;
        let abs_path = resolve_pack_path(&self.image_root, &rel_path)?;
        if self.pack_broken(&rel_path) {
            return Err(invalid_data(
                "pack rollback truncation failed; waiting for repair",
            ));
        }
        if !self.volume_for_writing()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }

        let existing = lookup_pack(&self.conn, &rel_path)?;
        if existing.is_some_and(|(_, sealed, _)| sealed) {
            return Err(StoreError::Sealed);
        }

        let len_u64 = u64::try_from(image.bytes.len())
            .map_err(|_| StoreError::InvalidInput("image too large"))?;
        let len_i64 =
            i64::try_from(len_u64).map_err(|_| StoreError::InvalidInput("image too large"))?;

        #[cfg(test)]
        if existing.is_none()
            && let Some(seam) = self.seam.as_mut()
        {
            seam(crate::store::Seam::NewPack, &self.image_root);
        }
        let (file, created) = open_pack_for_append(
            &self.conn,
            &self.image_root,
            &rel_path,
            existing.map(|(_, _, bytes)| bytes),
        )?;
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
        if created {
            self.sync_pack_parent_dir(&abs_path)?;
        }
        self.maybe_sync_packs(&abs_path, &append.file, false)?;
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Rows, &self.image_root);
        }

        // The write lock first, and the camera checked again under it: a retirement or removal
        // committed since the check above wins. Its rows are not stored, and the bytes written past the pack's recorded
        // length are cut when `append` drops (an empty new pack file, with no row, goes with the startup sweep or the
        // purge).
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if crate::remove::camera_closed(&tx, camera)? {
            return Ok(());
        }
        let pack_id = store_pack(
            &tx,
            existing,
            ("preview", camera, &rel_path),
            at_us,
            new_end_i64,
        )?;

        tx.prepare_cached(
            "INSERT INTO previews(camera, at_us, pack, offset, length, width, height, media_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(camera, at_us) DO UPDATE SET
                 pack = excluded.pack,
                 offset = excluded.offset,
                 length = excluded.length,
                 width = excluded.width,
                 height = excluded.height,
                 media_type = excluded.media_type",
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
        held_pictures(&tx)?;
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::BeforeCommit, &self.image_root);
        }
        tx.commit()?;
        append.committed = true;
        Ok(())
    }

    /// Appends every rendition to the camera's snapshot pack for the UTC day; the snapshot row and
    /// its image rows in one transaction.
    ///
    /// Pack files live under `<image_root>/snapshot/<camera>/<YYYY-MM-DD>.pack` and are fsynced at
    /// most once a second on append. Refuses with [`StoreError::Sealed`] if that day's snapshot
    /// pack has already been sealed, with [`StoreError::UnknownIncident`] if `snapshot.incident`
    /// does not exist, with [`StoreError::InvalidInput`] for an invalid camera name or
    /// out-of-range timestamp, and with [`StoreError::Io`] (`InvalidData`) if an existing pack
    /// row's file is missing or shorter than its recorded `bytes`, before touching any file.
    /// Repeated widths in `images` keep the last rendition for that width; an empty `images` slice
    /// with no subject stores the snapshot row without creating a pack file.
    /// `snapshot.subject`'s image is appended after the renditions and its row stored in the same
    /// transaction; a region that is not finite or not inside the picture is refused with
    /// [`StoreError::InvalidInput`] before touching any file.
    /// A snapshot's own images are never wider than [`SNAPSHOT_WIDTH`] (640): an image wider than that
    /// is refused with [`StoreError::InvalidInput`] before touching any file (main-stream renditions
    /// above 640 are added only through [`AnalysisStore::append_rendition`]).
    /// A UUID names one content for good: when `snapshot.uuid` is already stored, an exact retry (the
    /// same fields, renditions and crop, byte for byte) returns `Ok` and writes nothing, and anything
    /// else is refused with [`StoreError::SnapshotChanged`] before touching any file.
    /// With pictures to write while the image directory is not verified as the store's, the call fails
    /// with [`StoreError::ImageVolumeAway`] before touching any file (as [`AnalysisStore::append_preview`]).
    pub fn append_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        self.append_snapshot_naming(snapshot, images, false)
    }

    /// As [`AnalysisStore::append_snapshot`], and in the same transaction the incident's row names the snapshot
    /// (its `snapshot_uuid`): for a snapshot stored after its incident closed, which no later incident write would
    /// name.
    pub fn append_late_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        self.append_snapshot_naming(snapshot, images, true)
    }

    fn append_snapshot_naming(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
        name_on_incident: bool,
    ) -> Result<(), StoreError> {
        // A removed or retired camera gets no rows or files again.
        if self.writes_closed(&snapshot.camera)? {
            return Ok(());
        }
        let rel_path = snapshot_pack_rel_path(&snapshot.camera, snapshot.at_us)?;
        let abs_path = resolve_pack_path(&self.image_root, &rel_path)?;
        if let Some(subject) = &snapshot.subject
            && !region_valid(subject.region)
        {
            return Err(StoreError::InvalidInput(
                "subject region outside the picture",
            ));
        }
        if images.iter().any(|image| image.width > SNAPSHOT_WIDTH) {
            return Err(StoreError::InvalidInput(
                "a snapshot's own image may not be wider than 640",
            ));
        }
        let to_write: Vec<&Image> = images
            .iter()
            .chain(snapshot.subject.as_ref().map(|s| &s.image))
            .collect();

        let incident_id: i64 = self
            .conn
            .prepare_cached("SELECT id FROM incidents WHERE uuid = ?1")?
            .query_row([snapshot.incident.as_bytes().as_slice()], |r| r.get(0))
            .optional()?
            .ok_or(StoreError::UnknownIncident(snapshot.incident))?;

        // One UUID, one content: an exact retry changes nothing, and other content under a stored UUID is refused.
        match self.stored_as(&snapshot, incident_id, &images)? {
            Some(true) => return Ok(()),
            Some(false) => return Err(StoreError::SnapshotChanged(snapshot.uuid)),
            None => {}
        }

        let existing = lookup_pack(&self.conn, &rel_path)?;
        if existing.is_some_and(|(_, sealed, _)| sealed) {
            return Err(StoreError::Sealed);
        }
        if !to_write.is_empty() && self.pack_broken(&rel_path) {
            return Err(invalid_data(
                "pack rollback truncation failed; waiting for repair",
            ));
        }

        if !to_write.is_empty() && !self.volume_for_writing()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let mut append = None;
        let written = if to_write.is_empty() {
            None
        } else {
            #[cfg(test)]
            if existing.is_none()
                && let Some(seam) = self.seam.as_mut()
            {
                seam(crate::store::Seam::NewPack, &self.image_root);
            }
            let (file, created) = open_pack_for_append(
                &self.conn,
                &self.image_root,
                &rel_path,
                existing.map(|(_, _, bytes)| bytes),
            )?;
            let append = append.insert(PackAppend::start(
                file,
                rel_path.clone(),
                self.broken_packs.clone(),
                #[cfg(test)]
                std::mem::take(&mut self.fail_truncate),
            )?);
            let mut cursor_u64 = append.start;
            let mut planned = Vec::with_capacity(to_write.len());
            for img in &to_write {
                let len_u64 = u64::try_from(img.bytes.len())
                    .map_err(|_| StoreError::InvalidInput("image too large"))?;
                let next_u64 = cursor_u64
                    .checked_add(len_u64)
                    .ok_or(StoreError::InvalidInput("pack offset overflow"))?;
                let offset_i64 = i64::try_from(cursor_u64)
                    .map_err(|_| StoreError::InvalidInput("pack offset overflow"))?;
                let len_i64 = i64::try_from(len_u64)
                    .map_err(|_| StoreError::InvalidInput("image too large"))?;
                let _ = i64::try_from(next_u64)
                    .map_err(|_| StoreError::InvalidInput("pack size overflow"))?;
                planned.push((img.width, img.height, offset_i64, len_i64));
                cursor_u64 = next_u64;
            }
            let new_end_i64 = i64::try_from(cursor_u64)
                .map_err(|_| StoreError::InvalidInput("pack size overflow"))?;

            for img in &to_write {
                append.file.write_all(&img.bytes)?;
            }
            if created {
                self.sync_pack_parent_dir(&abs_path)?;
            }
            // On the disk before the row commits, not at the next interval as a preview: an incident names its
            // snapshot as soon as it is stored, and the mirror's end a restart publishes names it before the pack check
            // could find a picture a power cut lost. Past the interval, the previews waiting are synced too, as before.
            self.maybe_sync_packs(&abs_path, &append.file, true)?;
            Some((planned, new_end_i64))
        };
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Rows, &self.image_root);
        }

        // Checked again under the write lock, as for a preview.
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if crate::remove::camera_closed(&tx, &snapshot.camera)? {
            return Ok(());
        }
        let snapshot_id: i64 = tx
            .prepare_cached(
                "INSERT INTO snapshots(uuid, incident, camera, at_us, media_type, boxes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 RETURNING id",
            )?
            .query_row(
                params![
                    snapshot.uuid.as_bytes().as_slice(),
                    incident_id,
                    snapshot.camera,
                    snapshot.at_us,
                    snapshot.media_type,
                    snapshot.boxes_json,
                ],
                |r| r.get(0),
            )?;

        if let Some((mut planned, new_end_i64)) = written {
            // The subject's image was written last.
            let subject_at = snapshot
                .subject
                .as_ref()
                .and_then(|s| planned.pop().map(|p| (s.region, p)));
            let pack_id = store_pack(
                &tx,
                existing,
                ("snapshot", &snapshot.camera, &rel_path),
                snapshot.at_us,
                new_end_i64,
            )?;

            let mut img_stmt = tx.prepare_cached(
                "INSERT INTO snapshot_images(snapshot, width, height, pack, offset, length)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(snapshot, width) DO UPDATE SET
                     height = excluded.height,
                     pack = excluded.pack,
                     offset = excluded.offset,
                     length = excluded.length",
            )?;
            for (width, height, offset_i64, len_i64) in planned {
                img_stmt.execute(params![
                    snapshot_id,
                    i64::from(width),
                    i64::from(height),
                    pack_id,
                    offset_i64,
                    len_i64,
                ])?;
            }
            if let Some((region, (width, height, offset_i64, len_i64))) = subject_at {
                tx.prepare_cached(
                    "INSERT INTO snapshot_subjects(snapshot, x, y, w, h, width, height, pack, offset, length)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )?
                .execute(params![
                    snapshot_id,
                    f64::from(region.x),
                    f64::from(region.y),
                    f64::from(region.w),
                    f64::from(region.h),
                    i64::from(width),
                    i64::from(height),
                    pack_id,
                    offset_i64,
                    len_i64,
                ])?;
            }
            held_pictures(&tx)?;
        }

        if name_on_incident {
            tx.prepare_cached("UPDATE incidents SET snapshot_uuid = ?1 WHERE id = ?2")?
                .execute(params![snapshot.uuid.as_bytes().as_slice(), incident_id])?;
        }

        tx.commit()?;
        #[cfg(test)]
        self.trace.push("committed");
        if let Some(append) = &mut append {
            append.committed = true;
        }
        Ok(())
    }

    /// Whether the snapshot `snapshot.uuid` names is stored with exactly this content (its incident, camera, time,
    /// media type and boxes, its original images with the last of a repeated width, and its crop with its region, each
    /// picture byte for byte): `None` when no snapshot has the UUID. A stored picture that cannot be read differs.
    /// Originals are never wider than [`SNAPSHOT_WIDTH`] (640), so every row above 640 is a main-stream rendition
    /// added via [`AnalysisStore::append_rendition`] and is excluded from this comparison; data written by the first
    /// version with renditions needs no migration because any row above 640 there is also a rendition.
    fn stored_as(
        &self,
        snapshot: &NewSnapshot,
        incident_id: i64,
        images: &[Image],
    ) -> Result<Option<bool>, StoreError> {
        type SnapshotRow = (i64, i64, String, Us, String, String);
        let row: Option<SnapshotRow> = self
            .conn
            .prepare_cached(
                "SELECT id, incident, camera, at_us, media_type, boxes FROM snapshots WHERE uuid = ?1",
            )?
            .query_row([snapshot.uuid.as_bytes().as_slice()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .optional()?;
        let Some((id, incident, camera, at_us, media_type, boxes)) = row else {
            return Ok(None);
        };
        if (
            incident,
            camera.as_str(),
            at_us,
            media_type.as_str(),
            boxes.as_str(),
        ) != (
            incident_id,
            snapshot.camera.as_str(),
            snapshot.at_us,
            snapshot.media_type.as_str(),
            snapshot.boxes_json.as_str(),
        ) {
            return Ok(Some(false));
        }
        let same_bytes = |path: &str, offset: i64, length: i64, bytes: &[u8]| {
            Ok::<_, StoreError>(
                usize::try_from(length).is_ok_and(|n| n == bytes.len())
                    && read_pack_slice(&self.image_root, path, offset, length)?.as_deref()
                        == Some(bytes),
            )
        };

        let mut wanted = std::collections::BTreeMap::new();
        for image in images {
            wanted.insert(image.width, image);
        }
        // Originals are never wider than SNAPSHOT_WIDTH (640), so every row above 640 is a main-stream rendition —
        // including data written by the first version with renditions, which needs no migration.
        let stored: Vec<(i64, i64, String, i64, i64)> = self
            .conn
            .prepare_cached(
                "SELECT i.width, i.height, pk.path, i.offset, i.length
                 FROM snapshot_images i JOIN packs pk ON pk.id = i.pack
                 WHERE i.snapshot = ?1 AND i.width <= ?2 ORDER BY i.width",
            )?
            .query_map(params![id, i64::from(SNAPSHOT_WIDTH)], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        if stored.len() != wanted.len() {
            return Ok(Some(false));
        }
        for ((width, height, path, offset, length), (want_width, image)) in
            stored.iter().zip(wanted)
        {
            if (*width, *height) != (i64::from(want_width), i64::from(image.height))
                || !same_bytes(path, *offset, *length, &image.bytes)?
            {
                return Ok(Some(false));
            }
        }

        type SubjectRow = ([f64; 4], i64, i64, String, i64, i64);
        let crop: Option<SubjectRow> = self
            .conn
            .prepare_cached(
                "SELECT c.x, c.y, c.w, c.h, c.width, c.height, pk.path, c.offset, c.length
                 FROM snapshot_subjects c JOIN packs pk ON pk.id = c.pack
                 WHERE c.snapshot = ?1",
            )?
            .query_row([id], |r| {
                Ok((
                    [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?],
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })
            .optional()?;
        Ok(Some(match (crop, &snapshot.subject) {
            (None, None) => true,
            (Some((region, width, height, path, offset, length)), Some(subject)) => {
                let r = subject.region;
                region == [r.x, r.y, r.w, r.h].map(f64::from)
                    && (width, height)
                        == (
                            i64::from(subject.image.width),
                            i64::from(subject.image.height),
                        )
                    && same_bytes(&path, offset, length, &subject.image.bytes)?
            }
            _ => false,
        }))
    }

    /// Stores `image` as the main-stream rendition of the snapshot `id`: one more width for it, wider
    /// than [`SNAPSHOT_WIDTH`], appended to the camera's snapshot pack of the UTC day of `now_us` (the day it is made,
    /// since the snapshot's own day's pack may be sealed), synced before its row commits as a snapshot's is. Its row
    /// goes with the snapshot's (`ON DELETE CASCADE`), so retention and a removed camera take it with the snapshot;
    /// its bytes go with that pack, when no picture in it is still stored.
    ///
    /// A snapshot has at most one width above [`SNAPSHOT_WIDTH`], its main-stream rendition (originals are never wider
    /// than [`SNAPSHOT_WIDTH`], so every row above 640 is a rendition, including data written by the first version with
    /// renditions, which needs no migration). When it already has one, the same image again (a retry) is
    /// `Ok(true)`, and any other is refused with [`StoreError::SnapshotChanged`], storing nothing.
    ///
    /// Returns `Ok(false)`, storing nothing, when the snapshot is not stored (or was removed meanwhile, checked again
    /// under the write lock), its camera's writes are closed, another rendition was stored meanwhile, or `deadline`
    /// has passed (checked at entry, after opening the pack before writing, under the write lock, and immediately
    /// before `tx.commit()`; a SQLite commit already started may still finish past `deadline`).
    /// Refuses an image no wider than [`SNAPSHOT_WIDTH`] with [`StoreError::InvalidInput`], a sealed pack for that day
    /// with [`StoreError::Sealed`], and, while the image directory is not verified as the store's, fails with
    /// [`StoreError::ImageVolumeAway`] before touching any file (as [`AnalysisStore::append_snapshot`]).
    pub fn append_rendition(
        &mut self,
        id: Uuid,
        image: Image,
        now_us: Us,
        deadline: std::time::Instant,
    ) -> Result<bool, StoreError> {
        // Past its time limit, the rendition is given up: nothing is stored.
        let late = || std::time::Instant::now() >= deadline;
        if late() {
            return Ok(false);
        }
        if image.width <= SNAPSHOT_WIDTH {
            return Err(StoreError::InvalidInput(
                "a rendition must be wider than the snapshot's own widths",
            ));
        }
        let Some((snapshot_id, camera)) = snapshot_row(&self.conn, id)? else {
            return Ok(false);
        };
        if let Some((width, height, path, offset, length)) =
            rendition_image(&self.conn, snapshot_id)?
        {
            let same = (width, height) == (i64::from(image.width), i64::from(image.height))
                && usize::try_from(length).is_ok_and(|n| n == image.bytes.len())
                && read_pack_slice(&self.image_root, &path, offset, length)?.as_deref()
                    == Some(image.bytes.as_slice());
            return if same {
                Ok(true)
            } else {
                Err(StoreError::SnapshotChanged(id))
            };
        }
        if self.writes_closed(&camera)? {
            return Ok(false);
        }
        let rel_path = snapshot_pack_rel_path(&camera, now_us)?;
        let abs_path = resolve_pack_path(&self.image_root, &rel_path)?;
        if self.pack_broken(&rel_path) {
            return Err(invalid_data(
                "pack rollback truncation failed; waiting for repair",
            ));
        }
        let existing = lookup_pack(&self.conn, &rel_path)?;
        if existing.is_some_and(|(_, sealed, _)| sealed) {
            return Err(StoreError::Sealed);
        }
        if !self.volume_for_writing()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let len_u64 = u64::try_from(image.bytes.len())
            .map_err(|_| StoreError::InvalidInput("image too large"))?;
        let len_i64 =
            i64::try_from(len_u64).map_err(|_| StoreError::InvalidInput("image too large"))?;
        #[cfg(test)]
        if existing.is_none()
            && let Some(seam) = self.seam.as_mut()
        {
            seam(crate::store::Seam::NewPack, &self.image_root);
        }
        let (file, created) = open_pack_for_append(
            &self.conn,
            &self.image_root,
            &rel_path,
            existing.map(|(_, _, bytes)| bytes),
        )?;
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Opened, &self.image_root);
        }
        if late() {
            return Ok(false);
        }
        let mut append = PackAppend::start(
            file,
            rel_path.clone(),
            self.broken_packs.clone(),
            #[cfg(test)]
            std::mem::take(&mut self.fail_truncate),
        )?;
        let offset_i64 = i64::try_from(append.start)
            .map_err(|_| StoreError::InvalidInput("pack offset overflow"))?;
        let new_end_i64 = append
            .start
            .checked_add(len_u64)
            .and_then(|end| i64::try_from(end).ok())
            .ok_or(StoreError::InvalidInput("pack size overflow"))?;
        append.file.write_all(&image.bytes)?;
        if created {
            self.sync_pack_parent_dir(&abs_path)?;
        }
        self.maybe_sync_packs(&abs_path, &append.file, true)?;
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Rows, &self.image_root);
        }

        // Under the write lock, everything again: a removal, a retention turn or another rendition committed since
        // the checks above wins, and the bytes written are cut back when `append` drops.
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if crate::remove::camera_closed(&tx, &camera)?
            || snapshot_row(&tx, id)?.is_none_or(|(still, _)| still != snapshot_id)
            || rendition_image(&tx, snapshot_id)?.is_some()
            || late()
        {
            return Ok(false);
        }
        let pack_id = store_pack(
            &tx,
            existing,
            ("snapshot", &camera, &rel_path),
            now_us,
            new_end_i64,
        )?;
        tx.prepare_cached(
            "INSERT INTO snapshot_images(snapshot, width, height, pack, offset, length)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            snapshot_id,
            i64::from(image.width),
            i64::from(image.height),
            pack_id,
            offset_i64,
            len_i64,
        ])?;
        held_pictures(&tx)?;
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::BeforeCommit, &self.image_root);
        }
        if late() {
            return Ok(false);
        }
        tx.commit()?;
        append.committed = true;
        Ok(true)
    }

    fn pack_broken(&self, rel_path: &str) -> bool {
        self.broken_packs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(rel_path)
    }

    /// Seals a preview pack once `now_us` is at least 60 s past the end of its UTC hour, so pictures
    /// still in the image queue from the hour's last seconds land, and a snapshot pack
    /// [`SNAPSHOT_SEAL_GRACE_US`] (15 minutes) past the end of its UTC day, so a motion incident's held
    /// snapshots land when it is published; fsyncs open packs. An append for a sealed period is refused
    /// with [`StoreError::Sealed`].
    ///
    /// Pack rows whose stored path fails path validation are skipped untouched so healthy packs
    /// still seal. If an open pack's file is missing on disk, its fsync is skipped (to be cleaned
    /// up by [`AnalysisStore::repair_packs`]).
    pub fn seal_due(&mut self, now_us: Us) -> Result<(), StoreError> {
        let open_packs: Vec<(i64, String, String, Us)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, kind, path, last_us FROM packs WHERE sealed = 0 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut resolved = Vec::with_capacity(open_packs.len());
        for (id, kind, path, last_us) in open_packs {
            let Some(abs_path) = try_resolve_pack_path(&self.image_root, &path)? else {
                continue;
            };
            let deadline = period_seal_deadline(&kind, last_us)?;
            resolved.push((id, abs_path, deadline));
        }

        let mut due_ids = Vec::new();
        #[cfg(feature = "test-fixtures")]
        crate::volume::write_stall();
        for (id, abs_path, deadline) in resolved {
            match OpenOptions::new().append(true).open(&abs_path) {
                Ok(file) => {
                    file.sync_all()?;
                    #[cfg(test)]
                    self.synced_packs.push(abs_path.clone());
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::Io(e)),
            }
            if now_us >= deadline {
                due_ids.push(id);
            }
        }

        if !due_ids.is_empty() {
            let tx = self.conn.transaction()?;
            {
                let mut stmt = tx.prepare("UPDATE packs SET sealed = 1 WHERE id = ?1")?;
                for id in due_ids {
                    stmt.execute([id])?;
                }
            }
            tx.commit()?;
        }

        self.dirty_packs.clear();
        self.last_pack_sync = Some(Instant::now());
        Ok(())
    }

    /// Runs startup pack checks: deletes index rows pointing past the end of their pack file,
    /// deletes pack rows whose file is missing along with their index rows, cuts each pack file to
    /// the end of its last stored picture and records that length (a tail past it is an append
    /// whose rows never committed; [`PackRepair::tail_bytes`]), and sweeps orphan pack files under
    /// `<image_root>/preview` and `<image_root>/snapshot`. The rows commit before the files are cut.
    ///
    /// The caller must run `repair_packs` at startup before serving reads: after a power cut a
    /// database row can name bytes that never reached disk until repair runs (until then, reads
    /// treat those rows as not stored).
    ///
    /// Only regular files matching the store's own pack path layout
    /// (`preview/<camera>/<YYYY-MM-DD>/<HH>.pack` and `snapshot/<camera>/<YYYY-MM-DD>.pack`) are
    /// removed by the sweep, along with directories left empty by that removal. Any other file or
    /// symlink inside those two trees (or a symlinked `preview`/`snapshot` root) is left alone
    /// and counted in [`PackRepair::ignored_entries`]; entries directly in `<image_root>` are
    /// never walked or touched.
    ///
    /// Pack rows whose stored path fails path validation (outside the image root, invalid name,
    /// or traversing a symlink beneath the image root) are skipped untouched and counted in
    /// [`PackRepair::bad_rows`] so repair continues for all other packs. When a snapshot pack file
    /// is missing, its `snapshot_images` and `snapshot_subjects` rows and `packs` row are removed
    /// while the parent `snapshots` row is left intact.
    ///
    /// Fails with [`StoreError::ImageVolumeAway`], changing nothing, while the image directory is not verified as the
    /// store's ([`AnalysisStore::check_image_volume`]): a file missing or short in it is then no evidence that the file
    /// is gone, and the sweep could remove files that belong to rows the volume holds. The marker is read again before
    /// the rows commit and before any file is cut or swept, so a volume that goes away after the check changes nothing.
    pub fn repair_packs(&mut self) -> Result<PackRepair, StoreError> {
        if !self.check_image_volume()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Checked, &self.image_root);
        }
        let pack_rows: Vec<(i64, String, i64)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, path, bytes FROM packs ORDER BY id ASC")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut report = PackRepair::default();
        let mut missing_ids = Vec::new();
        let mut existing = Vec::new();
        let mut known_paths = HashSet::new();
        let mut tails = Vec::new();

        for (id, rel_path, stored_bytes) in pack_rows {
            let Some(abs_path) = try_resolve_pack_path(&self.image_root, &rel_path)? else {
                report.bad_rows = report.bad_rows.saturating_add(1);
                continue;
            };
            match fs::metadata(&abs_path) {
                Ok(meta) => {
                    if !meta.is_file() {
                        return Err(invalid_data(format!(
                            "pack path is not a regular file: {rel_path}"
                        )));
                    }
                    let file_len_i64 = i64::try_from(meta.len())
                        .map_err(|_| invalid_data("pack file exceeds i64 length"))?;
                    known_paths.insert(rel_path);
                    existing.push((id, abs_path, file_len_i64, stored_bytes));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    missing_ids.push(id);
                }
                Err(e) => return Err(StoreError::Io(e)),
            }
        }

        #[cfg(test)]
        if let Some(seam) = self.seam.as_mut() {
            seam(crate::store::Seam::Commit, &self.image_root);
        }
        // What was found (a file missing or shorter than its rows) is evidence only while the directory is still the
        // store's: if the volume went away since the check, nothing is committed.
        // Read before the transaction opens, so a drive that does not answer holds no write lock that the
        // pictures' writer waits on; what follows until the commit touches the index only.
        if !crate::volume::still_present(&self.conn, &self.image_root)? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        {
            let tx = self.conn.transaction()?;
            {
                let mut del_previews_by_pack =
                    tx.prepare("DELETE FROM previews WHERE pack = ?1")?;
                let mut del_snap_imgs_by_pack =
                    tx.prepare("DELETE FROM snapshot_images WHERE pack = ?1")?;
                let mut del_subjects_by_pack =
                    tx.prepare("DELETE FROM snapshot_subjects WHERE pack = ?1")?;
                let mut del_pack = tx.prepare("DELETE FROM packs WHERE id = ?1")?;
                for id in missing_ids {
                    del_previews_by_pack.execute([id])?;
                    del_snap_imgs_by_pack.execute([id])?;
                    del_subjects_by_pack.execute([id])?;
                    del_pack.execute([id])?;
                    report.missing_files = report.missing_files.saturating_add(1);
                }
            }
            {
                let mut trim_previews = tx.prepare(
                    "DELETE FROM previews
                     WHERE pack = ?1
                       AND (offset < 0 OR length < 0 OR offset > ?2 OR length > ?2 - offset)",
                )?;
                let mut trim_snap_imgs = tx.prepare(
                    "DELETE FROM snapshot_images
                     WHERE pack = ?1
                       AND (offset < 0 OR length < 0 OR offset > ?2 OR length > ?2 - offset)",
                )?;
                let mut trim_subjects = tx.prepare(
                    "DELETE FROM snapshot_subjects
                     WHERE pack = ?1
                       AND (offset < 0 OR length < 0 OR offset > ?2 OR length > ?2 - offset)",
                )?;
                let mut last_end = tx.prepare(
                    "SELECT coalesce(max(e), 0) FROM (
                         SELECT offset + length AS e FROM previews WHERE pack = ?1
                         UNION ALL SELECT offset + length FROM snapshot_images WHERE pack = ?1
                         UNION ALL SELECT offset + length FROM snapshot_subjects WHERE pack = ?1)",
                )?;
                let mut update_bytes = tx.prepare("UPDATE packs SET bytes = ?1 WHERE id = ?2")?;
                for (id, abs_path, file_len_i64, stored_bytes) in existing {
                    if stored_bytes < 0 || file_len_i64 < stored_bytes {
                        let removed_p = trim_previews.execute(params![id, file_len_i64])?;
                        let removed_s = trim_snap_imgs.execute(params![id, file_len_i64])?;
                        let removed_c = trim_subjects.execute(params![id, file_len_i64])?;
                        report.rows_past_end = report
                            .rows_past_end
                            .saturating_add(removed_p as u64)
                            .saturating_add(removed_s as u64)
                            .saturating_add(removed_c as u64);
                    }
                    // The pack's committed length is the end of its last stored picture: what follows is an append
                    // whose rows never committed (a crash, or a failed transaction whose cut failed), cut here.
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
        // The tails and the sweep change files: only while the directory is still the store's.
        #[cfg(feature = "test-fixtures")]
        crate::volume::write_stall();
        if !crate::volume::still_present(&self.conn, &self.image_root)? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        // After the rows: a crash between leaves a tail past the recorded length, which the next append or repair cuts.
        // The marker is read again right before each cut and each orphan's unlink.
        let present = |conn: &rusqlite::Connection, root: &Path| -> Result<(), StoreError> {
            if crate::volume::still_present(conn, root)? {
                Ok(())
            } else {
                Err(StoreError::ImageVolumeAway(root.to_path_buf()))
            }
        };
        for (abs_path, end) in tails {
            present(&self.conn, &self.image_root)?;
            match OpenOptions::new().write(true).open(&abs_path) {
                Ok(file) => file.set_len(u64::try_from(end).unwrap_or(0))?,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::Io(e)),
            }
        }

        for kind_dir in ["preview", "snapshot"] {
            let sub = self.image_root.join(kind_dir);
            match fs::symlink_metadata(&sub) {
                Ok(meta) => {
                    let ft = meta.file_type();
                    if ft.is_symlink() || !ft.is_dir() {
                        report.ignored_entries = report.ignored_entries.saturating_add(1);
                    } else {
                        let _ = sweep_pack_tree(
                            &sub,
                            Some(kind_dir),
                            &known_paths,
                            &mut report.orphan_files,
                            &mut report.ignored_entries,
                            &|| present(&self.conn, &self.image_root),
                            &|rel, path| crate::later::is_being_added(&self.conn, rel, path),
                        )?;
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::Io(e)),
            }
        }

        self.broken_packs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        Ok(report)
    }

    fn sync_pack_parent_dir(&mut self, abs_path: &Path) -> Result<(), StoreError> {
        let Some(parent) = abs_path.parent() else {
            return Ok(());
        };
        crate::relocate::sync_dir(parent)?;
        #[cfg(test)]
        self.synced_dirs.push(parent.to_path_buf());
        Ok(())
    }

    /// Syncs the pack at `current_path` and every pack waiting for a sync once the 1 s interval has passed; inside it,
    /// `current_path` waits too, unless `now` (a snapshot's pack), which syncs it alone at once.
    fn maybe_sync_packs(
        &mut self,
        current_path: &Path,
        file: &File,
        now: bool,
    ) -> Result<(), StoreError> {
        let due = self
            .last_pack_sync
            .is_none_or(|t| t.elapsed() >= FSYNC_INTERVAL);
        if !due && !now {
            self.dirty_packs.insert(current_path.to_path_buf());
            return Ok(());
        }

        #[cfg(test)]
        if std::mem::take(&mut self.fail_sync) {
            return Err(StoreError::Io(io::Error::other("injected sync failure")));
        }
        file.sync_all()?;
        #[cfg(test)]
        {
            self.synced_packs.push(current_path.to_path_buf());
            self.trace.push("synced");
        }
        self.dirty_packs.remove(current_path);
        if !due {
            return Ok(());
        }

        let pending = std::mem::take(&mut self.dirty_packs);
        for path in pending {
            match OpenOptions::new().append(true).open(&path) {
                Ok(other) => {
                    other.sync_all()?;
                    #[cfg(test)]
                    self.synced_packs.push(path);
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::Io(e)),
            }
        }

        self.last_pack_sync = Some(Instant::now());
        Ok(())
    }
}

/// A stored picture's row: what it is, and where its bytes are.
pub(crate) struct StoredRow {
    camera: String,
    pub(crate) at_us: Us,
    media_type: String,
    width: u16,
    height: u16,
    pub(crate) offset: i64,
    pub(crate) length: i64,
    pub(crate) pack_path: String,
}

impl StoredRow {
    /// Reads the row of a query that selects the fields in their order.
    pub(crate) fn read(row: &Row<'_>) -> rusqlite::Result<StoredRow> {
        Ok(StoredRow {
            camera: row.get(0)?,
            at_us: row.get(1)?,
            media_type: row.get(2)?,
            width: read_u16(row, 3)?,
            height: read_u16(row, 4)?,
            offset: row.get(5)?,
            length: row.get(6)?,
            pack_path: row.get(7)?,
        })
    }

    pub(crate) fn with_bytes(self, bytes: Vec<u8>) -> StoredImage {
        StoredImage {
            camera: self.camera,
            at_us: self.at_us,
            width: self.width,
            height: self.height,
            media_type: self.media_type,
            bytes,
        }
    }
}

impl StoreReader {
    /// Nearest picture to `at_us` within `tolerance_us`, earlier on ties.
    ///
    /// The caller must run [`AnalysisStore::repair_packs`] at startup before serving reads: after
    /// a power cut a row can name bytes that never reached disk until then, which this method
    /// answers as `Ok(None)` (not stored).
    ///
    /// Returns `Ok(None)` when `tolerance_us` is negative, no preview falls within
    /// `[at_us - tolerance_us, at_us + tolerance_us]`, or the chosen row's pack file is missing,
    /// shorter than the row's byte range, or has a negative offset or length (without searching
    /// for another picture).
    pub fn preview_at(
        &self,
        camera: &str,
        at_us: Us,
        tolerance_us: Us,
    ) -> Result<Option<StoredImage>, StoreError> {
        if tolerance_us < 0 {
            return Ok(None);
        }
        let min_us = at_us.saturating_sub(tolerance_us);
        let max_us = at_us.saturating_add(tolerance_us);

        let nearest = |sql: &str, from: Us, to: Us| {
            let mut stmt = self.conn.prepare_cached(sql)?;
            stmt.query_row(params![camera, from, to], StoredRow::read)
                .optional()
        };
        let before = nearest(
            "SELECT p.camera, p.at_us, p.media_type, p.width, p.height, p.offset, p.length, pk.path
             FROM previews p
             JOIN packs pk ON pk.id = p.pack
             WHERE p.camera = ?1 AND p.at_us >= ?2 AND p.at_us <= ?3
             ORDER BY p.at_us DESC
             LIMIT 1",
            min_us,
            at_us,
        )?;
        let after = nearest(
            "SELECT p.camera, p.at_us, p.media_type, p.width, p.height, p.offset, p.length, pk.path
             FROM previews p
             JOIN packs pk ON pk.id = p.pack
             WHERE p.camera = ?1 AND p.at_us > ?2 AND p.at_us <= ?3
             ORDER BY p.at_us ASC
             LIMIT 1",
            at_us,
            max_us,
        )?;
        // The first of two as near is the earlier one.
        let chosen = [before, after].into_iter().flatten();
        self.read_image(chosen.min_by_key(|row| at_us.abs_diff(row.at_us)))
    }

    /// Stored preview timestamps for `camera` in the inclusive range `[start_us, end_us]`,
    /// ordered ascending and capped at `limit`.
    ///
    /// Returns an empty `Vec` when `limit == 0` or `end_us < start_us`.
    pub fn preview_times(
        &self,
        camera: &str,
        start_us: Us,
        end_us: Us,
        limit: u32,
    ) -> Result<Vec<Us>, StoreError> {
        if limit == 0 || end_us < start_us {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT at_us
             FROM previews
             WHERE camera = ?1 AND at_us >= ?2 AND at_us <= ?3
             ORDER BY at_us ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![camera, start_us, end_us, i64::from(limit)], |r| {
            r.get(0)
        })?;
        Ok(rows.collect::<Result<Vec<Us>, _>>()?)
    }

    /// The smallest stored width at or above `width`, or the largest; `None` for an unknown
    /// snapshot (or when the chosen rendition's pack file is missing, shorter than its byte range,
    /// or has a negative offset or length).
    ///
    /// The caller must run [`AnalysisStore::repair_packs`] at startup before serving reads: after
    /// a power cut a row can name bytes that never reached disk until then, which this method
    /// answers as `Ok(None)` (not stored).
    pub fn snapshot_image(
        &self,
        id: Uuid,
        width: Option<u16>,
    ) -> Result<Option<StoredImage>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.camera, s.at_us, s.media_type, si.width, si.height, si.offset, si.length, pk.path
             FROM snapshots s
             JOIN snapshot_images si ON si.snapshot = s.id
             JOIN packs pk ON pk.id = si.pack
             WHERE s.uuid = ?1
             ORDER BY si.width ASC",
        )?;
        let rows: Vec<StoredRow> = stmt
            .query_map([id.as_bytes().as_slice()], StoredRow::read)?
            .collect::<Result<Vec<_>, _>>()?;

        let chosen = width
            .and_then(|target| rows.iter().position(|r| r.width >= target))
            .unwrap_or(rows.len().saturating_sub(1));
        self.read_image(rows.into_iter().nth(chosen))
    }
}

impl StoreReader {
    /// The camera of the snapshot `id`, from the database alone; `None` for an unknown snapshot. The API authorizes a
    /// snapshot read with it before any picture is read.
    pub fn snapshot_camera(&self, id: Uuid) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT camera FROM snapshots WHERE uuid = ?1")?
            .query_row([id.as_bytes().as_slice()], |r| r.get(0))
            .optional()?)
    }

    /// The snapshot `id`'s camera, picture time and stored sizes, from the database alone; `None` for an unknown
    /// snapshot. What a main-stream rendition is made from and checked against.
    pub fn snapshot_source(&self, id: Uuid) -> Result<Option<SnapshotSource>, StoreError> {
        let row: Option<(i64, String, Us)> = self
            .conn
            .prepare_cached("SELECT id, camera, at_us FROM snapshots WHERE uuid = ?1")?
            .query_row([id.as_bytes().as_slice()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((snapshot, camera, at_us)) = row else {
            return Ok(None);
        };
        let sizes = self
            .conn
            .prepare_cached(
                "SELECT width, height FROM snapshot_images WHERE snapshot = ?1 ORDER BY width",
            )?
            .query_map([snapshot], |r| Ok((read_u16(r, 0)?, read_u16(r, 1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(SnapshotSource {
            camera,
            at_us,
            sizes,
        }))
    }

    /// The subject crop of a snapshot; `None` for an unknown snapshot, one stored without a crop
    /// (every snapshot before schema 2, and those of motion incidents), or when the crop's pack
    /// file is missing or shorter than its byte range, as [`StoreReader::snapshot_image`].
    pub fn snapshot_subject_image(&self, id: Uuid) -> Result<Option<StoredImage>, StoreError> {
        let row = self
            .conn
            .prepare_cached(
                "SELECT s.camera, s.at_us, s.media_type, c.width, c.height, c.offset, c.length, pk.path
                 FROM snapshots s
                 JOIN snapshot_subjects c ON c.snapshot = s.id
                 JOIN packs pk ON pk.id = c.pack
                 WHERE s.uuid = ?1",
            )?
            .query_row([id.as_bytes().as_slice()], StoredRow::read)
            .optional()?;
        self.read_image(row)
    }

    /// The part of a snapshot's picture its subject crop shows, as `[x, y, width, height]` in fractions of it (top-left
    /// origin); `None` for an unknown snapshot and one stored without a crop.
    pub fn snapshot_subject_region(&self, id: Uuid) -> Result<Option<[f64; 4]>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT c.x, c.y, c.w, c.h FROM snapshots s JOIN snapshot_subjects c ON c.snapshot = s.id
                 WHERE s.uuid = ?1",
            )?
            .query_row([id.as_bytes().as_slice()], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
            })
            .optional()?)
    }
}

impl StoreReader {
    /// The picture of a stored row, `None` without one or when its pack does not hold its bytes. A picture that cannot be read while the image
    /// directory does not hold the store's marker (its volume away, or not yet checked at start) fails with
    /// [`StoreError::ImageVolumeAway`] instead: the picture may well be there when the volume comes back, so the
    /// API answers `unavailable`, not "not stored".
    fn read_image(&self, row: Option<StoredRow>) -> Result<Option<StoredImage>, StoreError> {
        let Some(row) = row else {
            return Ok(None);
        };
        let read = read_pack_slice(&self.image_root, &row.pack_path, row.offset, row.length);
        if !matches!(read, Ok(Some(_)))
            && !crate::volume::still_present(&self.conn, &self.image_root)?
        {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        Ok(read?.map(|bytes| row.with_bytes(bytes)))
    }
}

/// A region with finite edges inside the picture and a positive size.
pub(crate) fn region_valid(r: Rect) -> bool {
    [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite())
        && r.x >= 0.0
        && r.y >= 0.0
        && r.w > 0.0
        && r.h > 0.0
        && r.x + r.w <= 1.0 + 1e-6
        && r.y + r.h <= 1.0 + 1e-6
}

/// The snapshot `id`'s row ID and camera; `None` when it is not stored.
fn snapshot_row(
    conn: &rusqlite::Connection,
    id: Uuid,
) -> Result<Option<(i64, String)>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT id, camera FROM snapshots WHERE uuid = ?1")?
        .query_row([id.as_bytes().as_slice()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// A stored picture's row: its width, height, pack path, offset and length.
type PictureRow = (i64, i64, String, i64, i64);

/// The snapshot row `snapshot`'s main-stream rendition (its one picture wider than [`SNAPSHOT_WIDTH`]), when it has
/// one: its width, height, pack path, offset and length.
fn rendition_image(
    conn: &rusqlite::Connection,
    snapshot: i64,
) -> Result<Option<PictureRow>, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT i.width, i.height, pk.path, i.offset, i.length
             FROM snapshot_images i JOIN packs pk ON pk.id = i.pack
             WHERE i.snapshot = ?1 AND i.width > ?2 ORDER BY i.width DESC LIMIT 1",
        )?
        .query_row(params![snapshot, i64::from(SNAPSHOT_WIDTH)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?)
}

/// Records that the store has held pictures, in the transaction that stores a picture's row.
pub(crate) fn held_pictures(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.prepare_cached("UPDATE store_identity SET held_pictures = 1 WHERE held_pictures = 0")?
        .execute([])?;
    Ok(())
}

pub(crate) fn try_resolve_pack_path(
    image_root: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, StoreError> {
    if !is_store_pack_rel_path(rel_path) {
        return Ok(None);
    }
    resolve_below(image_root, rel_path)
}

/// The file `rel_path`, whose form the caller has checked, names below `image_root`; `None` when a link lies on the way.
pub(crate) fn resolve_below(
    image_root: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, StoreError> {
    let mut cur = image_root.to_path_buf();
    for seg in rel_path.split('/') {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Ok(None);
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::Io(e)),
        }
    }
    Ok(Some(cur))
}

pub(crate) fn resolve_pack_path(image_root: &Path, rel_path: &str) -> Result<PathBuf, StoreError> {
    try_resolve_pack_path(image_root, rel_path)?
        .ok_or(StoreError::InvalidInput("invalid pack path"))
}

pub(crate) fn remove_empty_pack_parents(image_root: &Path, abs_path: &Path) {
    let stop = ["preview", "snapshot", "timed"].map(|kind| image_root.join(kind));
    let mut cur = abs_path.parent();
    while let Some(dir) = cur {
        if dir == image_root || stop.iter().any(|s| s == dir) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn validate_camera_segment(camera: &str) -> Result<(), StoreError> {
    if !is_valid_pack_camera(camera) {
        return Err(StoreError::InvalidInput("invalid camera name"));
    }
    Ok(())
}

fn preview_pack_rel_path(camera: &str, at_us: Us) -> Result<String, StoreError> {
    validate_camera_segment(camera)?;
    hour_pack_rel_path("preview", camera, at_us)
}

/// The path of `camera`'s pack in the folder `kind` for the UTC hour of `at_us`.
pub(crate) fn hour_pack_rel_path(
    kind: &str,
    camera: &str,
    at_us: Us,
) -> Result<String, StoreError> {
    let ts = Timestamp::from_microsecond(at_us)
        .map_err(|_| StoreError::InvalidInput("timestamp out of range"))?;
    let dt = Offset::UTC.to_datetime(ts);
    if dt.year() < 0 {
        return Err(StoreError::InvalidInput("timestamp out of range"));
    }
    Ok(format!(
        "{kind}/{camera}/{}/{:02}.pack",
        dt.date(),
        dt.hour()
    ))
}

pub(crate) fn snapshot_pack_rel_path(camera: &str, at_us: Us) -> Result<String, StoreError> {
    validate_camera_segment(camera)?;
    let ts = Timestamp::from_microsecond(at_us)
        .map_err(|_| StoreError::InvalidInput("timestamp out of range"))?;
    let dt = Offset::UTC.to_datetime(ts);
    if dt.year() < 0 {
        return Err(StoreError::InvalidInput("timestamp out of range"));
    }
    Ok(format!("snapshot/{camera}/{}.pack", dt.date()))
}

fn period_seal_deadline(kind: &str, at_us: Us) -> Result<Us, StoreError> {
    let (span, grace) = match kind {
        "preview" => (US_PER_HOUR, PREVIEW_SEAL_GRACE_US),
        "snapshot" => (US_PER_DAY, SNAPSHOT_SEAL_GRACE_US),
        _ => return Err(invalid_data(format!("unknown pack kind: {kind}"))),
    };
    let period_start = at_us.div_euclid(span).saturating_mul(span);
    Ok(period_start.saturating_add(span).saturating_add(grace))
}

/// An append to a pack file whose rows have not committed yet: dropped before [`PackAppend::committed`] is set (a
/// failed write, sync or transaction), it cuts the file back to the length it had at the start, its committed length,
/// so a failed append leaves no bytes behind. A file the append created is left empty, with no row, for the start-up
/// sweep to remove. If the cut itself fails, the pack is marked broken in `broken_packs` so no further append touches
/// it until [`AnalysisStore::repair_packs`] has dealt with it.
pub(crate) struct PackAppend {
    pub(crate) file: File,
    pub(crate) start: u64,
    pub(crate) committed: bool,
    rel_path: String,
    broken_packs: Arc<Mutex<HashSet<String>>>,
    #[cfg(test)]
    fail_truncate: bool,
}

impl PackAppend {
    pub(crate) fn start(
        mut file: File,
        rel_path: String,
        broken_packs: Arc<Mutex<HashSet<String>>>,
        #[cfg(test)] fail_truncate: bool,
    ) -> Result<PackAppend, StoreError> {
        let start = file.seek(SeekFrom::End(0))?;
        Ok(PackAppend {
            file,
            start,
            committed: false,
            rel_path,
            broken_packs,
            #[cfg(test)]
            fail_truncate,
        })
    }
}

impl Drop for PackAppend {
    fn drop(&mut self) {
        if !self.committed {
            #[cfg(test)]
            let fail = self.fail_truncate;
            #[cfg(not(test))]
            let fail = false;
            if fail || self.file.set_len(self.start).is_err() {
                self.broken_packs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(self.rel_path.clone());
            }
        }
    }
}

/// Opens a pack for an append at its committed length: an existing pack's file must hold at least `existing_bytes`,
/// and anything past them (an append whose rows never committed) is cut first. A new pack is created only while
/// `image_root` holds the store's marker, read at that moment, and only its folders below the root are made:
/// a root that has gone is never made again, so nothing lands on the disk underneath a volume
/// that went away.
fn open_pack_for_append(
    conn: &rusqlite::Connection,
    image_root: &Path,
    rel_path: &str,
    existing_bytes: Option<i64>,
) -> Result<(File, bool), StoreError> {
    #[cfg(feature = "test-fixtures")]
    crate::volume::write_stall();
    let abs_path = resolve_pack_path(image_root, rel_path)?;
    let present = || crate::volume::still_present(conn, image_root);
    open_pack_at(image_root, rel_path, &abs_path, existing_bytes, present)
}

/// [`open_pack_for_append`] of the file `abs_path` that `rel_path` names, where `present` reads the marker.
pub(crate) fn open_pack_at(
    image_root: &Path,
    rel_path: &str,
    abs_path: &Path,
    existing_bytes: Option<i64>,
    present: impl FnOnce() -> Result<bool, StoreError>,
) -> Result<(File, bool), StoreError> {
    if let Some(stored_bytes) = existing_bytes {
        let Ok(expected_len) = u64::try_from(stored_bytes) else {
            return Err(invalid_data("negative pack bytes"));
        };
        let file = match OpenOptions::new().append(true).open(abs_path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(invalid_data("pack file missing"));
            }
            Err(e) => return Err(StoreError::Io(e)),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() < expected_len {
            return Err(invalid_data("pack file shorter than recorded bytes"));
        }
        if meta.len() > expected_len {
            file.set_len(expected_len)?;
        }
        Ok((file, false))
    } else {
        if !present()? {
            return Err(StoreError::ImageVolumeAway(image_root.to_path_buf()));
        }
        create_below(image_root, Path::new(rel_path).parent())?;
        let existed = abs_path.exists();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(abs_path)?;
        if file.metadata()?.len() > 0 {
            return Err(invalid_data(
                "unindexed pack file has leftover bytes; waiting for repair",
            ));
        }
        Ok((file, !existed))
    }
}

/// Makes the folders of `rel` below `root`, one at a time, never `root` itself: a missing root fails with
/// [`StoreError::ImageVolumeAway`], and a folder that is there but is not a real directory (a link, a file) fails.
pub(crate) fn create_below(root: &Path, rel: Option<&Path>) -> Result<(), StoreError> {
    let mut path = root.to_path_buf();
    for part in rel.into_iter().flat_map(Path::components) {
        path.push(part);
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir()) {
                    return Err(invalid_data("a pack folder is not a directory"));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(StoreError::ImageVolumeAway(root.to_path_buf()));
            }
            Err(e) => return Err(StoreError::Io(e)),
        }
    }
    Ok(())
}

/// Records that the pack `(kind, camera, path)` holds a picture of `at_us` and ends at `bytes`: in the row it has
/// (`existing`, as [`lookup_pack`] found it) or a new one. Returns the row's ID.
fn store_pack(
    tx: &rusqlite::Transaction<'_>,
    existing: Option<(i64, bool, i64)>,
    (kind, camera, path): (&str, &str, &str),
    at_us: Us,
    bytes: i64,
) -> Result<i64, StoreError> {
    if let Some((id, _, _)) = existing {
        tx.prepare_cached(
            "UPDATE packs
             SET first_us = min(first_us, ?1),
                 last_us = max(last_us, ?1),
                 bytes = ?2
             WHERE id = ?3",
        )?
        .execute(params![at_us, bytes, id])?;
        return Ok(id);
    }
    Ok(tx
        .prepare_cached(
            "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, 0)
             RETURNING id",
        )?
        .query_row(params![kind, camera, path, at_us, bytes], |r| r.get(0))?)
}

fn lookup_pack(
    conn: &rusqlite::Connection,
    rel_path: &str,
) -> Result<Option<(i64, bool, i64)>, StoreError> {
    let row: Option<(i64, i64, i64)> = conn
        .prepare_cached("SELECT id, sealed, bytes FROM packs WHERE path = ?1")?
        .query_row([rel_path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(row.map(|(id, sealed, bytes)| (id, sealed != 0, bytes)))
}

fn read_pack_slice(
    image_root: &Path,
    rel_path: &str,
    offset: i64,
    length: i64,
) -> Result<Option<Vec<u8>>, StoreError> {
    read_slice(&resolve_pack_path(image_root, rel_path)?, offset, length)
}

/// The `length` bytes at `offset` of the pack `abs_path`; `None` when it does not hold them all.
pub(crate) fn read_slice(
    abs_path: &Path,
    offset: i64,
    length: i64,
) -> Result<Option<Vec<u8>>, StoreError> {
    let (Ok(offset_u64), Ok(length_u64)) = (u64::try_from(offset), u64::try_from(length)) else {
        return Ok(None);
    };
    let Some(end_u64) = offset_u64.checked_add(length_u64) else {
        return Ok(None);
    };
    let mut file = match File::open(abs_path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StoreError::Io(e)),
    };
    let file_len = file.metadata()?.len();
    if end_u64 > file_len {
        return Ok(None);
    }
    let Ok(len_usize) = usize::try_from(length_u64) else {
        return Ok(None);
    };
    file.seek(SeekFrom::Start(offset_u64))?;
    let mut buf = Vec::with_capacity(len_usize);
    file.take(length_u64).read_to_end(&mut buf)?;
    if buf.len() != len_usize {
        return Ok(None);
    }
    Ok(Some(buf))
}

pub(crate) fn is_valid_pack_camera(camera: &str) -> bool {
    (1..=64).contains(&camera.len())
        && camera
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

pub(crate) fn is_valid_utc_date(s: &str) -> bool {
    let [y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = *s.as_bytes() else {
        return false;
    };
    let digits = [y0, y1, y2, y3, m0, m1, d0, d1];
    if !digits.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let year = i16::from(y0 - b'0') * 1000
        + i16::from(y1 - b'0') * 100
        + i16::from(y2 - b'0') * 10
        + i16::from(y3 - b'0');
    let month = i8::try_from((m0 - b'0') * 10 + (m1 - b'0')).unwrap_or(0);
    let day = i8::try_from((d0 - b'0') * 10 + (d1 - b'0')).unwrap_or(0);
    Date::new(year, month, day).is_ok()
}

pub(crate) fn is_valid_hour_pack_name(s: &str) -> bool {
    let Some(hh) = s.strip_suffix(".pack") else {
        return false;
    };
    hh.len() == 2
        && hh.bytes().all(|b| b.is_ascii_digit())
        && hh.parse::<u8>().is_ok_and(|h| h < 24)
}

fn is_store_pack_rel_path(rel_path: &str) -> bool {
    let mut parts = rel_path.split('/');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("preview"), Some(camera), Some(date), Some(file), None) => {
            is_valid_pack_camera(camera) && is_valid_utc_date(date) && is_valid_hour_pack_name(file)
        }
        (Some("snapshot"), Some(camera), Some(file), None, None) => {
            is_valid_pack_camera(camera)
                && file.strip_suffix(".pack").is_some_and(is_valid_utc_date)
        }
        _ => false,
    }
}

fn sweep_pack_tree(
    dir: &Path,
    rel_prefix: Option<&str>,
    known_paths: &HashSet<String>,
    orphan_count: &mut u64,
    ignored_count: &mut u64,
    present: &dyn Fn() -> Result<(), StoreError>,
    being_added: &dyn Fn(&str, &Path) -> Result<bool, StoreError>,
) -> Result<bool, StoreError> {
    let mut removed_any = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let rel = rel_prefix
            .and_then(|prefix| name.to_str().map(|name_str| format!("{prefix}/{name_str}")));

        if file_type.is_symlink() {
            *ignored_count = ignored_count.saturating_add(1);
        } else if file_type.is_dir() {
            let child_removed = sweep_pack_tree(
                &path,
                rel.as_deref(),
                known_paths,
                orphan_count,
                ignored_count,
                present,
                being_added,
            )?;
            if child_removed {
                let _ = fs::remove_dir(&path);
                removed_any = true;
            }
        } else if file_type.is_file() {
            match rel.as_deref() {
                Some(r) if known_paths.contains(r) || being_added(r, &path)? => {}
                Some(r) if is_store_pack_rel_path(r) => {
                    present()?;
                    fs::remove_file(&path)?;
                    *orphan_count = orphan_count.saturating_add(1);
                    removed_any = true;
                }
                _ => {
                    *ignored_count = ignored_count.saturating_add(1);
                }
            }
        } else {
            *ignored_count = ignored_count.saturating_add(1);
        }
    }
    Ok(removed_any)
}

fn read_u16(row: &Row<'_>, idx: usize) -> rusqlite::Result<u16> {
    let val: i64 = row.get(idx)?;
    u16::try_from(val)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Integer, Box::new(e)))
}

pub(crate) fn invalid_data(msg: impl Into<String>) -> StoreError {
    StoreError::Io(io::Error::new(ErrorKind::InvalidData, msg.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use tempfile::TempDir;

    #[test]
    fn sync_covers_all_dirty_packs_and_creation_syncs_parent_dir() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();

        // Prime last_pack_sync so the next two appends fall inside the 1 s window.
        store.last_pack_sync = Some(Instant::now());

        let img = || Image {
            width: 320,
            height: 180,
            bytes: b"frame".to_vec(),
        };
        store
            .append_preview("cam1", 10_000_000, img(), "image/webp")
            .unwrap();
        store
            .append_preview("cam2", 20_000_000, img(), "image/webp")
            .unwrap();

        // Within the 1 s window neither pack file was fsynced yet, but both parent dirs were
        // synced once on pack creation.
        let p1 = root.join("preview/cam1/1970-01-01/00.pack");
        let p2 = root.join("preview/cam2/1970-01-01/00.pack");
        let p3 = root.join("preview/cam3/1970-01-01/00.pack");
        assert!(store.synced_packs.is_empty());
        assert_eq!(store.dirty_packs, BTreeSet::from([p1.clone(), p2.clone()]));
        assert_eq!(
            store.synced_dirs,
            vec![
                p1.parent().unwrap().to_path_buf(),
                p2.parent().unwrap().to_path_buf(),
            ]
        );

        // Advance past the 1 s interval and append a third camera: all three packs must be synced.
        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(2)) {
            store.last_pack_sync = Some(past);
        } else {
            std::thread::sleep(Duration::from_millis(1_050));
        }
        store
            .append_preview("cam3", 30_000_000, img(), "image/webp")
            .unwrap();

        let synced_set: BTreeSet<PathBuf> = store.synced_packs.iter().cloned().collect();
        assert_eq!(synced_set, BTreeSet::from([p1, p2, p3.clone()]));
        assert!(store.dirty_packs.is_empty());
        assert_eq!(store.synced_dirs.len(), 3);

        // Appending again to an existing pack does not re-sync its parent directory.
        store
            .append_preview("cam3", 40_000_000, img(), "image/webp")
            .unwrap();
        assert_eq!(store.synced_dirs.len(), 3);
    }

    /// A snapshot's pictures reach the disk before its row commits, whatever the interval, so a power cut never
    /// leaves a stored snapshot (named by its incident, and by the mirror's end a restart publishes before the pack
    /// check) with a picture the pack check then cuts. Previews keep the interval. The order is
    /// shown by the calls as they happened, not by the state after the append.
    #[test]
    fn a_snapshot_is_synced_before_its_row_commits() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&dir.path().join("analysis.sqlite"), &root).unwrap();
        let incident = open_incident(&mut store, "cam1");
        // Inside the 1 s window.
        store.last_pack_sync = Some(Instant::now());
        store
            .append_preview("cam1", 10_000_000, frame(), "image/webp")
            .unwrap();
        assert!(store.trace.is_empty());
        store
            .append_snapshot(new_snapshot(incident, "cam1"), vec![frame()])
            .unwrap();
        assert_eq!(store.trace, ["synced", "committed"]);
        let preview = root.join("preview/cam1/1970-01-01/00.pack");
        let snapshot = root.join("snapshot/cam1/1970-01-01.pack");
        assert_eq!(store.synced_packs, vec![snapshot]);
        assert_eq!(store.dirty_packs, BTreeSet::from([preview]));
    }

    /// A snapshot whose pack fails to sync is not stored: no row names it, and the pack is cut
    /// back to its committed length.
    #[test]
    fn a_failed_sync_stores_no_snapshot() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&dir.path().join("analysis.sqlite"), &root).unwrap();
        let incident = open_incident(&mut store, "cam1");
        store
            .append_snapshot(new_snapshot(incident, "cam1"), vec![frame()])
            .unwrap();
        let pack = root.join("snapshot/cam1/1970-01-01.pack");
        let committed = fs::metadata(&pack).unwrap().len();
        store.trace.clear();
        store.fail_sync = true;
        let failed = new_snapshot(incident, "cam1");
        let uuid = failed.uuid;
        let err = store
            .append_late_snapshot(failed, vec![frame()])
            .unwrap_err();
        assert!(matches!(err, StoreError::Io(_)), "{err:?}");
        assert!(store.trace.is_empty());
        let rows: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM snapshots WHERE uuid = ?1",
                [uuid.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
        let named: Option<Vec<u8>> = store
            .conn
            .query_row("SELECT snapshot_uuid FROM incidents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(named, None);
        assert_eq!(fs::metadata(&pack).unwrap().len(), committed);
    }

    /// A snapshot appended once the 1 s interval has passed also syncs the preview packs waiting
    /// for it, as it did before pack durability, besides its own pack.
    #[test]
    fn a_snapshot_after_the_interval_also_syncs_the_waiting_previews() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&dir.path().join("analysis.sqlite"), &root).unwrap();
        let incident = open_incident(&mut store, "cam1");
        store.last_pack_sync = Some(Instant::now());
        store
            .append_preview("cam1", 10_000_000, frame(), "image/webp")
            .unwrap();
        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(2)) {
            store.last_pack_sync = Some(past);
        } else {
            std::thread::sleep(Duration::from_millis(1_050));
        }
        store
            .append_snapshot(new_snapshot(incident, "cam1"), vec![frame()])
            .unwrap();
        let preview = root.join("preview/cam1/1970-01-01/00.pack");
        let snapshot = root.join("snapshot/cam1/1970-01-01.pack");
        let synced: BTreeSet<PathBuf> = store.synced_packs.iter().cloned().collect();
        assert_eq!(synced, BTreeSet::from([preview, snapshot]));
        assert!(store.dirty_packs.is_empty());
    }

    /// An event and its picture agree on what an animal was once it is over.
    #[test]
    fn an_animals_box_in_the_events_picture_gets_its_last_name() {
        let dir = TempDir::new().unwrap();
        let mut store = AnalysisStore::open(
            &dir.path().join("analysis.sqlite"),
            &dir.path().join("analysis"),
        )
        .unwrap();
        let incident = open_incident(&mut store, "cam1");
        let reader = store.reader().unwrap();
        let event = reader.incident(incident).unwrap().unwrap().row;
        let (animal, person) = (uuid::Uuid::from_u128(7), uuid::Uuid::from_u128(8));
        let track = |uuid, class, end_us: Option<i64>| {
            crate::WriteOp::Track(crate::TrackRow {
                uuid,
                run: event.run,
                camera: "cam1".into(),
                class,
                start_us: 0,
                last_us: 5,
                end_us,
                end_reason: end_us.map(|_| "lost".into()),
                confirmed_us: None,
                moved_us: None,
                counted_us: None,
                stationary_since_us: None,
                max_confidence: 1,
                samples: 0,
            })
        };
        let event = crate::IncidentRow {
            tracks: vec![animal, person],
            ..event
        };
        let boxes = |class: u16| {
            let one = |id: uuid::Uuid, class: u16| {
                format!(
                    r#"{{"track_id":"{id}","class":{class},"x":1,"y":2,"width":3,"height":4,"active":true}}"#
                )
            };
            format!("[{},{}]", one(animal, class), one(person, 1))
        };
        store
            .apply(vec![
                track(animal, 302, None),
                track(person, 1, None),
                crate::WriteOp::Incident(event),
            ])
            .unwrap();
        let picture = NewSnapshot {
            boxes_json: boxes(302),
            ..new_snapshot(incident, "cam1")
        };
        let id = picture.uuid;
        store.append_snapshot(picture, vec![frame()]).unwrap();
        store
            .apply(vec![track(animal, 3, Some(5)), track(person, 1, Some(5))])
            .unwrap();
        assert_eq!(reader.snapshot_boxes(id).unwrap(), Some(boxes(3)));
    }

    fn frame() -> Image {
        Image {
            width: 320,
            height: 180,
            bytes: b"frame".to_vec(),
        }
    }

    fn new_snapshot(incident: uuid::Uuid, camera: &str) -> NewSnapshot {
        NewSnapshot {
            uuid: uuid::Uuid::new_v4(),
            incident,
            camera: camera.into(),
            at_us: 10_000_000,
            media_type: "image/webp".into(),
            boxes_json: "[]".into(),
            subject: None,
        }
    }

    /// An open incident on `camera`, for a snapshot to belong to.
    fn open_incident(store: &mut AnalysisStore, camera: &str) -> uuid::Uuid {
        let run = store
            .live_run(crate::NewRun {
                kind: crate::RunKind::Live,
                model: "m".into(),
                model_sha256: "h".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let incident = uuid::Uuid::new_v4();
        store
            .apply(vec![crate::WriteOp::Incident(crate::IncidentRow {
                uuid: incident,
                run,
                camera: camera.into(),
                kind: "object".into(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 0,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap();
        incident
    }

    /// Retires `camera` on a connection of its own the moment `store`'s next picture append has written its bytes and
    /// is about to store its rows.
    fn retire_during_the_append(store: &mut AnalysisStore, db: &Path, camera: &'static str) {
        let (db, mut once) = (db.to_owned(), true);
        store.seam = Some(Box::new(move |seam, root: &Path| {
            if seam == crate::store::Seam::Rows && std::mem::take(&mut once) {
                let mut other = AnalysisStore::open(&db, root).unwrap();
                assert!(other.retire_camera(camera).unwrap());
            }
        }));
    }

    fn rows(store: &AnalysisStore, sql: &str) -> i64 {
        store.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// A preview append that passed the retirement check before another connection retired the
    /// camera stores no rows; its bytes are cut back, so the pack holds what its row says, and a new pack's file is
    /// left empty with no row (the startup sweep or the purge removes it).
    #[test]
    fn a_preview_append_racing_a_retirement_stores_no_rows() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let img = || Image {
            width: 320,
            height: 180,
            bytes: b"frame".to_vec(),
        };
        // An existing pack, and a new one for the next hour.
        store
            .append_preview("cam", 10_000_000, img(), "image/webp")
            .unwrap();
        retire_during_the_append(&mut store, &db, "cam");
        store
            .append_preview("cam", 20_000_000, img(), "image/webp")
            .unwrap();
        assert_eq!(rows(&store, "SELECT COUNT(*) FROM previews"), 1);
        assert_eq!(rows(&store, "SELECT bytes FROM packs"), 5);
        let pack = root.join("preview/cam/1970-01-01/00.pack");
        assert_eq!(fs::metadata(&pack).unwrap().len(), 5);

        let mut store = AnalysisStore::open(&db, &root).unwrap();
        store
            .conn
            .execute("DELETE FROM retired_cameras", [])
            .unwrap();
        retire_during_the_append(&mut store, &db, "cam");
        store
            .append_preview("cam", 3_610_000_000, img(), "image/webp")
            .unwrap();
        assert_eq!(rows(&store, "SELECT COUNT(*) FROM previews"), 1);
        assert_eq!(rows(&store, "SELECT COUNT(*) FROM packs"), 1);
        let new_pack = root.join("preview/cam/1970-01-01/01.pack");
        assert_eq!(fs::metadata(&new_pack).map(|m| m.len()).unwrap_or(0), 0);
    }

    /// The same for a snapshot append: no snapshot, image or pack row, and the bytes cut back.
    #[test]
    fn a_snapshot_append_racing_a_retirement_stores_no_rows() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let run = store
            .live_run(crate::NewRun {
                kind: crate::RunKind::Live,
                model: "fake@1".to_owned(),
                model_sha256: "0".repeat(64),
                compute: "ane".to_owned(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let incident = uuid::Uuid::new_v4();
        store
            .apply(vec![crate::WriteOp::Incident(crate::IncidentRow {
                uuid: incident,
                run,
                camera: "cam".to_owned(),
                kind: "motion".to_owned(),
                start_us: 10_000_000,
                end_us: Some(20_000_000),
                activity_start_us: 10_000_000,
                activity_end_us: 20_000_000,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("quiet".to_owned()),
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap();
        retire_during_the_append(&mut store, &db, "cam");
        store
            .append_snapshot(
                crate::NewSnapshot {
                    uuid: uuid::Uuid::new_v4(),
                    incident,
                    camera: "cam".to_owned(),
                    at_us: 15_000_000,
                    media_type: "image/webp".to_owned(),
                    boxes_json: "[]".to_owned(),
                    subject: None,
                },
                vec![Image {
                    width: 320,
                    height: 180,
                    bytes: b"snapshot".to_vec(),
                }],
            )
            .unwrap();
        for table in ["snapshots", "snapshot_images", "packs"] {
            assert_eq!(
                rows(&store, &format!("SELECT COUNT(*) FROM {table}")),
                0,
                "{table}"
            );
        }
        let pack = root.join("snapshot/cam/1970-01-01.pack");
        assert_eq!(fs::metadata(&pack).map(|m| m.len()).unwrap_or(0), 0);
    }

    /// A rendition whose snapshot is removed (here with its camera's retirement) between its checks and its rows
    /// stores no row, and its bytes are cut back.
    #[test]
    fn a_rendition_append_racing_a_removal_stores_no_rows() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let incident = open_incident(&mut store, "cam");
        let snapshot = new_snapshot(incident, "cam");
        let id = snapshot.uuid;
        store
            .append_snapshot(
                snapshot,
                vec![Image {
                    width: 640,
                    height: 360,
                    bytes: b"snapshot".to_vec(),
                }],
            )
            .unwrap();
        retire_during_the_append(&mut store, &db, "cam");
        let stored = store
            .append_rendition(
                id,
                Image {
                    width: 1920,
                    height: 1080,
                    bytes: b"rendition".to_vec(),
                },
                20_000_000,
                std::time::Instant::now() + std::time::Duration::from_secs(3_600),
            )
            .unwrap();
        assert!(!stored);
        assert_eq!(
            rows(
                &store,
                "SELECT COUNT(*) FROM snapshot_images WHERE width = 1920"
            ),
            0
        );
        let pack = root.join("snapshot/cam/1970-01-01.pack");
        assert_eq!(fs::metadata(&pack).unwrap().len(), 8);
        assert_eq!(rows(&store, "SELECT bytes FROM packs"), 8);
    }

    /// A rendition whose time limit passes while its bytes are written and synced (a slow drive)
    /// stores no row, checked under the write lock, and its bytes are cut back.
    #[test]
    fn a_rendition_whose_deadline_passes_during_its_append_stores_no_rows() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let incident = open_incident(&mut store, "cam");
        let snapshot = new_snapshot(incident, "cam");
        let id = snapshot.uuid;
        store
            .append_snapshot(
                snapshot,
                vec![Image {
                    width: 640,
                    height: 360,
                    bytes: b"snapshot".to_vec(),
                }],
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        let mut once = true;
        store.seam = Some(Box::new(move |seam, _: &Path| {
            if seam == crate::store::Seam::Rows && std::mem::take(&mut once) {
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }));
        let stored = store
            .append_rendition(
                id,
                Image {
                    width: 1920,
                    height: 1080,
                    bytes: b"rendition".to_vec(),
                },
                20_000_000,
                deadline,
            )
            .unwrap();
        assert!(!stored);
        assert_eq!(
            rows(
                &store,
                "SELECT COUNT(*) FROM snapshot_images WHERE width = 1920"
            ),
            0
        );
        let pack = root.join("snapshot/cam/1970-01-01.pack");
        assert_eq!(fs::metadata(&pack).unwrap().len(), 8);
        assert_eq!(rows(&store, "SELECT bytes FROM packs"), 8);
    }

    /// A rendition whose deadline passes while its pack file is being opened stops before writing
    /// any bytes or syncing.
    #[test]
    fn a_rendition_past_its_deadline_after_pack_open_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let incident = open_incident(&mut store, "cam");
        let snapshot = new_snapshot(incident, "cam");
        let id = snapshot.uuid;
        store
            .append_snapshot(
                snapshot,
                vec![Image {
                    width: 640,
                    height: 360,
                    bytes: b"snapshot".to_vec(),
                }],
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        // Inject a sync failure: if `write_all` + `maybe_sync_packs` still run after the late open, the call fails
        // with `StoreError::Io` instead of stopping cleanly with `Ok(false)`.
        store.fail_sync = true;
        let mut once = true;
        store.seam = Some(Box::new(move |seam, _: &Path| {
            if seam == crate::store::Seam::Opened && std::mem::take(&mut once) {
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }));
        let stored = store
            .append_rendition(
                id,
                Image {
                    width: 1920,
                    height: 1080,
                    bytes: b"rendition".to_vec(),
                },
                20_000_000,
                deadline,
            )
            .unwrap();
        assert!(!stored);
        let pack = root.join("snapshot/cam/1970-01-01.pack");
        assert_eq!(fs::metadata(&pack).unwrap().len(), 8);
    }

    /// A rendition whose deadline passes after its SQLite inserts and immediately before
    /// `tx.commit()` stores nothing and cuts its pack bytes back.
    #[test]
    fn a_rendition_past_its_deadline_just_before_commit_stores_nothing() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let incident = open_incident(&mut store, "cam");
        let snapshot = new_snapshot(incident, "cam");
        let id = snapshot.uuid;
        store
            .append_snapshot(
                snapshot,
                vec![Image {
                    width: 640,
                    height: 360,
                    bytes: b"snapshot".to_vec(),
                }],
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        let mut once = true;
        store.seam = Some(Box::new(move |seam, _: &Path| {
            if seam == crate::store::Seam::BeforeCommit && std::mem::take(&mut once) {
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }));
        let stored = store
            .append_rendition(
                id,
                Image {
                    width: 1920,
                    height: 1080,
                    bytes: b"rendition".to_vec(),
                },
                20_000_000,
                deadline,
            )
            .unwrap();
        assert!(!stored);
        assert_eq!(
            rows(
                &store,
                "SELECT COUNT(*) FROM snapshot_images WHERE width = 1920"
            ),
            0
        );
        let pack = root.join("snapshot/cam/1970-01-01.pack");
        assert_eq!(fs::metadata(&pack).unwrap().len(), 8);
        assert_eq!(rows(&store, "SELECT bytes FROM packs"), 8);
    }

    /// When rollback truncation fails on a new unindexed pack, no further append is accepted for
    /// that pack until `repair_packs` sweeps it, so the aborted bytes are never counted.
    #[test]
    fn a_failed_rollback_truncation_blocks_further_appends_until_repair_and_counts_no_aborted_bytes()
     {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        let incident = open_incident(&mut store, "cam");
        let snap_a = new_snapshot(incident, "cam");
        let snap_b = new_snapshot(incident, "cam");
        let (id_a, id_b) = (snap_a.uuid, snap_b.uuid);
        for snap in [snap_a, snap_b] {
            store
                .append_snapshot(
                    snap,
                    vec![Image {
                        width: 640,
                        height: 360,
                        bytes: b"snapshot".to_vec(),
                    }],
                )
                .unwrap();
        }
        // Day 2 is a brand-new pack with no row yet.
        let day2_us = 2 * US_PER_DAY + US_PER_HOUR;
        let day2_pack = root.join("snapshot/cam/1970-01-03.pack");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        store.fail_truncate = true;
        let mut once = true;
        store.seam = Some(Box::new(move |seam, _: &Path| {
            if seam == crate::store::Seam::Rows && std::mem::take(&mut once) {
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }));
        let stored = store
            .append_rendition(
                id_a,
                Image {
                    width: 1920,
                    height: 1080,
                    bytes: b"aborted-rendition".to_vec(),
                },
                day2_us,
                deadline,
            )
            .unwrap();
        assert!(!stored);
        // The rollback truncation failed, leaving the aborted bytes on disk with no pack row.
        assert_eq!(
            fs::metadata(&day2_pack).unwrap().len(),
            b"aborted-rendition".len() as u64
        );
        // Before repair, the next append to day 2's pack must be refused rather than counting the aborted bytes.
        let far = std::time::Instant::now() + std::time::Duration::from_secs(3_600);
        let refused = store.append_rendition(
            id_b,
            Image {
                width: 1920,
                height: 1080,
                bytes: b"fresh-rendition".to_vec(),
            },
            day2_us,
            far,
        );
        assert!(
            matches!(refused, Err(StoreError::Io(_))),
            "expected append to broken pack to be refused before repair, got {refused:?}"
        );
        // Repair sweeps the unindexed orphan file and clears the broken mark; then the next append succeeds and
        // counts only its own bytes.
        let report = store.repair_packs().unwrap();
        assert_eq!(report.orphan_files, 1);
        assert!(!day2_pack.exists());
        assert!(
            store
                .append_rendition(
                    id_b,
                    Image {
                        width: 1920,
                        height: 1080,
                        bytes: b"fresh-rendition".to_vec(),
                    },
                    day2_us,
                    far,
                )
                .unwrap()
        );
        let expected = b"fresh-rendition".len() as i64;
        assert_eq!(fs::metadata(&day2_pack).unwrap().len() as i64, expected);
        let recorded: i64 = store
            .conn
            .query_row(
                "SELECT bytes FROM packs WHERE path = 'snapshot/cam/1970-01-03.pack'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(recorded, expected);
        assert_eq!(
            store
                .reader()
                .unwrap()
                .snapshot_image(id_b, Some(1920))
                .unwrap()
                .unwrap()
                .bytes,
            b"fresh-rendition"
        );
    }
}
