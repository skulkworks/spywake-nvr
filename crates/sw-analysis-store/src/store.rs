use crate::{
    ImageRoot, IncidentRow, NewRun, Published, Recovered, RunId, RunKind, RunRow, SampleRow,
    StoreError, TrackRow, WriteOp, decode_chunk, encode_chunk,
};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
    types::Type,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_geom::{Rect, Us};
use uuid::Uuid;

const SCHEMA_VERSION: i64 = 11;
/// Schema 1; a new database starts here and is brought up to date by [`MIGRATIONS`].
const SCHEMA_SQL: &str = include_str!("schema.sql");
/// The statements that bring a database from the version before each to that version, in order: one entry per
/// version, each run in its own transaction with the version update (only by [`AnalysisStore::open`]); a new
/// database runs them all in the transaction that creates it. An entry that adds a column names it (table, column):
/// `ALTER TABLE ... ADD COLUMN` has no `IF NOT EXISTS`, so it is skipped where the column is already there, and every
/// entry stays safe to run again over its own result ([`migrate`]).
const MIGRATIONS: [Migration; 10] = [
    Migration {
        to: 2,
        sql: include_str!("schema-2.sql"),
        adds: None,
    },
    Migration {
        to: 3,
        sql: include_str!("schema-3.sql"),
        adds: None,
    },
    Migration {
        to: 4,
        sql: include_str!("schema-4.sql"),
        adds: None,
    },
    Migration {
        to: 5,
        sql: include_str!("schema-5.sql"),
        adds: Some(("incidents", "detector_ran")),
    },
    Migration {
        to: 6,
        sql: include_str!("schema-6.sql"),
        adds: None,
    },
    Migration {
        to: 7,
        sql: include_str!("schema-7.sql"),
        adds: Some(("runs", "options")),
    },
    Migration {
        to: 8,
        sql: include_str!("schema-8.sql"),
        adds: None,
    },
    Migration {
        to: 9,
        sql: include_str!("schema-9.sql"),
        adds: Some(("incidents", "camera_kind")),
    },
    Migration {
        to: 10,
        sql: include_str!("schema-10.sql"),
        adds: None,
    },
    Migration {
        to: 11,
        sql: include_str!("schema-11.sql"),
        adds: Some(("tracks", "counted_us")),
    },
];

/// One entry of [`MIGRATIONS`].
struct Migration {
    /// The version the statements bring the database to.
    to: i64,
    sql: &'static str,
    /// The (table, column) the statements add, when they add a column.
    adds: Option<(&'static str, &'static str)>,
}
const MAX_CHUNK_SAMPLES: usize = 256;
const MAX_CHUNK_SPAN_US: Us = 300_000_000;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const SERVER_RESTART_REASON: &str = "server_restart";

#[derive(Clone, Debug)]
struct OpenChunk {
    start_us: Us,
    samples: Vec<SampleRow>,
    dirty: bool,
}

#[derive(Clone, Debug)]
struct OpenTrack {
    id: i64,
    /// Its camera, so a write for a camera removed meanwhile is skipped ([`AnalysisStore::remove_camera`]).
    camera: String,
    open_chunk: Option<OpenChunk>,
    last_closed_start_us: Option<Us>,
    last_sample_us: Option<Us>,
}

enum TrackDelta {
    Present(OpenTrack),
    Removed,
}

/// Where a test's hook ([`AnalysisStore::seam`]) is called, with the image root.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Seam {
    /// Repair has checked the directory and is about to read the packs' lengths.
    Checked,
    /// A marker's provisional copy is written and synced, before the evidence is read again and it is renamed into
    /// place.
    Marked,
    /// Repair or a removed camera's cleanup is about to read the marker again and commit what it found.
    Commit,
    /// A picture append has written its bytes and is about to store its rows.
    Rows,
    /// A move has copied a pack into the new image directory (here the root given is the new one).
    Copied,
    /// A picture append is about to create a new pack.
    NewPack,
    /// A picture append has opened its pack file and is about to write its bytes.
    Opened,
    /// A picture append has inserted its rows and is immediately before `tx.commit()`.
    BeforeCommit,
    /// A move's cleanup has deleted an old pack (here the root given is the old one).
    Removed,
}

/// A test's hook into the image directory's checks ([`Seam`]).
#[cfg(test)]
pub(crate) type EvidenceSeam = Box<dyn FnMut(Seam, &Path) + Send>;

/// Writer connection to `analysis.sqlite` together with open-chunk state for active tracks.
pub struct AnalysisStore {
    pub(crate) conn: Connection,
    pub(crate) path: PathBuf,
    pub(crate) image_root: PathBuf,
    /// For an image directory that is a storage location's, the file that stamps it as the location: the store never
    /// creates such a directory, and marks one only while the stamp is there. `None` for the application data
    /// directory's folder, which the store creates when it is missing.
    pub(crate) location_stamp: Option<crate::volume::LocationStamp>,
    pub(crate) last_pack_sync: Option<Instant>,
    pub(crate) dirty_packs: BTreeSet<PathBuf>,
    /// Pack relative paths whose rollback truncation failed: refused for further appends until
    /// [`AnalysisStore::repair_packs`] deals with them.
    pub(crate) broken_packs: Arc<Mutex<HashSet<String>>>,
    #[cfg(test)]
    pub(crate) synced_packs: Vec<PathBuf>,
    #[cfg(test)]
    pub(crate) synced_dirs: Vec<PathBuf>,
    /// What a picture append did, in order (`"synced"` for a pack synced, `"committed"` for a snapshot's rows
    /// committed), for tests of the order.
    #[cfg(test)]
    pub(crate) trace: Vec<&'static str>,
    /// A test's injected failure of the next pack sync.
    #[cfg(test)]
    pub(crate) fail_sync: bool,
    /// A test's injected failure of the next rollback truncation.
    #[cfg(test)]
    pub(crate) fail_truncate: bool,
    /// The highest pack id when the store was opened: only a pack from before is evidence that an unmarked image
    /// directory is the store's ([`AnalysisStore::check_image_volume`]).
    pub(crate) packs_at_open: i64,
    /// A test's hook, called at each [`Seam`] with the image root.
    #[cfg(test)]
    pub(crate) seam: Option<EvidenceSeam>,
    open_tracks: HashMap<Uuid, OpenTrack>,
}

impl AnalysisStore {
    /// Opens or creates the analysis store at `path`, bringing an older database up to date.
    ///
    /// Only the process that owns the data directory calls this: the server at start, under `service.lock`, or an
    /// offline command that holds that lock while it opens the store. Every other opener uses
    /// [`AnalysisStore::open_current`], so a running server never finds its store upgraded underneath it.
    ///
    /// `image_root` is the directory pack files live under; every reader carries it.
    /// A database at an older schema version is brought up to date in one transaction per version ([`MIGRATIONS`];
    /// schema 2 adds `snapshot_subjects`; schema 3 adds retention's and camera removal's tables; schema 4 adds
    /// `retired_cameras`; schema 5 adds `incidents.detector_ran`, null on every older row; schema 6 gives a stored
    /// sample's flags byte bit 1, still, clear on every older sample, with no rewrite; schema 7 adds `runs.options`;
    /// schema 8 adds `incident_left_objects` and `left_object_zones`; schema 9 adds `incidents.camera_kind` and
    /// `incidents.topic`; schema 10 adds the index `incidents_length`; schema 11 adds `tracks.counted_us`, null on every
    /// older row, and `restarts`). The tables of search ([`crate::search`]), look again and the record of movement are made at any open where they are missing and
    /// have no version. Fails with
    /// [`StoreError::TooNew`] if the existing database has a
    /// `meta.schema_version` greater than this binary's, or with [`StoreError::Io`] (`InvalidData`) if
    /// `meta.schema_version` is below `1`, before setting pragmas or modifying the database file. If an open track's
    /// last chunk fails to decode on startup, it is treated as closed and left untouched (using its `end_us` column as
    /// the track's last sample time) so opening and recovery can still proceed.
    pub fn open(path: &Path, image_root: &Path) -> Result<AnalysisStore, StoreError> {
        let root = ImageRoot::data(image_root);
        Self::open_with(path, &root, true, true)
    }

    /// Opens or creates the analysis store at `path` like [`AnalysisStore::open`], with its pictures at `images`, and
    /// touches nothing in the image directory while it opens: a slow or absent volume does not hold up the open.
    /// The directory is looked at by the first check ([`AnalysisStore::check_image_volume`], run by
    /// [`AnalysisStore::repair_packs`]) or the first picture, which mark it as at open when it may be marked.
    pub fn open_images(path: &Path, images: &ImageRoot) -> Result<AnalysisStore, StoreError> {
        Self::open_with(path, images, true, false)
    }

    /// Opens or creates the analysis store at `path` like [`AnalysisStore::open`], but never upgrades an existing
    /// database: one at an older schema version fails with [`StoreError::TooOld`] before anything is written to it.
    /// An existing database is read first through a read-only connection, so a refused one is left byte for byte as
    /// it was, its write-ahead log included, and the version is read again inside each
    /// migration's transaction, so a database another opener initialized at an older version meanwhile is refused too.
    /// Creating a brand-new database, straight at the current version, is the one write it
    /// makes without the service lock.
    pub fn open_current(path: &Path, image_root: &Path) -> Result<AnalysisStore, StoreError> {
        let root = ImageRoot::data(image_root);
        Self::open_with(path, &root, false, true)
    }

    /// [`AnalysisStore::open_current`] with its pictures at `images`, touching nothing in the image directory while it
    /// opens, as [`AnalysisStore::open_images`].
    pub fn open_current_images(
        path: &Path,
        images: &ImageRoot,
    ) -> Result<AnalysisStore, StoreError> {
        Self::open_with(path, images, false, false)
    }

    fn open_with(
        path: &Path,
        images: &ImageRoot,
        upgrade: bool,
        mark: bool,
    ) -> Result<AnalysisStore, StoreError> {
        // An existing database is read through a read-only connection first: closing a
        // read-write connection can checkpoint the write-ahead log into the database and remove it, which a refusal
        // must not do.
        if std::fs::metadata(path).is_ok() {
            let probe = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            probe.busy_timeout(BUSY_TIMEOUT)?;
            if let Some(version) = stored_version(&probe)? {
                check_version(version, upgrade)?;
            }
        }

        let mut conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.set_prepared_statement_cache_capacity(64);
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;

        // The schema is made and upgraded under the write lock, taken before anything is inspected:
        // two opens of the same store at once take turns, and the second finds the first's work done. Every step
        // reads the version again inside its transaction and is idempotent. A new database is made at the current
        // version in one transaction; an existing one, perhaps initialized by another opener since the probe, is
        // checked again, and upgraded only by an opener that may.
        {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            match stored_version(&tx)? {
                None => {
                    tx.execute_batch(SCHEMA_SQL)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO meta(singleton, schema_version) VALUES (1, 1)",
                        [],
                    )?;
                    for Migration { to, sql, adds } in MIGRATIONS {
                        migrate(&tx, sql, adds)?;
                        tx.execute(
                            "UPDATE meta SET schema_version = ?1 WHERE singleton = 1",
                            [to],
                        )?;
                    }
                    tx.execute_batch(crate::search::SEARCH_SQL)?;
                    tx.execute_batch(crate::later::LATER_SQL)?;
                    tx.execute_batch(crate::movement::MOVEMENT_SQL)?;
                }
                Some(version) => check_version(version, true)?,
            }
            tx.commit()?;
        }
        for Migration { to, sql, adds } in MIGRATIONS {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let version = stored_version(&tx)?.unwrap_or(1);
            if version < to {
                if !upgrade {
                    return Err(StoreError::TooOld(version));
                }
                migrate(&tx, sql, adds)?;
                tx.execute(
                    "UPDATE meta SET schema_version = ?1 WHERE singleton = 1",
                    [to],
                )?;
            }
            tx.commit()?;
        }
        debug_assert_eq!(stored_version(&conn)?, Some(SCHEMA_VERSION));
        // Additions that need no version (search.sql, later.sql, movement.sql): an older server goes on with the store as it did.
        if upgrade {
            conn.execute_batch(crate::search::SEARCH_SQL)?;
            conn.execute_batch(crate::later::LATER_SQL)?;
            conn.execute_batch(crate::movement::MOVEMENT_SQL)?;
        }

        let open_tracks = load_open_tracks(&conn)?;
        let packs_at_open =
            conn.query_row("SELECT coalesce(max(id), 0) FROM packs", [], |r| r.get(0))?;

        let mut store = AnalysisStore {
            conn,
            path: path.to_path_buf(),
            image_root: images.dir.clone(),
            location_stamp: images.stamp.clone(),
            last_pack_sync: None,
            dirty_packs: BTreeSet::new(),
            broken_packs: Arc::new(Mutex::new(HashSet::new())),
            #[cfg(test)]
            synced_packs: Vec::new(),
            #[cfg(test)]
            synced_dirs: Vec::new(),
            #[cfg(test)]
            trace: Vec::new(),
            #[cfg(test)]
            fail_sync: false,
            #[cfg(test)]
            fail_truncate: false,
            packs_at_open,
            #[cfg(test)]
            seam: None,
            open_tracks,
        };
        if mark {
            store.mark_at_open()?;
        }
        Ok(store)
    }

    /// Sets how long this store's connection waits for a lock held by another connection before a write fails
    /// with `SQLITE_BUSY` (5 s from [`AnalysisStore::open`]). Readers made by [`AnalysisStore::reader`] keep 5 s.
    pub fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        self.conn.busy_timeout(timeout)?;
        Ok(())
    }

    /// Drops the open-chunk state of a track whose row was deleted ([`AnalysisStore::remove_camera`]).
    pub(crate) fn forget_open_track(&mut self, uuid: &Uuid) {
        self.open_tracks.remove(uuid);
    }

    /// Opens a read-only connection carrying the store's `image_root`.
    pub fn reader(&self) -> Result<StoreReader, StoreError> {
        StoreReader::open(&self.path, &self.image_root)
    }

    /// Closes every open track at `last_us` and every open incident at
    /// `activity_end_us + post_roll(camera)` (saturating on `i64` overflow), with reason
    /// `"server_restart"`, and returns the closed rows (for the mirror) in ascending database id
    /// order. Each incident it closes names the newest snapshot stored for it that still has a
    /// picture (an image rendition; by time, then row), or none: a crash can leave its row naming
    /// an older one.
    ///
    /// A negative post-roll is the caller's to avoid; the store does not check it.
    pub fn recover(&mut self, post_roll_us: &dyn Fn(&str) -> Us) -> Result<Recovered, StoreError> {
        self.recover_published(post_roll_us, &HashMap::new())
    }

    /// The non-camera incidents open in the store, with their camera, in ascending database id
    /// order: for analysis start-up recovery before [`AnalysisStore::recover_published`]. Camera
    /// incidents belong to the camera events manager and are recovered separately by
    /// [`AnalysisStore::recover_camera_incidents`].
    pub fn open_incidents(&self) -> Result<Vec<(Uuid, String)>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT uuid, camera FROM incidents WHERE end_us IS NULL AND kind != 'camera' ORDER BY id ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut open = Vec::new();
        while let Some(row) = rows.next()? {
            open.push((read_uuid(row, 0)?, row.get(1)?));
        }
        Ok(open)
    }

    /// As [`AnalysisStore::recover`], never contradicting what `published` says clients were already told: an
    /// incident whose end is published closes as that end says, with its snapshot when the store holds it with a
    /// picture (else the newest that has one), its activity end and its end; one whose entry
    /// is still active keeps at least the activity end it published, and ends that plus the post-roll.
    pub fn recover_published(
        &mut self,
        post_roll_us: &dyn Fn(&str) -> Us,
        published: &HashMap<Uuid, Published>,
    ) -> Result<Recovered, StoreError> {
        let tx = self.conn.transaction()?;

        let mut tracks = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, uuid, run, camera, class, start_us, last_us,
                        confirmed_us, moved_us, stationary_since_us, max_confidence, samples, counted_us
                 FROM tracks
                 WHERE end_us IS NULL
                 ORDER BY id ASC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let last_us: Us = row.get(6)?;
                let track = TrackRow {
                    uuid: read_uuid(row, 1)?,
                    run: RunId(row.get(2)?),
                    camera: row.get(3)?,
                    class: read_u16(row, 4)?,
                    start_us: row.get(5)?,
                    last_us,
                    end_us: Some(last_us),
                    end_reason: Some(SERVER_RESTART_REASON.to_owned()),
                    confirmed_us: row.get(7)?,
                    moved_us: row.get(8)?,
                    counted_us: row.get(12)?,
                    stationary_since_us: row.get(9)?,
                    max_confidence: read_u16(row, 10)?,
                    samples: read_u32(row, 11)?,
                };
                tracks.push((id, track));
            }
        }
        {
            let mut update =
                tx.prepare("UPDATE tracks SET end_us = last_us, end_reason = ?1 WHERE id = ?2")?;
            for &(id, _) in &tracks {
                update.execute(params![SERVER_RESTART_REASON, id])?;
            }
        }

        let mut incidents = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT i.id, i.uuid, i.run, i.camera, i.kind, i.start_us, i.activity_start_us,
                        i.activity_end_us, i.snapshot_uuid, i.motion_peak, i.motion_grid,
                        i.detector_ran, lo.x, lo.y, lo.w, lo.h, lo.with_person,
                        i.camera_kind, i.topic
                 FROM incidents i
                 LEFT JOIN incident_left_objects lo ON lo.incident = i.id
                 WHERE i.end_us IS NULL AND i.kind != 'camera'
                 ORDER BY i.id ASC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let camera: String = row.get(3)?;
                let kind: String = row.get(4)?;
                let start_us: Us = row.get(5)?;
                let activity_end_us: Us = row.get(7)?;
                let end_us = activity_end_us.saturating_add(post_roll_us(&camera));
                let snapshot = read_opt_uuid(row, 8)?;
                let motion_peak: Option<f64> = row.get(9)?;
                let region = match (
                    row.get::<_, Option<f64>>(12)?,
                    row.get::<_, Option<f64>>(13)?,
                    row.get::<_, Option<f64>>(14)?,
                    row.get::<_, Option<f64>>(15)?,
                ) {
                    (Some(x), Some(y), Some(w), Some(h)) => {
                        Rect::new(x as f32, y as f32, w as f32, h as f32).ok()
                    }
                    _ => None,
                };
                let with_person: Option<bool> = row.get(16)?;
                let incident = IncidentRow {
                    uuid: read_uuid(row, 1)?,
                    run: RunId(row.get(2)?),
                    camera,
                    kind,
                    start_us,
                    end_us: Some(end_us),
                    activity_start_us: row.get(6)?,
                    activity_end_us,
                    snapshot,
                    motion_peak: motion_peak.map(|v| v as f32),
                    motion_grid: row.get(10)?,
                    detector_ran: row.get(11)?,
                    camera_kind: row.get(17)?,
                    topic: row.get(18)?,
                    end_reason: Some(SERVER_RESTART_REASON.to_owned()),
                    tracks: Vec::new(),
                    classes: Vec::new(),
                    zones: Vec::new(),
                    region,
                    with_person,
                };
                incidents.push((id, incident));
            }
        }
        {
            // The row names the newest snapshot the store holds for the incident with a picture left:
            // a crash can leave it naming an older one, since a snapshot is stored before the incident write
            // that names it, and a pack check can have removed every picture of a snapshot cut short before packs were
            // made durable.
            let mut newest = tx.prepare(
                "SELECT s.uuid FROM snapshots s
                 WHERE s.incident = ?1
                   AND EXISTS (SELECT 1 FROM snapshot_images i WHERE i.snapshot = s.id)
                 ORDER BY s.at_us DESC, s.id DESC LIMIT 1",
            )?;
            let mut held = tx.prepare(
                "SELECT 1 FROM snapshots s
                 WHERE s.incident = ?1 AND s.uuid = ?2
                   AND EXISTS (SELECT 1 FROM snapshot_images i WHERE i.snapshot = s.id)",
            )?;
            let mut update = tx.prepare(
                "UPDATE incidents
                 SET end_us = ?1, end_reason = ?2, activity_end_us = ?3, snapshot_uuid = ?4
                 WHERE id = ?5",
            )?;
            let mut track_stmt = tx.prepare(
                "SELECT t.uuid
                 FROM incident_tracks it
                 JOIN tracks t ON t.id = it.track
                 WHERE it.incident = ?1
                 ORDER BY t.id ASC",
            )?;
            let mut class_stmt = tx.prepare(
                "SELECT class, parent
                 FROM incident_classes
                 WHERE incident = ?1
                 ORDER BY class ASC",
            )?;
            let mut zone_stmt = tx.prepare(
                "SELECT zone
                 FROM incident_zones
                 WHERE incident = ?1
                 ORDER BY zone ASC",
            )?;

            for (id, incident) in &mut incidents {
                let newest_of = |stmt: &mut rusqlite::Statement<'_>| {
                    stmt.query_row([*id], |row| read_uuid(row, 0)).optional()
                };
                incident.snapshot = match published.get(&incident.uuid) {
                    Some(Published::Ended {
                        snapshot,
                        activity_end_us,
                        end_us,
                    }) => {
                        incident.activity_end_us = *activity_end_us;
                        incident.end_us = Some(*end_us);
                        match snapshot {
                            Some(s) if held.exists(params![*id, s.as_bytes().as_slice()])? => {
                                Some(*s)
                            }
                            Some(_) => newest_of(&mut newest)?,
                            None => None,
                        }
                    }
                    Some(Published::Active { activity_end_us }) => {
                        if *activity_end_us > incident.activity_end_us {
                            incident.activity_end_us = *activity_end_us;
                            incident.end_us = Some(
                                activity_end_us.saturating_add(post_roll_us(&incident.camera)),
                            );
                        }
                        newest_of(&mut newest)?
                    }
                    None => newest_of(&mut newest)?,
                };
                update.execute(params![
                    incident.end_us,
                    SERVER_RESTART_REASON,
                    incident.activity_end_us,
                    incident
                        .snapshot
                        .map(|u| *u.as_bytes())
                        .as_ref()
                        .map(|b| b.as_slice()),
                    *id
                ])?;
                let mut t_rows = track_stmt.query([*id])?;
                while let Some(r) = t_rows.next()? {
                    incident.tracks.push(read_uuid(r, 0)?);
                }
                let mut c_rows = class_stmt.query([*id])?;
                while let Some(r) = c_rows.next()? {
                    incident.classes.push((read_u16(r, 0)?, read_u16(r, 1)?));
                }
                let mut z_rows = zone_stmt.query([*id])?;
                while let Some(r) = z_rows.next()? {
                    incident.zones.push(r.get(0)?);
                }
            }
        }

        tx.commit()?;
        self.open_tracks.clear();

        Ok(Recovered {
            tracks: tracks.into_iter().map(|(_, t)| t).collect(),
            incidents: incidents.into_iter().map(|(_, i)| i).collect(),
        })
    }

    /// Writes one `camera`-kind incident row with strict retirement enforcement:
    ///
    /// - A removed camera is always refused with an error.
    /// - A retired camera may close (update) an existing open row, while any attempt to insert a
    ///   new row for a retired camera is refused with [`StoreError::InvalidInput`] (never silent
    ///   success).
    pub fn write_camera_incident(&mut self, incident: &IncidentRow) -> Result<(), StoreError> {
        if incident.kind != "camera" {
            return Err(StoreError::InvalidInput("expected camera incident"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let is_removed: bool = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM removed_cameras WHERE camera = ?1)")?
            .query_row([&incident.camera], |r| r.get(0))?;
        if is_removed {
            return Err(StoreError::InvalidInput("removed camera"));
        }
        let is_retired: bool = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM retired_cameras WHERE camera = ?1)")?
            .query_row([&incident.camera], |r| r.get(0))?;
        if is_retired {
            let existing: Option<Option<Us>> = tx
                .prepare_cached(
                    "SELECT end_us FROM incidents WHERE uuid = ?1 AND camera = ?2 AND kind = 'camera'",
                )?
                .query_row(
                    params![incident.uuid.as_bytes().as_slice(), &incident.camera],
                    |r| r.get(0),
                )
                .optional()?;
            match existing {
                Some(None) if incident.end_us.is_some() => {
                    upsert_incident(&tx, incident)?;
                    tx.commit()?;
                    return Ok(());
                }
                Some(Some(_)) if incident.end_us.is_some() => {
                    tx.commit()?;
                    return Ok(());
                }
                _ => {
                    return Err(StoreError::InvalidInput("retired camera"));
                }
            }
        }
        upsert_incident(&tx, incident)?;
        tx.commit()?;
        Ok(())
    }

    /// Closes every open `camera`-kind incident left open from a previous server run at
    /// `activity_end_us` with reason `"server_restart"`, and returns the closed rows in ascending
    /// database id order. Called once at server start by the camera events manager before any
    /// camera events task opens a new incident.
    pub fn recover_camera_incidents(&mut self) -> Result<Vec<IncidentRow>, StoreError> {
        let tx = self.conn.transaction()?;
        let mut incidents = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, uuid, run, camera, kind, start_us, activity_start_us, activity_end_us,
                        snapshot_uuid, motion_peak, motion_grid, detector_ran, camera_kind, topic
                 FROM incidents
                 WHERE end_us IS NULL AND kind = 'camera'
                 ORDER BY id ASC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let activity_end_us: Us = row.get(7)?;
                let motion_peak: Option<f64> = row.get(9)?;
                let incident = IncidentRow {
                    uuid: read_uuid(row, 1)?,
                    run: RunId(row.get(2)?),
                    camera: row.get(3)?,
                    kind: row.get(4)?,
                    start_us: row.get(5)?,
                    end_us: Some(activity_end_us),
                    activity_start_us: row.get(6)?,
                    activity_end_us,
                    snapshot: read_opt_uuid(row, 8)?,
                    motion_peak: motion_peak.map(|v| v as f32),
                    motion_grid: row.get(10)?,
                    detector_ran: row.get(11)?,
                    camera_kind: row.get(12)?,
                    topic: row.get(13)?,
                    end_reason: Some(SERVER_RESTART_REASON.to_owned()),
                    tracks: Vec::new(),
                    classes: Vec::new(),
                    zones: Vec::new(),
                    region: None,
                    with_person: None,
                };
                incidents.push((id, incident));
            }
        }
        {
            let mut update = tx.prepare(
                "UPDATE incidents
                 SET end_us = activity_end_us, end_reason = ?1
                 WHERE id = ?2",
            )?;
            for &(id, _) in &incidents {
                update.execute(params![SERVER_RESTART_REASON, id])?;
            }
        }
        tx.commit()?;
        Ok(incidents.into_iter().map(|(_, i)| i).collect())
    }

    /// Returns the currently open live run without starting or ending any run, or `None` when no
    /// live run is open yet.
    pub fn current_live_run(&self) -> Result<Option<RunRow>, StoreError> {
        let current = self
            .conn
            .query_row(
                "SELECT id, uuid, kind, model, model_sha256, compute, label, started_us, ended_us
                 FROM runs
                 WHERE kind = 'live' AND ended_us IS NULL
                 ORDER BY id DESC
                 LIMIT 1",
                [],
                read_run_row,
            )
            .optional()?;
        Ok(current)
    }

    /// The current live run when its model hash equals `run.model_sha256`; otherwise ends it at
    /// `run.started_us` and starts a new one.
    ///
    /// Forces the stored and returned `run.kind` to [`RunKind::Live`].
    pub fn live_run(&mut self, mut run: NewRun) -> Result<RunRow, StoreError> {
        let tx = self.conn.transaction()?;
        let current = tx
            .query_row(
                "SELECT id, uuid, kind, model, model_sha256, compute, label, started_us, ended_us
                 FROM runs
                 WHERE kind = 'live' AND ended_us IS NULL
                 ORDER BY id DESC
                 LIMIT 1",
                [],
                read_run_row,
            )
            .optional()?;
        if let Some(existing) = current
            && existing.run.model_sha256 == run.model_sha256
        {
            tx.commit()?;
            return Ok(existing);
        }

        tx.execute(
            "UPDATE runs SET ended_us = ?1 WHERE kind = 'live' AND ended_us IS NULL",
            [run.started_us],
        )?;
        run.kind = RunKind::Live;
        let created = insert_run(&tx, run, None)?;
        tx.commit()?;
        Ok(created)
    }

    /// Starts a new replay run without modifying any existing live or replay runs.
    ///
    /// Forces the stored and returned `run.kind` to [`RunKind::Replay`].
    pub fn start_replay(&mut self, run: NewRun) -> Result<RunRow, StoreError> {
        self.start_replay_with_options(run, None)
    }

    /// Starts a new replay run with `options` stored on the run's row.
    ///
    /// Forces the stored and returned `run.kind` to [`RunKind::Replay`].
    pub fn start_replay_with_options(
        &mut self,
        mut run: NewRun,
        options: Option<&str>,
    ) -> Result<RunRow, StoreError> {
        let tx = self.conn.transaction()?;
        run.kind = RunKind::Replay;
        let created = insert_run(&tx, run, options)?;
        tx.commit()?;
        Ok(created)
    }

    /// Updates the stored `options` JSON on `run`.
    pub fn set_run_options(&mut self, run: RunId, options: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE runs SET options = ?1 WHERE id = ?2",
            params![options, run.0],
        )?;
        Ok(())
    }

    /// Marks `run` as ended at `at_us`.
    ///
    /// An unknown `run` id changes nothing and returns `Ok(())`. Calling `end_run` on an already
    /// ended run overwrites its `ended_us`.
    pub fn end_run(&mut self, run: RunId, at_us: Us) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE runs SET ended_us = ?1 WHERE id = ?2",
            params![at_us, run.0],
        )?;
        Ok(())
    }

    /// Updates `options` and marks `run` as ended at `at_us` atomically in one statement.
    pub fn end_run_with_options(
        &mut self,
        run: RunId,
        at_us: Us,
        options: &str,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE runs SET options = ?1, ended_us = ?2 WHERE id = ?3",
            params![options, at_us, run.0],
        )?;
        Ok(())
    }

    /// Applies `ops` in order inside one atomic SQLite transaction.
    ///
    /// The order of ops in a batch matters: a track's first `Track` op must come before its
    /// `Samples`, and its ending `Track` op after its last `Samples`. One failing op fails and
    /// rolls back the whole batch (leaving in-memory open-chunk state unchanged), and retrying the
    /// same batch fails again.
    ///
    /// Duplicate entries in `IncidentRow::tracks` or `IncidentRow::zones` are deduplicated;
    /// repeated classes in `IncidentRow::classes` are stored once and when a class is given twice
    /// with different parents the last parent wins. A `Samples` operation with non-monotonic
    /// timestamps or whose new chunk would share `start_us` with a previously closed chunk fails
    /// with [`StoreError::BadChunk`].
    pub fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        // The write lock first, so the removed and retired cameras read below are the ones in force when this batch
        // commits.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = crate::remove::closed_cameras(&tx)?;
        let mut dropped: HashSet<Uuid> = HashSet::new();
        let mut staged: HashMap<Uuid, TrackDelta> = HashMap::new();

        for op in ops {
            if !removed.is_empty()
                && removed_op(&tx, &op, &removed, &self.open_tracks, &staged, &mut dropped)?
            {
                continue;
            }
            match op {
                WriteOp::Track(track) => {
                    if track.end_us.is_some() {
                        let _track_id = upsert_track(&tx, &track)?;
                        if let Some(TrackDelta::Present(ot)) = staged.get_mut(&track.uuid)
                            && let Some(ref mut chunk) = ot.open_chunk
                            && chunk.dirty
                        {
                            flush_chunk(&tx, ot.id, chunk)?;
                            chunk.dirty = false;
                        }
                        staged.insert(track.uuid, TrackDelta::Removed);
                    } else if let Some(ot) =
                        get_open_track_mut(&mut staged, &self.open_tracks, track.uuid)
                    {
                        ot.id = upsert_track(&tx, &track)?;
                    } else {
                        let existing_end: Option<Option<Us>> = tx
                            .prepare_cached("SELECT end_us FROM tracks WHERE uuid = ?1")?
                            .query_row([track.uuid.as_bytes().as_slice()], |r| r.get(0))
                            .optional()?;
                        if matches!(existing_end, Some(Some(_))) {
                            return Err(StoreError::UnknownTrack(track.uuid));
                        }
                        let track_id = upsert_track(&tx, &track)?;
                        staged.insert(
                            track.uuid,
                            TrackDelta::Present(OpenTrack {
                                id: track_id,
                                camera: track.camera.clone(),
                                open_chunk: None,
                                last_closed_start_us: None,
                                last_sample_us: None,
                            }),
                        );
                    }
                }
                WriteOp::TrackZone {
                    track,
                    zone,
                    entered_us,
                } => {
                    let track_id = lookup_track_id(&tx, track)?;
                    tx.prepare_cached(
                        "INSERT INTO track_zones(track, zone, entered_us)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(track, zone) DO UPDATE SET
                             entered_us = min(track_zones.entered_us, excluded.entered_us)",
                    )?
                    .execute(params![track_id, zone, entered_us])?;
                }
                WriteOp::Samples { track, samples } => {
                    let ot = get_open_track_mut(&mut staged, &self.open_tracks, track)
                        .ok_or(StoreError::UnknownTrack(track))?;
                    let added = i64::try_from(samples.len()).map_err(|_| StoreError::BadChunk)?;
                    for sample in samples {
                        // Sample times strictly increase within a track: an equal time is refused too.
                        if ot.last_sample_us.is_some_and(|prev| sample.at_us <= prev) {
                            return Err(StoreError::BadChunk);
                        }
                        if let Some(ref mut chunk) = ot.open_chunk {
                            let span = sample
                                .at_us
                                .checked_sub(chunk.start_us)
                                .ok_or(StoreError::BadChunk)?;
                            if chunk.samples.len() < MAX_CHUNK_SAMPLES && span <= MAX_CHUNK_SPAN_US
                            {
                                chunk.samples.push(sample);
                                chunk.dirty = true;
                                ot.last_sample_us = Some(sample.at_us);
                                if chunk.samples.len() == MAX_CHUNK_SAMPLES {
                                    flush_chunk(&tx, ot.id, chunk)?;
                                    ot.last_closed_start_us = Some(chunk.start_us);
                                    ot.open_chunk = None;
                                }
                                continue;
                            }
                            if chunk.dirty {
                                flush_chunk(&tx, ot.id, chunk)?;
                            }
                            ot.last_closed_start_us = Some(chunk.start_us);
                            ot.open_chunk = None;
                        }

                        if ot.last_closed_start_us == Some(sample.at_us) {
                            return Err(StoreError::BadChunk);
                        }
                        ot.open_chunk = Some(OpenChunk {
                            start_us: sample.at_us,
                            samples: vec![sample],
                            dirty: true,
                        });
                        ot.last_sample_us = Some(sample.at_us);
                    }
                    if added > 0 {
                        tx.prepare_cached(
                            "UPDATE tracks SET samples = samples + ?1 WHERE id = ?2",
                        )?
                        .execute(params![added, ot.id])?;
                    }
                }
                WriteOp::Incident(incident) => {
                    upsert_incident(&tx, &incident)?;
                }
                WriteOp::CameraSettings {
                    camera,
                    run,
                    from_us,
                    settings,
                } => {
                    let digest = sha256_hex(settings.as_bytes());
                    tx.prepare_cached(
                        "INSERT INTO camera_settings(camera, run, from_us, settings, sha256)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(camera, run, from_us) DO UPDATE SET
                             settings = excluded.settings,
                             sha256 = excluded.sha256",
                    )?
                    .execute(params![camera, run.0, from_us, settings, digest])?;
                }
                WriteOp::Movement {
                    camera,
                    at_us,
                    squares,
                } => crate::movement::add(&tx, &camera, at_us, &squares)?,
                WriteOp::LeftZoneStates { camera, states } => {
                    tx.prepare_cached("DELETE FROM left_object_zones WHERE camera = ?1")?
                        .execute([&camera])?;
                    let mut stmt = tx.prepare_cached(
                        "INSERT INTO left_object_zones(camera, zone, config_hash, updated_us, state)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )?;
                    for s in states {
                        stmt.execute(params![
                            &camera,
                            &s.zone,
                            s.config_hash.as_slice(),
                            s.updated_us,
                            s.state.as_slice(),
                        ])?;
                    }
                }
            }
        }

        for delta in staged.values_mut() {
            if let TrackDelta::Present(ot) = delta
                && let Some(ref mut chunk) = ot.open_chunk
                && chunk.dirty
            {
                flush_chunk(&tx, ot.id, chunk)?;
                chunk.dirty = false;
            }
        }

        tx.commit()?;

        for (uuid, delta) in staged {
            match delta {
                TrackDelta::Present(ot) => {
                    self.open_tracks.insert(uuid, ot);
                }
                TrackDelta::Removed => {
                    self.open_tracks.remove(&uuid);
                }
            }
        }
        for uuid in dropped {
            self.open_tracks.remove(&uuid);
        }

        Ok(())
    }
}

/// A read connection and the image root; the queries are added on it.
pub struct StoreReader {
    #[allow(dead_code)]
    pub(crate) conn: Connection,
    #[allow(dead_code)]
    pub(crate) image_root: PathBuf,
}

impl StoreReader {
    /// Opens a read-only connection to the existing store at `path`, its pictures under `image_root`: a reader needs
    /// no writer of its own, so the API's reads follow the image directory the configuration names.
    pub fn open(path: &Path, image_root: &Path) -> Result<StoreReader, StoreError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.set_prepared_statement_cache_capacity(64);
        Ok(StoreReader {
            conn,
            image_root: image_root.to_path_buf(),
        })
    }
}

impl AnalysisStore {
    /// Whether the store holds pictures now (a pack row, or a removed camera's files still to delete).
    pub fn holds_pictures(&self) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM packs)
                 OR EXISTS(SELECT 1 FROM removed_cameras WHERE files_pending != 0)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Reads persisted left-object watched-zone states for `camera`.
    pub fn left_zone_states(
        &self,
        camera: &str,
    ) -> Result<Vec<crate::LeftZoneStateRow>, StoreError> {
        read_left_zone_states(&self.conn, camera)
    }
}

impl StoreReader {
    /// Reads persisted left-object watched-zone states for `camera`.
    pub fn left_zone_states(
        &self,
        camera: &str,
    ) -> Result<Vec<crate::LeftZoneStateRow>, StoreError> {
        read_left_zone_states(&self.conn, camera)
    }
}

fn read_left_zone_states(
    conn: &Connection,
    camera: &str,
) -> Result<Vec<crate::LeftZoneStateRow>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT zone, config_hash, updated_us, state
         FROM left_object_zones
         WHERE camera = ?1
         ORDER BY zone ASC",
    )?;
    let rows = stmt.query_map([camera], |r| {
        let zone: String = r.get(0)?;
        let hash_bytes: Vec<u8> = r.get(1)?;
        let updated_us: Us = r.get(2)?;
        let state: Vec<u8> = r.get(3)?;
        Ok((zone, hash_bytes, updated_us, state))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (zone, hash_bytes, updated_us, state) = row?;
        let Ok(config_hash) = <[u8; 32]>::try_from(hash_bytes.as_slice()) else {
            continue;
        };
        out.push(crate::LeftZoneStateRow {
            zone,
            config_hash,
            updated_us,
            state,
        });
    }
    Ok(out)
}

/// Computes the deterministic SHA-256 hash of a watched zone's polygon and its camera's masks.
pub fn left_zone_config_hash(
    polygon: &sw_geom::Polygon,
    motion_mask: &sw_geom::CellMask,
    detection_masks: &[sw_geom::Polygon],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"sw-left-zone-v1\0");
    let hash_poly = |h: &mut Sha256, poly: &sw_geom::Polygon| {
        let pts = poly.points();
        h.update((pts.len() as u32).to_le_bytes());
        for p in pts {
            h.update(p.x.to_bits().to_le_bytes());
            h.update(p.y.to_bits().to_le_bytes());
        }
    };
    hash_poly(&mut hasher, polygon);
    hasher.update(motion_mask.cols().to_le_bytes());
    hasher.update(motion_mask.rows().to_le_bytes());
    hasher.update(motion_mask.to_bytes());
    hasher.update((detection_masks.len() as u32).to_le_bytes());
    for m in detection_masks {
        hash_poly(&mut hasher, m);
    }
    hasher.finalize().into()
}

/// Whether `op` writes for a camera in `removed` (removed or retired), which no writer adds rows for again: a track,
/// incident or settings row of the camera, or a zone entry or samples of a track of it (one this batch already dropped,
/// one open in this connection whose camera was removed since, or one the connection does not know, whose camera is
/// read in the store within the batch's transaction: a track an earlier batch dropped and the
/// connection forgot). A dropped track goes into `dropped`, so the connection forgets it.
fn removed_op(
    tx: &Transaction<'_>,
    op: &WriteOp,
    removed: &HashSet<String>,
    open: &HashMap<Uuid, OpenTrack>,
    staged: &HashMap<Uuid, TrackDelta>,
    dropped: &mut HashSet<Uuid>,
) -> Result<bool, StoreError> {
    let track = match op {
        WriteOp::Track(track) => {
            if removed.contains(&track.camera) {
                dropped.insert(track.uuid);
                return Ok(true);
            }
            return Ok(false);
        }
        WriteOp::Incident(incident) => {
            if !removed.contains(&incident.camera) {
                return Ok(false);
            }
            // A retired (not purged) camera's existing open incident row may still be closed
            // while new rows for a retired or removed camera are never added.
            if incident.end_us.is_some() {
                let is_purged: bool = tx
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM removed_cameras WHERE camera = ?1)",
                    )?
                    .query_row([&incident.camera], |r| r.get(0))?;
                if !is_purged {
                    let has_open_row: bool = tx
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM incidents WHERE uuid = ?1 AND camera = ?2 AND end_us IS NULL)",
                        )?
                        .query_row(
                            params![incident.uuid.as_bytes().as_slice(), &incident.camera],
                            |r| r.get(0),
                        )?;
                    if has_open_row {
                        return Ok(false);
                    }
                }
            }
            return Ok(true);
        }
        WriteOp::CameraSettings { camera, .. }
        | WriteOp::LeftZoneStates { camera, .. }
        | WriteOp::Movement { camera, .. } => {
            return Ok(removed.contains(camera));
        }
        WriteOp::TrackZone { track, .. } | WriteOp::Samples { track, .. } => *track,
    };
    if dropped.contains(&track) {
        return Ok(true);
    }
    let camera = match staged.get(&track) {
        Some(TrackDelta::Present(ot)) => Some(ot.camera.clone()),
        // Ended by a `Track` op of this batch, which passed this check: its camera is not removed.
        Some(TrackDelta::Removed) => None,
        None => match open.get(&track) {
            Some(ot) => Some(ot.camera.clone()),
            None => tx
                .prepare_cached("SELECT camera FROM tracks WHERE uuid = ?1")?
                .query_row([track.as_bytes().as_slice()], |r| r.get::<_, String>(0))
                .optional()?,
        },
    };
    if camera.is_some_and(|c| removed.contains(&c)) {
        dropped.insert(track);
        return Ok(true);
    }
    Ok(false)
}

fn get_open_track_mut<'a>(
    staged: &'a mut HashMap<Uuid, TrackDelta>,
    committed: &HashMap<Uuid, OpenTrack>,
    uuid: Uuid,
) -> Option<&'a mut OpenTrack> {
    if let std::collections::hash_map::Entry::Vacant(entry) = staged.entry(uuid) {
        let existing = committed.get(&uuid)?.clone();
        entry.insert(TrackDelta::Present(existing));
    }
    match staged.get_mut(&uuid) {
        Some(TrackDelta::Present(ot)) => Some(ot),
        _ => None,
    }
}

fn load_open_tracks(conn: &Connection) -> Result<HashMap<Uuid, OpenTrack>, StoreError> {
    let mut track_stmt =
        conn.prepare("SELECT id, uuid, camera FROM tracks WHERE end_us IS NULL")?;
    let mut chunk_stmt = conn.prepare(
        "SELECT start_us, end_us, count, data
         FROM sample_chunks
         WHERE track = ?1
         ORDER BY start_us DESC
         LIMIT 1",
    )?;
    let mut open_tracks = HashMap::new();
    let mut rows = track_stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let uuid = read_uuid(row, 1)?;
        let camera: String = row.get(2)?;
        let last_chunk: Option<(Us, Us, i64, Vec<u8>)> = chunk_stmt
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?;
        let track = match last_chunk {
            None => OpenTrack {
                id,
                camera: camera.clone(),
                open_chunk: None,
                last_closed_start_us: None,
                last_sample_us: None,
            },
            Some((start_us, end_us, count_i64, data)) => {
                let decoded = usize::try_from(count_i64)
                    .ok()
                    .and_then(|count| decode_chunk(start_us, count, &data).ok());
                match decoded {
                    Some(samples) if samples.len() < MAX_CHUNK_SAMPLES => {
                        let last_sample_us = samples.last().map_or(Some(end_us), |s| Some(s.at_us));
                        OpenTrack {
                            id,
                            camera: camera.clone(),
                            open_chunk: Some(OpenChunk {
                                start_us,
                                samples,
                                dirty: false,
                            }),
                            last_closed_start_us: None,
                            last_sample_us,
                        }
                    }
                    Some(samples) => {
                        let last_sample_us = samples.last().map_or(Some(end_us), |s| Some(s.at_us));
                        OpenTrack {
                            id,
                            camera: camera.clone(),
                            open_chunk: None,
                            last_closed_start_us: Some(start_us),
                            last_sample_us,
                        }
                    }
                    None => OpenTrack {
                        id,
                        camera: camera.clone(),
                        open_chunk: None,
                        last_closed_start_us: Some(start_us),
                        last_sample_us: Some(end_us),
                    },
                }
            }
        };
        open_tracks.insert(uuid, track);
    }
    Ok(open_tracks)
}

fn flush_chunk(tx: &Transaction<'_>, track_id: i64, chunk: &OpenChunk) -> Result<(), StoreError> {
    let Some(last) = chunk.samples.last() else {
        return Ok(());
    };
    let data = encode_chunk(chunk.start_us, &chunk.samples)?;
    let count = i64::try_from(chunk.samples.len()).map_err(|_| StoreError::BadChunk)?;
    tx.prepare_cached(
        "INSERT INTO sample_chunks(track, start_us, end_us, count, data)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(track, start_us) DO UPDATE SET
             end_us = excluded.end_us,
             count = excluded.count,
             data = excluded.data",
    )?
    .execute(params![track_id, chunk.start_us, last.at_us, count, data])?;
    Ok(())
}

/// Stores the samples of the track `track_id`, which has none and is over, in chunks as [`WriteOp::Samples`] makes them.
pub(crate) fn insert_samples(
    tx: &Transaction<'_>,
    track_id: i64,
    samples: &[SampleRow],
) -> Result<(), StoreError> {
    if samples.windows(2).any(|w| w[0].at_us >= w[1].at_us) {
        return Err(StoreError::BadChunk);
    }
    let mut rest = samples;
    while let Some(first) = rest.first() {
        let within = |s: &SampleRow| s.at_us - first.at_us <= MAX_CHUNK_SPAN_US;
        let n = rest
            .iter()
            .take(MAX_CHUNK_SAMPLES)
            .take_while(|s| within(s));
        let (chunk, after) = rest.split_at(n.count());
        rest = after;
        let chunk = OpenChunk {
            start_us: first.at_us,
            samples: chunk.to_vec(),
            dirty: true,
        };
        flush_chunk(tx, track_id, &chunk)?;
    }
    tx.prepare_cached("UPDATE tracks SET samples = ?2 WHERE id = ?1")?
        .execute(params![track_id, samples.len() as i64])?;
    Ok(())
}

pub(crate) fn upsert_track(tx: &Transaction<'_>, track: &TrackRow) -> Result<i64, StoreError> {
    let id: i64 = tx
        .prepare_cached(
            "INSERT INTO tracks(
                 uuid, run, camera, class, start_us, last_us, end_us, end_reason,
                 confirmed_us, moved_us, stationary_since_us, max_confidence, counted_us
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(uuid) DO UPDATE SET
                 run = excluded.run,
                 camera = excluded.camera,
                 class = excluded.class,
                 start_us = excluded.start_us,
                 last_us = excluded.last_us,
                 end_us = excluded.end_us,
                 end_reason = excluded.end_reason,
                 confirmed_us = excluded.confirmed_us,
                 moved_us = excluded.moved_us,
                 stationary_since_us = excluded.stationary_since_us,
                 max_confidence = excluded.max_confidence,
                 counted_us = excluded.counted_us
             RETURNING id",
        )?
        .query_row(
            params![
                track.uuid.as_bytes().as_slice(),
                track.run.0,
                track.camera,
                i64::from(track.class),
                track.start_us,
                track.last_us,
                track.end_us,
                track.end_reason,
                track.confirmed_us,
                track.moved_us,
                track.stationary_since_us,
                i64::from(track.max_confidence),
                track.counted_us,
            ],
            |r| r.get(0),
        )?;
    if track.end_us.is_some() && sw_geom::parent(track.class) == sw_geom::ANIMAL {
        name_in_pictures(tx, id, track)?;
    }
    Ok(id)
}

/// Gives the box of an animal whose track has ended, in the pictures of its events, the name it had in the end: a picture
/// was taken when it may have had none yet, or another.
fn name_in_pictures(tx: &Transaction<'_>, id: i64, track: &TrackRow) -> Result<(), StoreError> {
    let own = format!("\"track_id\":\"{}\"", track.uuid.hyphenated());
    tx.prepare_cached(
        "UPDATE snapshots SET boxes = (
             SELECT json_group_array(CASE WHEN json_extract(value, '$.track_id') = ?2
                 THEN json_set(value, '$.class', ?3) ELSE json(value) END)
             FROM json_each(snapshots.boxes))
         WHERE incident IN (SELECT incident FROM incident_tracks WHERE track = ?1)
           AND instr(boxes, ?4) > 0 AND json_valid(boxes)",
    )?
    .execute(params![
        id,
        track.uuid.hyphenated().to_string(),
        i64::from(track.class),
        own
    ])?;
    Ok(())
}

pub(crate) fn upsert_incident(
    tx: &Transaction<'_>,
    incident: &IncidentRow,
) -> Result<(), StoreError> {
    let snapshot_bytes = incident.snapshot.map(|u| *u.as_bytes());
    let incident_id: i64 = tx
        .prepare_cached(
            "INSERT INTO incidents(
                 uuid, run, camera, kind, start_us, end_us,
                 activity_start_us, activity_end_us, snapshot_uuid,
                 motion_peak, motion_grid, end_reason, detector_ran,
                 camera_kind, topic
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(uuid) DO UPDATE SET
                 run = excluded.run,
                 camera = excluded.camera,
                 kind = excluded.kind,
                 start_us = excluded.start_us,
                 end_us = excluded.end_us,
                 activity_start_us = excluded.activity_start_us,
                 activity_end_us = excluded.activity_end_us,
                 snapshot_uuid = excluded.snapshot_uuid,
                 motion_peak = excluded.motion_peak,
                 motion_grid = excluded.motion_grid,
                 end_reason = excluded.end_reason,
                 detector_ran = excluded.detector_ran,
                 camera_kind = excluded.camera_kind,
                 topic = excluded.topic
             RETURNING id",
        )?
        .query_row(
            params![
                incident.uuid.as_bytes().as_slice(),
                incident.run.0,
                incident.camera,
                incident.kind,
                incident.start_us,
                incident.end_us,
                incident.activity_start_us,
                incident.activity_end_us,
                snapshot_bytes.as_ref().map(|b| b.as_slice()),
                incident.motion_peak.map(f64::from),
                incident.motion_grid.as_deref(),
                incident.end_reason,
                incident.detector_ran,
                incident.camera_kind,
                incident.topic,
            ],
            |r| r.get(0),
        )?;

    tx.prepare_cached("DELETE FROM incident_tracks WHERE incident = ?1")?
        .execute([incident_id])?;
    {
        let mut insert_track = tx.prepare_cached(
            "INSERT OR IGNORE INTO incident_tracks(incident, track) VALUES (?1, ?2)",
        )?;
        for &track_uuid in &incident.tracks {
            let track_id = lookup_track_id(tx, track_uuid)?;
            insert_track.execute(params![incident_id, track_id])?;
        }
    }

    tx.prepare_cached("DELETE FROM incident_classes WHERE incident = ?1")?
        .execute([incident_id])?;
    {
        let mut insert_class = tx.prepare_cached(
            "INSERT INTO incident_classes(incident, class, parent)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(incident, class) DO UPDATE SET parent = excluded.parent",
        )?;
        for &(class, parent) in &incident.classes {
            insert_class.execute(params![incident_id, i64::from(class), i64::from(parent)])?;
        }
    }

    tx.prepare_cached("DELETE FROM incident_zones WHERE incident = ?1")?
        .execute([incident_id])?;
    {
        let mut insert_zone = tx.prepare_cached(
            "INSERT OR IGNORE INTO incident_zones(incident, zone) VALUES (?1, ?2)",
        )?;
        for zone in &incident.zones {
            insert_zone.execute(params![incident_id, zone])?;
        }
    }

    if incident.region.is_some() || incident.with_person.is_some() {
        let (x, y, w, h) = match incident.region {
            Some(r) => (
                Some(f64::from(r.x)),
                Some(f64::from(r.y)),
                Some(f64::from(r.w)),
                Some(f64::from(r.h)),
            ),
            None => (None, None, None, None),
        };
        tx.prepare_cached(
            "INSERT INTO incident_left_objects(incident, x, y, w, h, with_person)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(incident) DO UPDATE SET
                 x = excluded.x,
                 y = excluded.y,
                 w = excluded.w,
                 h = excluded.h,
                 with_person = excluded.with_person",
        )?
        .execute(params![incident_id, x, y, w, h, incident.with_person])?;
    } else {
        tx.prepare_cached("DELETE FROM incident_left_objects WHERE incident = ?1")?
            .execute([incident_id])?;
    }

    Ok(())
}

fn lookup_track_id(tx: &Transaction<'_>, track_uuid: Uuid) -> Result<i64, StoreError> {
    tx.prepare_cached("SELECT id FROM tracks WHERE uuid = ?1")?
        .query_row([track_uuid.as_bytes().as_slice()], |r| r.get(0))
        .optional()?
        .ok_or(StoreError::UnknownTrack(track_uuid))
}

pub(crate) fn insert_run(
    tx: &Transaction<'_>,
    run: NewRun,
    options: Option<&str>,
) -> Result<RunRow, StoreError> {
    let uuid = Uuid::new_v4();
    let kind_str = match run.kind {
        RunKind::Live => "live",
        RunKind::Replay => "replay",
    };
    let id: i64 = tx.query_row(
        "INSERT INTO runs(uuid, kind, model, model_sha256, compute, label, started_us, options)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         RETURNING id",
        params![
            uuid.as_bytes().as_slice(),
            kind_str,
            run.model,
            run.model_sha256,
            run.compute,
            run.label,
            run.started_us,
            options,
        ],
        |r| r.get(0),
    )?;
    Ok(RunRow {
        id: RunId(id),
        uuid,
        run,
        ended_us: None,
    })
}

pub(crate) fn read_run_row(row: &Row<'_>) -> rusqlite::Result<RunRow> {
    let kind_str: String = row.get(2)?;
    let kind = match kind_str.as_str() {
        "live" => RunKind::Live,
        "replay" => RunKind::Replay,
        _ => {
            return Err(rusqlite::Error::InvalidColumnType(
                2,
                "kind".to_owned(),
                Type::Text,
            ));
        }
    };
    Ok(RunRow {
        id: RunId(row.get(0)?),
        uuid: read_uuid(row, 1)?,
        run: NewRun {
            kind,
            model: row.get(3)?,
            model_sha256: row.get(4)?,
            compute: row.get(5)?,
            label: row.get(6)?,
            started_us: row.get(7)?,
        },
        ended_us: row.get(8)?,
    })
}

pub(crate) fn read_uuid(row: &Row<'_>, idx: usize) -> rusqlite::Result<Uuid> {
    let bytes: Vec<u8> = row.get(idx)?;
    Uuid::from_slice(&bytes)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Blob, Box::new(e)))
}

pub(crate) fn read_opt_uuid(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<Uuid>> {
    let bytes: Option<Vec<u8>> = row.get(idx)?;
    bytes
        .map(|b| {
            Uuid::from_slice(&b).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(idx, Type::Blob, Box::new(e))
            })
        })
        .transpose()
}

fn read_u16(row: &Row<'_>, idx: usize) -> rusqlite::Result<u16> {
    let val: i64 = row.get(idx)?;
    u16::try_from(val)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Integer, Box::new(e)))
}

fn read_u32(row: &Row<'_>, idx: usize) -> rusqlite::Result<u32> {
    let val: i64 = row.get(idx)?;
    u32::try_from(val)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Integer, Box::new(e)))
}

fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Refuses a stored schema version this binary cannot open: newer than its own, below 1, or (unless `upgrade`) older.
fn check_version(version: i64, upgrade: bool) -> Result<(), StoreError> {
    if version > SCHEMA_VERSION {
        return Err(StoreError::TooNew(version));
    }
    if version < 1 {
        return Err(StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid analysis schema version {version}"),
        )));
    }
    if version < SCHEMA_VERSION && !upgrade {
        return Err(StoreError::TooOld(version));
    }
    Ok(())
}

/// The stored schema version; `None` for a database with no schema yet.
/// Runs one migration's statements, unless it adds a column (`adds`, table and column) the table already has.
fn migrate(conn: &Connection, sql: &str, adds: Option<(&str, &str)>) -> Result<(), StoreError> {
    if let Some((table, column)) = adds {
        let present: i64 = conn.query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
            params![table, column],
            |r| r.get(0),
        )?;
        if present > 0 {
            return Ok(());
        }
    }
    conn.execute_batch(sql)?;
    Ok(())
}

fn stored_version(conn: &Connection) -> Result<Option<i64>, StoreError> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT schema_version FROM meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn open_temp() -> (TempDir, PathBuf, PathBuf, AnalysisStore) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let img = dir.path().join("analysis");
        let store = AnalysisStore::open(&db, &img).unwrap();
        (dir, db, img, store)
    }

    fn new_run(kind: RunKind, hash: &str, started_us: Us) -> NewRun {
        NewRun {
            kind,
            model: "rf-detr@1".to_owned(),
            model_sha256: hash.to_owned(),
            compute: "ane".to_owned(),
            label: None,
            started_us,
        }
    }

    fn track(uuid: Uuid, run: RunId, start_us: Us, last_us: Us) -> TrackRow {
        TrackRow {
            uuid,
            run,
            camera: "front".to_owned(),
            class: 1,
            start_us,
            last_us,
            end_us: None,
            end_reason: None,
            confirmed_us: None,
            moved_us: None,
            counted_us: None,
            stationary_since_us: None,
            max_confidence: 40_000,
            samples: 0,
        }
    }

    fn sample(at_us: Us) -> SampleRow {
        SampleRow {
            at_us,
            x: 100,
            y: 100,
            w: 200,
            h: 200,
            confidence: 40_000,
            measured: true,
            still: false,
        }
    }

    #[test]
    fn pragmas_and_reader_handle() {
        let (_dir, _db, img, store) = open_temp();
        let journal: String = store
            .conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        let fk: i64 = store
            .conn
            .pragma_query_value(None, "foreign_keys", |r| r.get(0))
            .unwrap();
        let sync: i64 = store
            .conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        assert_eq!(fk, 1);
        assert_eq!(sync, 1);

        let reader = store.reader().unwrap();
        assert_eq!(reader.image_root, img);
        let version: i64 = reader
            .conn
            .query_row(
                "SELECT schema_version FROM meta WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn start_replay_and_end_run() {
        let (_dir, _db, _img, mut store) = open_temp();
        let live = store
            .live_run(new_run(RunKind::Live, "hash-live", 100))
            .unwrap();
        let mut replay_spec = new_run(RunKind::Replay, "hash-replay", 200);
        replay_spec.label = Some("bench-1".to_owned());
        let replay = store.start_replay(replay_spec).unwrap();
        assert_eq!(replay.run.kind, RunKind::Replay);
        assert_eq!(replay.run.label.as_deref(), Some("bench-1"));
        assert_ne!(replay.id, live.id);

        // Live run is still open and unchanged.
        let live_again = store
            .live_run(new_run(RunKind::Live, "hash-live", 300))
            .unwrap();
        assert_eq!(live_again.id, live.id);

        store.end_run(replay.id, 900).unwrap();
        let ended: Option<i64> = store
            .conn
            .query_row(
                "SELECT ended_us FROM runs WHERE id = ?1",
                [replay.id.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ended, Some(900));
    }

    #[test]
    fn camera_settings_computes_sha256() {
        let (_dir, _db, _img, mut store) = open_temp();
        let run = store.live_run(new_run(RunKind::Live, "h", 0)).unwrap();
        let settings = r#"{"fps":5}"#;
        store
            .apply(vec![WriteOp::CameraSettings {
                camera: "front".to_owned(),
                run: run.id,
                from_us: 1_000,
                settings: settings.to_owned(),
            }])
            .unwrap();
        let stored: (String, String) = store
            .conn
            .query_row(
                "SELECT settings, sha256 FROM camera_settings WHERE camera = 'front' AND run = ?1 AND from_us = 1000",
                [run.id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored.0, settings);
        assert_eq!(stored.1, sha256_hex(settings.as_bytes()));
        assert_eq!(stored.1.len(), 64);
    }

    #[test]
    fn reopen_continues_open_chunk_and_preserves_closed_chunk() {
        let (_dir, db, img, mut store) = open_temp();
        let run = store.live_run(new_run(RunKind::Live, "h", 0)).unwrap();
        let t_open = Uuid::new_v4();
        let t_full = Uuid::new_v4();

        store
            .apply(vec![
                WriteOp::Track(track(t_open, run.id, 0, 500)),
                WriteOp::Samples {
                    track: t_open,
                    samples: (0..5).map(|i| sample(i * 100)).collect(),
                },
                WriteOp::Track(track(t_full, run.id, 0, 255_000)),
                WriteOp::Samples {
                    track: t_full,
                    samples: (0..256).map(|i| sample(i * 1_000)).collect(),
                },
            ])
            .unwrap();
        drop(store);

        let mut reopened = AnalysisStore::open(&db, &img).unwrap();
        reopened
            .apply(vec![
                WriteOp::Samples {
                    track: t_open,
                    samples: (5..10).map(|i| sample(i * 100)).collect(),
                },
                WriteOp::Samples {
                    track: t_full,
                    samples: vec![sample(256_000)],
                },
            ])
            .unwrap();

        let open_counts: Vec<i64> = reopened
            .conn
            .prepare(
                "SELECT sc.count FROM sample_chunks sc
                 JOIN tracks t ON t.id = sc.track
                 WHERE t.uuid = ?1 ORDER BY sc.start_us",
            )
            .unwrap()
            .query_map([t_open.as_bytes().as_slice()], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(open_counts, vec![10]);

        let full_counts: Vec<i64> = reopened
            .conn
            .prepare(
                "SELECT sc.count FROM sample_chunks sc
                 JOIN tracks t ON t.id = sc.track
                 WHERE t.uuid = ?1 ORDER BY sc.start_us",
            )
            .unwrap()
            .query_map([t_full.as_bytes().as_slice()], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(full_counts, vec![256, 1]);
    }

    #[test]
    fn failed_apply_preserves_in_memory_open_chunks() {
        let (_dir, _db, _img, mut store) = open_temp();
        let run = store.live_run(new_run(RunKind::Live, "h", 0)).unwrap();
        let t_uuid = Uuid::new_v4();
        store
            .apply(vec![
                WriteOp::Track(track(t_uuid, run.id, 0, 100)),
                WriteOp::Samples {
                    track: t_uuid,
                    samples: vec![sample(0), sample(100)],
                },
            ])
            .unwrap();

        let mut ended = track(t_uuid, run.id, 0, 200);
        ended.end_us = Some(200);
        let err = store
            .apply(vec![
                WriteOp::Samples {
                    track: t_uuid,
                    samples: vec![sample(200)],
                },
                WriteOp::Track(ended),
                WriteOp::Track(track(Uuid::new_v4(), RunId(999_999), 0, 0)),
            ])
            .unwrap_err();
        assert!(matches!(err, StoreError::Sql(_)));

        // Track is still open and still has only the original 2 samples; pushing a 3rd works cleanly.
        store
            .apply(vec![WriteOp::Samples {
                track: t_uuid,
                samples: vec![sample(300)],
            }])
            .unwrap();

        let count: i64 = store
            .conn
            .query_row(
                "SELECT sc.count FROM sample_chunks sc JOIN tracks t ON t.id = sc.track WHERE t.uuid = ?1",
                [t_uuid.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 3);
    }

    #[test]
    fn recover_rejects_future_samples_on_closed_tracks() {
        let (_dir, _db, _img, mut store) = open_temp();
        let run = store.live_run(new_run(RunKind::Live, "h", 0)).unwrap();
        let t_uuid = Uuid::new_v4();
        store
            .apply(vec![
                WriteOp::Track(track(t_uuid, run.id, 0, 100)),
                WriteOp::Samples {
                    track: t_uuid,
                    samples: vec![sample(0)],
                },
            ])
            .unwrap();

        let recovered = store.recover(&|_| 0).unwrap();
        assert_eq!(recovered.tracks.len(), 1);

        let err = store
            .apply(vec![WriteOp::Samples {
                track: t_uuid,
                samples: vec![sample(200)],
            }])
            .unwrap_err();
        assert!(matches!(err, StoreError::UnknownTrack(u) if u == t_uuid));
    }

    #[test]
    fn unknown_track_in_zone_and_incident_rejected() {
        let (_dir, _db, _img, mut store) = open_temp();
        let run = store.live_run(new_run(RunKind::Live, "h", 0)).unwrap();
        let missing = Uuid::new_v4();

        let err = store
            .apply(vec![WriteOp::TrackZone {
                track: missing,
                zone: "entry".to_owned(),
                entered_us: 100,
            }])
            .unwrap_err();
        assert!(matches!(err, StoreError::UnknownTrack(u) if u == missing));

        let err = store
            .apply(vec![WriteOp::Incident(IncidentRow {
                uuid: Uuid::new_v4(),
                run: run.id,
                camera: "front".to_owned(),
                kind: "object".to_owned(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 100,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![missing],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap_err();
        assert!(matches!(err, StoreError::UnknownTrack(u) if u == missing));
    }

    #[test]
    fn duplicate_timestamps_past_256_rejected_without_overwriting() {
        let (_dir, _db, _img, mut store) = open_temp();
        let run = store.live_run(new_run(RunKind::Live, "h", 0)).unwrap();
        let t_uuid = Uuid::new_v4();
        store
            .apply(vec![
                WriteOp::Track(track(t_uuid, run.id, 100, 355)),
                WriteOp::Samples {
                    track: t_uuid,
                    samples: (100..356).map(sample).collect(),
                },
            ])
            .unwrap();

        // The closed chunk ends at 355; a sample repeating that time is refused (equal times are
        // refused) and must not touch the closed chunk.
        let err = store
            .apply(vec![WriteOp::Samples {
                track: t_uuid,
                samples: vec![sample(355)],
            }])
            .unwrap_err();
        assert!(matches!(err, StoreError::BadChunk));

        let count: i64 = store
            .conn
            .query_row(
                "SELECT sc.count FROM sample_chunks sc JOIN tracks t ON t.id = sc.track WHERE t.uuid = ?1",
                [t_uuid.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 256);
    }
}
