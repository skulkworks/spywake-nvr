use crate::packs::is_valid_pack_camera;
use crate::{AnalysisStore, StoreError};
use rusqlite::Connection;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use uuid::Uuid;

/// The cameras no writer adds rows for: removed ([`AnalysisStore::remove_camera`]) or retired
/// ([`AnalysisStore::retire_camera`]), read on `conn` (in the writer's transaction where it matters).
pub(crate) fn closed_cameras(conn: &Connection) -> Result<HashSet<String>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT camera FROM removed_cameras UNION SELECT camera FROM retired_cameras",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Whether no writer adds rows for `camera` (removed or retired), read on `conn`: inside a write transaction, the
/// answer holds until it commits.
pub(crate) fn camera_closed(conn: &Connection, camera: &str) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM removed_cameras WHERE camera = ?1)
                 OR EXISTS(SELECT 1 FROM retired_cameras WHERE camera = ?1)",
        )?
        .query_row([camera], |r| r.get(0))?)
}

/// Counts of what [`AnalysisStore::remove_camera`] deleted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemovedCamera {
    /// Incidents deleted (their track, class and zone links and their snapshots cascade).
    pub incidents: u64,
    /// Tracks deleted (their zone rows and sample chunks cascade).
    pub tracks: u64,
    /// Snapshot rows deleted (their image rows cascade).
    pub snapshots: u64,
    /// Preview rows deleted.
    pub previews: u64,
    /// Pack rows deleted, preview and snapshot.
    pub packs: u64,
    /// `camera_settings` rows deleted.
    pub settings: u64,
    /// Of `preview/<camera>` and `snapshot/<camera>`, the directories unlinked.
    pub directories: u64,
}

impl AnalysisStore {
    /// Whether `camera` was removed ([`AnalysisStore::remove_camera`]): no writer adds rows for it again.
    pub fn is_removed(&self, camera: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM removed_cameras WHERE camera = ?1)")?
            .query_row([camera], |r| r.get(0))?)
    }

    /// Records `camera` as retired: deleted from the configuration while its footage is kept. Nothing is
    /// deleted: its rows and pictures stay, and retention trims them as any camera's, until its footage expires and
    /// [`AnalysisStore::remove_camera`] purges them. From the commit on, no writer, on this connection or on any other
    /// (a replay's, opened before or after), adds a row or a picture for it, exactly as for a removed camera. Returns
    /// whether the record is new; recording it again changes nothing.
    pub fn retire_camera(&mut self, camera: &str) -> Result<bool, StoreError> {
        Ok(self.conn.execute(
            "INSERT INTO retired_cameras(camera) VALUES (?1) ON CONFLICT(camera) DO NOTHING",
            [camera],
        )? == 1)
    }

    /// Whether `camera` was retired ([`AnalysisStore::retire_camera`]).
    pub fn is_retired(&self, camera: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM retired_cameras WHERE camera = ?1)")?
            .query_row([camera], |r| r.get(0))?)
    }

    /// Whether no writer adds rows for `camera`: it was removed or retired.
    pub(crate) fn writes_closed(&self, camera: &str) -> Result<bool, StoreError> {
        camera_closed(&self.conn, camera)
    }

    /// The removed cameras whose image directories are still to be unlinked: a removal committed its rows and then
    /// could not remove the files. [`AnalysisStore::remove_camera`] again finishes the job.
    pub fn removed_files_pending(&self) -> Result<Vec<String>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT camera FROM removed_cameras WHERE files_pending = 1 ORDER BY camera",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The cameras the store holds any data for (incidents, tracks, previews, packs, `camera_settings` rows or movement),
    /// sorted. Each table is walked by seeking from one camera to the next on its camera index, so the cost grows
    /// with the number of cameras, not of rows.
    pub fn cameras(&self) -> Result<Vec<String>, StoreError> {
        let mut found = BTreeSet::new();
        for table in [
            "incidents",
            "tracks",
            "previews",
            "camera_settings",
            "left_object_zones",
            "movement",
        ] {
            let mut next = self.conn.prepare(&format!(
                "SELECT MIN(camera) FROM {table} WHERE camera > ?1"
            ))?;
            let mut after = String::new();
            while let Some(camera) = next.query_row([&after], |r| r.get::<_, Option<String>>(0))? {
                found.insert(camera.clone());
                after = camera;
            }
        }
        let mut packs = self.conn.prepare("SELECT DISTINCT camera FROM packs")?;
        for camera in packs.query_map([], |r| r.get::<_, String>(0))? {
            found.insert(camera?);
        }
        Ok(found.into_iter().collect())
    }

    /// Deletes everything the store holds for a camera that left the configuration: its incidents, tracks,
    /// snapshots, previews, pack rows, record of movement and `camera_settings` rows in one transaction, committed; then unlinks its
    /// `preview/<camera>` and `snapshot/<camera>` directories under the image root. Rows go before files, as in
    /// [`AnalysisStore::retain`]: a crash between the two leaves pack files no row names, which the startup sweep
    /// ([`AnalysisStore::repair_packs`]) removes.
    ///
    /// Meant for a deleted camera after its analysis has stopped and its tracks and incidents are closed; any still
    /// open are deleted too, and the store forgets their open chunks. Runs are left alone: retention deletes an ended
    /// run once nothing references it. The directories are unlinked only when `camera` is a valid pack camera name
    /// (packs for any other name cannot exist) and neither they nor `preview` and `snapshot` are symlinks; one that
    /// is a symlink is left in place. Calling it again for the same camera deletes no rows; it unlinks the
    /// directories a failed earlier call left, which the record keeps pending until they are gone
    /// ([`AnalysisStore::removed_files_pending`]), so a retry finishes the job even when no rows remain. While the
    /// store is unverified (it has held pictures and its image directory is not verified as its own,
    /// [`AnalysisStore::check_image_volume`]), only the record of the removal is made: the rows stay with the files,
    /// as the evidence a returning volume is checked by, and the call fails with [`StoreError::ImageVolumeAway`] with
    /// the files pending; a retry once the directory is verified removes both.
    ///
    /// In the same transaction the camera is recorded as removed: from then on no writer, on this connection or on any
    /// other (a replay's, opened before or after), adds a row for it again. Its track, incident, zone, sample and
    /// settings writes are skipped, other cameras' writes in the same batch are kept, and a picture for it is dropped
    /// before any file is touched. A camera ID is never reused (the configuration refuses a retired ID).
    pub fn remove_camera(&mut self, camera: &str) -> Result<RemovedCamera, StoreError> {
        let mut report = RemovedCamera::default();
        let verified = self.check_image_volume()?;
        // Files are pending while the directory is away only when the store's rows show the camera has some there:
        // a camera that never stored a picture pins nothing.
        let has_files = is_valid_pack_camera(camera)
            && self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM packs WHERE camera = ?1)",
                [camera],
                |r| r.get::<_, bool>(0),
            )?;
        if !verified && self.held_pictures()? {
            // Recorded as removed, so no writer adds to it, with its files pending; nothing else changes yet.
            self.conn.execute(
                "INSERT INTO removed_cameras(camera, files_pending) VALUES (?1, ?2)
                 ON CONFLICT(camera) DO UPDATE SET files_pending = max(files_pending, excluded.files_pending)",
                rusqlite::params![camera, has_files],
            )?;
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let open: Vec<Uuid> = {
            let mut stmt = self
                .conn
                .prepare("SELECT uuid FROM tracks WHERE camera = ?1 AND end_us IS NULL")?;
            let rows = stmt.query_map([camera], |r| r.get::<_, Vec<u8>>(0))?;
            rows.filter_map(|r| r.map(|b| Uuid::from_slice(&b).ok()).transpose())
                .collect::<Result<_, _>>()?
        };
        // The image rows go only while the directory is still the store's: read again right
        // before the transaction opens, so a drive that does not answer holds no write lock that the pictures' writer
        // waits on; what follows until the commit touches the index only. Otherwise nothing is deleted, and the
        // removal is recorded with its files pending, as while the directory was not verified.
        if verified && !crate::volume::still_present(&self.conn, &self.image_root)? {
            self.conn.execute(
                "INSERT INTO removed_cameras(camera, files_pending) VALUES (?1, ?2)
                 ON CONFLICT(camera) DO UPDATE SET files_pending = max(files_pending, excluded.files_pending)",
                rusqlite::params![camera, has_files],
            )?;
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        {
            let tx = self.conn.transaction()?;
            let count =
                |sql: &str| -> Result<u64, StoreError> { Ok(tx.execute(sql, [camera])? as u64) };
            // Snapshot images name their pack, so snapshots go before packs; incident links name tracks, so
            // incidents go before tracks.
            report.snapshots = count(
                "DELETE FROM snapshots WHERE incident IN (SELECT id FROM incidents WHERE camera = ?1)",
            )?;
            report.incidents = count("DELETE FROM incidents WHERE camera = ?1")?;
            report.tracks = count("DELETE FROM tracks WHERE camera = ?1")?;
            report.previews = count(
                "DELETE FROM previews WHERE camera = ?1
                    OR pack IN (SELECT id FROM packs WHERE camera = ?1)",
            )?;
            report.packs = count("DELETE FROM packs WHERE camera = ?1")?;
            report.settings = count("DELETE FROM camera_settings WHERE camera = ?1")?;
            let _ = count("DELETE FROM left_object_zones WHERE camera = ?1")?;
            let _ = count("DELETE FROM movement WHERE camera = ?1")?;
            // The files go after the commit; until they have, the record says so. While the directory is not
            // verified (a store that never held pictures, its directory away) only the store's own rows count as
            // files, or a cleanup already pending: a camera with no packs pins nothing.
            tx.execute(
                "INSERT INTO removed_cameras(camera, files_pending) VALUES (?1, ?2)
                 ON CONFLICT(camera) DO UPDATE SET files_pending = max(files_pending, excluded.files_pending)",
                rusqlite::params![camera, is_valid_pack_camera(camera) && (verified || has_files)],
            )?;
            tx.commit()?;
        }
        for uuid in open {
            self.forget_open_track(&uuid);
        }
        if is_valid_pack_camera(camera) {
            // A directory missing from an image directory that is not the store's is out of sight, not gone.
            if !verified {
                return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
            }
            for kind in ["preview", "snapshot"] {
                // Read again right before each directory is deleted.
                if !crate::volume::still_present(&self.conn, &self.image_root)? {
                    return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
                }
                if remove_camera_dir(&self.image_root, kind, camera)? {
                    report.directories = report.directories.saturating_add(1);
                }
            }
            for folder in found_later_folders(&self.image_root, camera)? {
                if !crate::volume::still_present(&self.conn, &self.image_root)? {
                    return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
                }
                if remove_camera_dir(&self.image_root, "snapshot", &folder)? {
                    report.directories = report.directories.saturating_add(1);
                }
            }
            #[cfg(test)]
            if let Some(seam) = self.seam.as_mut() {
                seam(crate::store::Seam::Commit, &self.image_root);
            }
            // A directory not found is gone only while the directory is still the store's.
            if !crate::volume::still_present(&self.conn, &self.image_root)? {
                return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
            }
            self.conn.execute(
                "UPDATE removed_cameras SET files_pending = 0 WHERE camera = ?1",
                [camera],
            )?;
        }
        Ok(report)
    }
}

/// The folders of the pictures of `camera`'s events that were found later ([`crate::later`]).
fn found_later_folders(image_root: &Path, camera: &str) -> Result<Vec<String>, StoreError> {
    let entries = match fs::read_dir(image_root.join("snapshot")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(StoreError::Io(e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let name = name
            .to_str()
            .filter(|n| crate::later::is_folder_of(n, camera));
        found.extend(name.map(str::to_owned));
    }
    Ok(found)
}

/// Unlinks `<image_root>/<kind>/<camera>` with everything in it; `false` when it does not exist or when it or
/// `<image_root>/<kind>` is not a real directory.
fn remove_camera_dir(image_root: &Path, kind: &str, camera: &str) -> Result<bool, StoreError> {
    #[cfg(feature = "test-fixtures")]
    crate::volume::write_stall();
    let parent = image_root.join(kind);
    let dir = parent.join(camera);
    for path in [&parent, &dir] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(StoreError::Io(e)),
        }
    }
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(StoreError::Io(e)),
    }
}

/// What removing a camera would delete from the analysis store, from its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameraFigures {
    /// Incidents of both kinds.
    pub incidents: u64,
    /// Start of the oldest incident, or `None` with none.
    pub first_us: Option<i64>,
    /// Start of the newest incident, or `None` with none.
    pub last_us: Option<i64>,
    /// Bytes of the camera's preview and snapshot packs, from their rows.
    pub picture_bytes: u64,
}

impl crate::StoreReader {
    /// What [`AnalysisStore::remove_camera`] would delete for `camera`, read now.
    pub fn camera_figures(&self, camera: &str) -> Result<CameraFigures, StoreError> {
        let (incidents, first_us, last_us) = self.conn.query_row(
            "SELECT count(*), min(start_us), max(start_us) FROM incidents WHERE camera = ?1",
            [camera],
            |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let picture_bytes = self.conn.query_row(
            "SELECT coalesce(sum(bytes), 0) FROM packs WHERE camera = ?1",
            [camera],
            |r| r.get::<_, i64>(0),
        )?;
        Ok(CameraFigures {
            incidents: u64::try_from(incidents).unwrap_or(0),
            first_us,
            last_us,
            picture_bytes: u64::try_from(picture_bytes).unwrap_or(0),
        })
    }

    /// Bytes of every preview and snapshot pack, from their rows: the stills and event pictures the store keeps.
    pub fn picture_bytes(&self) -> Result<u64, StoreError> {
        let bytes = self
            .conn
            .query_row("SELECT coalesce(sum(bytes), 0) FROM packs", [], |r| {
                r.get::<_, i64>(0)
            })?;
        Ok(u64::try_from(bytes).unwrap_or(0))
    }

    /// Where the purge of a removed camera stands: `None` before the sweep has removed it,
    /// `Some(true)` while its image directories are still to be unlinked, `Some(false)` when it is done.
    pub fn purge_state(&self, camera: &str) -> Result<Option<bool>, StoreError> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT files_pending FROM removed_cameras WHERE camera = ?1",
                [camera],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|pending| pending != 0))
    }
}
