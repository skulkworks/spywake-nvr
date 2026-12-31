//! Events found later: what a second look at kept video adds to the events that are there, and taking it away again.
//!
//! An event found later is a row among the others, under a live run of its own that has already ended, so every read,
//! retention and the search treat it as any event. What makes it one is its row in `found_later`. Nothing here changes or
//! deletes a row that a look didn't add: [`AnalysisStore::add_found`] only inserts, its pictures go in pack files that no
//! other event's are in ([`AnalysisStore::prepare_found`]), and [`AnalysisStore::take_away`] deletes by the look.
//!
//! A look has connections of its own beside live analysis: its pictures are written before its transaction begins, and
//! every transaction is short.
use crate::packs::{open_pack_at, region_valid, remove_empty_pack_parents, resolve_pack_path};
use crate::store::{insert_run, insert_samples, upsert_incident, upsert_track};
use crate::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, RunId, SampleRow, StoreError,
    StoreReader, TrackRow,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use sw_geom::Us;
use uuid::Uuid;

/// The tables, made at every open that may change the database.
pub(crate) const LATER_SQL: &str = include_str!("later.sql");
/// The events one turn of [`AnalysisStore::take_away`] deletes: few, as live analysis waits to write meanwhile.
const TAKE: i64 = 10;
/// How long a pack file of a look may have no row before the sweep takes it for one left behind.
const BEING_ADDED: std::time::Duration = std::time::Duration::from_secs(600);

/// A track of a [`FoundEvent`], ended, with its samples.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundTrack {
    /// Its row; the run is filled in when it is stored.
    pub row: TrackRow,
    /// The zones it entered, and when.
    pub zones: Vec<(String, Us)>,
    /// Its samples, in time order.
    pub samples: Vec<SampleRow>,
}

/// An event to add, over and whole.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundEvent {
    /// Its row; the run is filled in when it is stored.
    pub incident: IncidentRow,
    /// Its tracks, which no other event has.
    pub tracks: Vec<FoundTrack>,
    /// Its picture, and that in its sizes.
    pub snapshot: Option<(NewSnapshot, Vec<Image>)>,
}

/// That an event was found later, and when it was added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundLater {
    /// When it was added.
    pub at_us: Us,
    /// The model that found it (`name@version`).
    pub model: String,
    /// The look again that found it, unless its notes are gone.
    pub look: Option<Uuid>,
}

/// The folder of a look's pictures of `camera`: its own, beside the camera's, and `part` a number no other has.
fn folder(camera: &str, part: Uuid) -> String {
    let part = part.simple().to_string();
    format!("{camera}_{}", &part[..12])
}

/// Whether `folder` is one that [`folder`] names for `camera`.
pub(crate) fn is_folder_of(folder: &str, camera: &str) -> bool {
    folder
        .strip_prefix(camera)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|part| part.len() == 12 && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether the pack file at `path`, of which the sweep knew no row, is one that a look is adding or has added since: looks
/// have a connection of their own, so they write while the sweep goes on.
pub(crate) fn is_being_added(
    conn: &Connection,
    rel_path: &str,
    path: &std::path::Path,
) -> Result<bool, StoreError> {
    let folder = rel_path
        .strip_prefix("snapshot/")
        .and_then(|p| p.split('/').next());
    let of_a_look = folder
        .and_then(|f| f.rsplit_once('_'))
        .is_some_and(|(camera, _)| folder.is_some_and(|f| is_folder_of(f, camera)));
    if !of_a_look {
        return Ok(false);
    }
    // One from the future, by another clock, is new too.
    let old = match std::fs::metadata(path) {
        Ok(file) => file
            .modified()?
            .elapsed()
            .is_ok_and(|age| age > BEING_ADDED),
        // Taken away meanwhile.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    Ok(!old
        || conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM packs WHERE path = ?1)",
            [rel_path],
            |r| r.get(0),
        )?)
}

fn look_id(conn: &Connection, look: Uuid) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT id FROM looks WHERE uuid = ?1")?
        .query_row([look.as_bytes().as_slice()], |r| r.get(0))
        .optional()?)
}

fn put(conn: &Connection, look: Uuid, doc: &str) -> Result<i64, StoreError> {
    Ok(conn
        .prepare_cached(
            "INSERT INTO looks(uuid, doc) VALUES (?1, ?2)
             ON CONFLICT(uuid) DO UPDATE SET doc = excluded.doc RETURNING id",
        )?
        .query_row(params![look.as_bytes().as_slice(), doc], |r| r.get(0))?)
}

/// Events whose pictures are on the disk, for [`AnalysisStore::add_found`]. Dropped before they are added, the pictures
/// are deleted.
pub struct Ready {
    camera: String,
    events: Vec<FoundEvent>,
    packs: Vec<Pack>,
    places: Vec<Pictures>,
    files: Files,
}

/// Pack files written whose rows aren't committed yet: dropped before they are, they are deleted.
struct Files {
    root: PathBuf,
    written: Vec<PathBuf>,
}

impl Drop for Files {
    fn drop(&mut self) {
        for path in &self.written {
            // Left behind it is a file no row names, which the next start's sweep deletes.
            let _ = std::fs::remove_file(path);
            remove_empty_pack_parents(&self.root, path);
        }
    }
}

/// Where a picture was put: width, height, offset and length.
type Put = (u16, u16, i64, i64);

/// The pictures of one event in their pack: those of the snapshot, and the subject's.
#[derive(Default)]
struct Pictures {
    pack: usize,
    images: Vec<Put>,
    subject: Option<Put>,
}

/// One pack file to write.
struct Pack {
    path: String,
    first_us: Us,
    last_us: Us,
    bytes: Vec<u8>,
}

impl Pack {
    fn add(&mut self, image: &Image) -> Result<Put, StoreError> {
        let too_large = |_| StoreError::InvalidInput("image too large");
        let at = i64::try_from(self.bytes.len()).map_err(too_large)?;
        self.bytes.extend_from_slice(&image.bytes);
        let length = i64::try_from(image.bytes.len()).map_err(too_large)?;
        Ok((image.width, image.height, at, length))
    }
}

/// The packs of the pictures of `events`, one for each day, and where each event's are in them.
fn packed(events: &[FoundEvent]) -> Result<(Vec<Pack>, Vec<Pictures>), StoreError> {
    let mut packs: Vec<Pack> = Vec::new();
    let mut by_day: BTreeMap<String, usize> = BTreeMap::new();
    let mut places = Vec::with_capacity(events.len());
    let part = Uuid::new_v4();
    for event in events {
        let mut pictures = Pictures::default();
        if let Some((snapshot, images)) = &event.snapshot {
            if snapshot.incident != event.incident.uuid
                || snapshot.camera != event.incident.camera
                || event.incident.snapshot != Some(snapshot.uuid)
                || images.is_empty()
            {
                return Err(StoreError::InvalidInput("a picture of another event"));
            }
            if images
                .iter()
                .any(|i| i.width > crate::packs::SNAPSHOT_WIDTH)
            {
                return Err(StoreError::InvalidInput(
                    "a snapshot's own image may not be wider than 640",
                ));
            }
            let folder = folder(&snapshot.camera, part);
            let path = crate::packs::snapshot_pack_rel_path(&folder, snapshot.at_us)?;
            let n = *by_day.entry(path.clone()).or_insert_with(|| {
                packs.push(Pack {
                    path,
                    first_us: snapshot.at_us,
                    last_us: snapshot.at_us,
                    bytes: Vec::new(),
                });
                packs.len() - 1
            });
            let pack = &mut packs[n];
            pack.first_us = pack.first_us.min(snapshot.at_us);
            pack.last_us = pack.last_us.max(snapshot.at_us);
            pictures.pack = n;
            for image in images {
                pictures.images.push(pack.add(image)?);
            }
            if let Some(subject) = &snapshot.subject {
                if !region_valid(subject.region) {
                    return Err(StoreError::InvalidInput(
                        "subject region outside the picture",
                    ));
                }
                pictures.subject = Some(pack.add(&subject.image)?);
            }
        } else if event.incident.snapshot.is_some() {
            return Err(StoreError::InvalidInput(
                "the event names a picture it hasn't",
            ));
        }
        places.push(pictures);
    }
    Ok((packs, places))
}

impl AnalysisStore {
    /// Every look again the store has notes of, oldest first.
    pub fn looks(&self) -> Result<Vec<(Uuid, String)>, StoreError> {
        looks(&self.conn)
    }

    /// Writes the notes of the look `look`, new or in place of those there.
    pub fn put_look(&mut self, look: Uuid, doc: &str) -> Result<(), StoreError> {
        put(&self.conn, look, doc).map(drop)
    }

    /// Writes the pictures of `events`, all of one camera, and changes nothing else: all that the image directory's drive
    /// has to answer for. `None` when the camera is removed or retired.
    ///
    /// Fails with [`StoreError::ImageVolumeAway`] while there are pictures to write and the image directory is not
    /// verified as the store's.
    pub fn prepare_found(&mut self, events: Vec<FoundEvent>) -> Result<Option<Ready>, StoreError> {
        let camera = events.first().map(|e| e.incident.camera.clone());
        let camera = camera.ok_or(StoreError::InvalidInput("no events to add"))?;
        let whole = |e: &FoundEvent| {
            e.incident.camera == camera
                && e.incident.end_us.is_some()
                && !e.tracks.is_empty()
                && e.tracks.iter().all(|t| {
                    t.row.camera == camera && t.row.end_us.is_some() && !t.samples.is_empty()
                })
        };
        if !events.iter().all(whole) {
            return Err(StoreError::InvalidInput(
                "an event found later has to be over, of one camera, with its tracks",
            ));
        }
        if self.writes_closed(&camera)? {
            return Ok(None);
        }
        let (packs, places) = packed(&events)?;
        if !packs.is_empty() && !self.volume_for_writing()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let mut files = Files {
            root: self.image_root.clone(),
            written: Vec::new(),
        };
        for pack in &packs {
            let abs = resolve_pack_path(&self.image_root, &pack.path)?;
            let present = || crate::volume::still_present(&self.conn, &self.image_root);
            let (mut file, _) = open_pack_at(&self.image_root, &pack.path, &abs, None, present)?;
            files.written.push(abs.clone());
            file.write_all(&pack.bytes)?;
            // On the disk before the rows that name them, as every snapshot.
            file.sync_all()?;
            if let Some(dir) = abs.parent() {
                crate::relocate::sync_dir(dir)?;
            }
        }
        Ok(Some(Ready {
            camera,
            events,
            packs,
            places,
            files,
        }))
    }

    /// Adds the events of `ready` to what is there, found by the look `look` with the model of `run` (whose `kind` and
    /// `label` don't count) at `now_us`, and writes the look's notes, in one transaction of the database alone: all of it
    /// is stored or none, and after an error it can be tried again. False, with nothing written, when the camera was
    /// removed or retired since.
    pub fn add_found(
        &mut self,
        look: Uuid,
        doc: &str,
        run: NewRun,
        ready: &mut Ready,
        now_us: Us,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if crate::remove::camera_closed(&tx, &ready.camera)? {
            return Ok(false);
        }
        let look = put(&tx, look, doc)?;
        let run = ended_run(&tx, look, run, now_us)?;
        let mut pack_ids = Vec::with_capacity(ready.packs.len());
        for pack in &ready.packs {
            let bytes = i64::try_from(pack.bytes.len())
                .map_err(|_| StoreError::InvalidInput("pack size overflow"))?;
            // Nothing is ever appended to it, so it is sealed from the start: retention deletes it with its last event.
            pack_ids.push(tx.query_row(
                "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
                 VALUES ('snapshot', ?1, ?2, ?3, ?4, ?5, 1) RETURNING id",
                params![ready.camera, pack.path, pack.first_us, pack.last_us, bytes],
                |r| r.get::<_, i64>(0),
            )?);
        }
        for (event, pictures) in ready.events.iter().zip(&ready.places) {
            insert(&tx, (look, run, now_us), event, pictures, &pack_ids)?;
        }
        if !ready.packs.is_empty() {
            crate::packs::held_pictures(&tx)?;
        }
        tx.commit()?;
        ready.files.written.clear();
        Ok(true)
    }

    /// Takes away some of what the look `look` added: events, their tracks and pictures. True while there is more. It
    /// touches nothing else, so once it is false the store holds what it would without the look, the notes apart
    /// ([`AnalysisStore::forget_look`]).
    ///
    /// Fails with [`StoreError::ImageVolumeAway`], changing nothing, while the image directory is not the store's, as
    /// retention does.
    pub fn take_away(&mut self, look: Uuid) -> Result<bool, StoreError> {
        let Some(id) = look_id(&self.conn, look)? else {
            return Ok(false);
        };
        if self.images_unverified()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let mut files: Vec<String> = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids = |sql: &str, of: i64| -> Result<Vec<i64>, StoreError> {
            let mut stmt = tx.prepare_cached(sql)?;
            let rows = stmt.query_map([of], |r| r.get(0))?;
            Ok(rows.collect::<Result<_, _>>()?)
        };
        let events = ids(
            &format!("SELECT incident FROM found_later WHERE look = ?1 LIMIT {TAKE}"),
            id,
        )?;
        for &event in &events {
            let tracks = ids(
                "SELECT track FROM incident_tracks WHERE incident = ?1",
                event,
            )?;
            let packs = ids(
                "SELECT pack FROM snapshot_images WHERE snapshot IN (SELECT id FROM snapshots WHERE incident = ?1)
                 UNION SELECT pack FROM snapshot_subjects WHERE snapshot IN (SELECT id FROM snapshots WHERE incident = ?1)",
                event,
            )?;
            tx.prepare_cached("DELETE FROM incidents WHERE id = ?1")?
                .execute([event])?;
            for track in tracks {
                tx.prepare_cached(
                    "DELETE FROM tracks WHERE id = ?1
                       AND NOT EXISTS (SELECT 1 FROM incident_tracks WHERE track = ?1)
                       AND run IN (SELECT run FROM look_runs WHERE look = ?2)",
                )?
                .execute([track, id])?;
            }
            for pack in packs {
                // Only a pack of looks: a larger picture asked for since is in the day's own, and stays there unused, as
                // when retention deletes an event.
                let gone: Option<(String, String)> = tx
                    .prepare_cached(
                        "SELECT camera, path FROM packs WHERE id = ?1
                           AND NOT EXISTS (SELECT 1 FROM snapshot_images WHERE pack = ?1)
                           AND NOT EXISTS (SELECT 1 FROM snapshot_subjects WHERE pack = ?1)",
                    )?
                    .query_row([pack], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let own = |(camera, path): &(String, String)| {
                    let folder = path
                        .strip_prefix("snapshot/")
                        .and_then(|p| p.split('/').next());
                    folder.is_some_and(|f| is_folder_of(f, camera))
                };
                if let Some((_, path)) = gone.filter(own) {
                    tx.prepare_cached("DELETE FROM packs WHERE id = ?1")?
                        .execute([pack])?;
                    files.push(path);
                }
            }
        }
        let more = events.len() as i64 == TAKE;
        if !more {
            // What retention left of the look's own runs goes too: nothing else is ever stored under one.
            tx.execute(
                "DELETE FROM tracks WHERE run IN (SELECT run FROM look_runs WHERE look = ?1)
                   AND NOT EXISTS (SELECT 1 FROM incident_tracks WHERE track = tracks.id)",
                [id],
            )?;
            tx.execute(
                "DELETE FROM runs WHERE id IN (SELECT run FROM look_runs WHERE look = ?1)
                   AND NOT EXISTS (SELECT 1 FROM tracks WHERE run = runs.id)
                   AND NOT EXISTS (SELECT 1 FROM incidents WHERE run = runs.id)",
                [id],
            )?;
        }
        tx.commit()?;
        // The files after the rows, and only while the directory is still the store's: a file left behind goes with the
        // next start's sweep.
        if !files.is_empty() && crate::volume::still_present(&self.conn, &self.image_root)? {
            for path in files {
                let abs = resolve_pack_path(&self.image_root, &path)?;
                match std::fs::remove_file(&abs) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => remove_empty_pack_parents(&self.image_root, &abs),
                }
            }
        }
        Ok(more)
    }

    /// Forgets the notes of the look `look`. What it added stays for good, and stays marked as found later: from here on no
    /// look can take it away.
    pub fn forget_look(&mut self, look: Uuid) -> Result<(), StoreError> {
        self.conn.execute(
            "DELETE FROM looks WHERE uuid = ?1",
            [look.as_bytes().as_slice()],
        )?;
        Ok(())
    }

    /// Notes that a look again with `model` (`name@version`) needn't be offered any more.
    pub fn offered(&mut self, model: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO look_offers(model) VALUES (?1)",
            [model],
        )?;
        Ok(())
    }
}

/// The run of the look `look` with the model of `run`: the one it has, or a new one, ended from the start, so live
/// analysis never goes on with it.
fn ended_run(
    tx: &Transaction<'_>,
    look: i64,
    run: NewRun,
    now_us: Us,
) -> Result<RunId, StoreError> {
    let there: Option<i64> = tx
        .prepare_cached(
            "SELECT r.id FROM look_runs l JOIN runs r ON r.id = l.run
             WHERE l.look = ?1 AND r.model = ?2 AND r.model_sha256 = ?3 AND r.compute = ?4",
        )?
        .query_row(
            params![look, run.model, run.model_sha256, run.compute],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = there {
        tx.prepare_cached("UPDATE runs SET ended_us = max(ended_us, ?2) WHERE id = ?1")?
            .execute([id, now_us])?;
        return Ok(RunId(id));
    }
    let run = NewRun {
        kind: crate::RunKind::Live,
        label: Some("found later".into()),
        started_us: now_us,
        ..run
    };
    let row = insert_run(tx, run, None)?;
    tx.execute(
        "UPDATE runs SET ended_us = ?2 WHERE id = ?1",
        [row.id.0, now_us],
    )?;
    tx.execute(
        "INSERT INTO look_runs(run, look) VALUES (?1, ?2)",
        [row.id.0, look],
    )?;
    Ok(row.id)
}

fn insert(
    tx: &Transaction<'_>,
    (look, run, now_us): (i64, RunId, Us),
    event: &FoundEvent,
    pictures: &Pictures,
    pack_ids: &[i64],
) -> Result<(), StoreError> {
    // An id that is there would be another event's row changed.
    let known = |table: &str, id: Uuid| -> Result<bool, StoreError> {
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE uuid = ?1)");
        let mut stmt = tx.prepare_cached(&sql)?;
        Ok(stmt.query_row([id.as_bytes().as_slice()], |r| r.get(0))?)
    };
    let mut there = known("incidents", event.incident.uuid)?;
    for track in &event.tracks {
        there |= known("tracks", track.row.uuid)?;
    }
    if there {
        return Err(StoreError::InvalidInput("an event that is there already"));
    }
    for track in &event.tracks {
        let mut row = track.row.clone();
        row.run = run;
        let id = upsert_track(tx, &row)?;
        insert_samples(tx, id, &track.samples)?;
        for (zone, entered_us) in &track.zones {
            tx.prepare_cached(
                "INSERT INTO track_zones(track, zone, entered_us) VALUES (?1, ?2, ?3)
                 ON CONFLICT(track, zone) DO UPDATE SET
                     entered_us = min(track_zones.entered_us, excluded.entered_us)",
            )?
            .execute(params![id, zone, entered_us])?;
        }
    }
    let mut row = event.incident.clone();
    row.run = run;
    upsert_incident(tx, &row)?;
    let incident: i64 = tx.query_row(
        "SELECT id FROM incidents WHERE uuid = ?1",
        [row.uuid.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    tx.prepare_cached("INSERT INTO found_later(incident, look, at_us) VALUES (?1, ?2, ?3)")?
        .execute([incident, look, now_us])?;
    let Some((snapshot, _)) = &event.snapshot else {
        return Ok(());
    };
    let id: i64 = tx
        .prepare_cached(
            "INSERT INTO snapshots(uuid, incident, camera, at_us, media_type, boxes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
        )?
        .query_row(
            params![
                snapshot.uuid.as_bytes().as_slice(),
                incident,
                snapshot.camera,
                snapshot.at_us,
                snapshot.media_type,
                snapshot.boxes_json,
            ],
            |r| r.get(0),
        )?;
    let pack = pack_ids[pictures.pack];
    for (width, height, offset, length) in &pictures.images {
        tx.prepare_cached(
            "INSERT INTO snapshot_images(snapshot, width, height, pack, offset, length)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![id, width, height, pack, offset, length])?;
    }
    if let (Some(subject), Some((width, height, offset, length))) =
        (&snapshot.subject, pictures.subject)
    {
        let r = subject.region;
        tx.prepare_cached(
            "INSERT INTO snapshot_subjects(snapshot, x, y, w, h, width, height, pack, offset, length)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(params![
            id,
            f64::from(r.x),
            f64::from(r.y),
            f64::from(r.w),
            f64::from(r.h),
            width,
            height,
            pack,
            offset,
            length,
        ])?;
    }
    Ok(())
}

fn looks(conn: &Connection) -> Result<Vec<(Uuid, String)>, StoreError> {
    let mut stmt = conn.prepare("SELECT uuid, doc FROM looks ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((crate::store::read_uuid(r, 0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Whether, when and by which model the event of row `incident` was found later. `None` too in a store no server with
/// these tables has opened yet: a reader makes none.
pub(crate) fn found_later(
    conn: &Connection,
    incident: i64,
) -> Result<Option<FoundLater>, StoreError> {
    let found = conn.prepare_cached(
        "SELECT f.at_us, r.model, l.uuid FROM found_later f
         JOIN incidents i ON i.id = f.incident JOIN runs r ON r.id = i.run
         LEFT JOIN looks l ON l.id = f.look WHERE f.incident = ?1",
    );
    let mut stmt = match found {
        Ok(stmt) => stmt,
        Err(rusqlite::Error::SqliteFailure(_, Some(why))) if why.contains("no such table") => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    Ok(stmt
        .query_row([incident], |r| {
            Ok(FoundLater {
                at_us: r.get(0)?,
                model: r.get(1)?,
                look: crate::store::read_opt_uuid(r, 2)?,
            })
        })
        .optional()?)
}

/// A model the cameras have run on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RanOn {
    /// `name@version`.
    pub model: String,
    /// When they first did, of what the store still knows.
    pub since_us: Us,
}

impl StoreReader {
    /// Every look again the store has notes of, oldest first.
    pub fn looks(&self) -> Result<Vec<(Uuid, String)>, StoreError> {
        looks(&self.conn)
    }

    /// The models the cameras have run on, in the order they first did. The runs of looks don't count, nor do those with no
    /// model: motion alone, and the cameras' own events.
    pub fn ran_on(&self) -> Result<Vec<RanOn>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT model, min(started_us) FROM runs
             WHERE kind = 'live' AND model_sha256 <> '' AND id NOT IN (SELECT run FROM look_runs)
             GROUP BY model ORDER BY 2, 1",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(RanOn {
                model: r.get(0)?,
                since_us: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Whether a look again with `model` needn't be offered ([`AnalysisStore::offered`]).
    pub fn was_offered(&self, model: &str) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM look_offers WHERE model = ?1)",
            [model],
            |r| r.get(0),
        )?)
    }
}
