//! The vectors of events' pictures, for search in words and Find similar: which event still
//! needs some, storing them, and finding the events nearest to a vector.
//!
//! The worker that fills them in has a connection of its own ([`SearchStore`]), as the pictures' writer has. It writes one
//! event at a time, a few kilobytes, so the analysis writer never waits for it. Searches are reads ([`StoreReader`]) and
//! hold up no writer, however many vectors they go through.
use crate::query::matching_incidents;
use crate::{IncidentQuery, StoreError, StoreReader};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use std::time::Duration;
use sw_geom::Us;
use uuid::Uuid;

/// The tables, made at every open that may change the database.
pub(crate) const SEARCH_SQL: &str = include_str!("search.sql");
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an event must have been open before its picture so far is taken.
const OPEN_FOR_US: Us = 60_000_000;
/// The events one question looks at.
const STEP: usize = 500;
/// The events whose vectors one call of [`SearchStore::drop_model`] deletes.
const DROP: i64 = 500;
/// Looking events up one by one is taken over reading the table through where fewer than one in this many are wanted.
const SPARSE: i64 = 10;

/// The events of the live analysis from the newest back, each with its current snapshot and whether that has vectors of
/// model `?1`. `?2` and `?3` are the position to go on from, `?4` the time to stop at.
const NEWEST_FIRST: &str = "SELECT i.id, i.start_us, i.end_us, i.uuid, s.id, s.uuid,
        s.id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM search_vectors v
            WHERE v.incident = i.id AND v.model = ?1 AND v.snapshot = s.id)
     FROM incidents i INDEXED BY incidents_start
     JOIN runs r ON r.id = i.run
     LEFT JOIN snapshots s ON s.uuid = i.snapshot_uuid
     WHERE (i.start_us, i.id) < (?2, ?3) AND i.start_us >= ?4 AND r.kind = 'live'
     ORDER BY i.start_us DESC, i.id DESC";

/// A search model the store has vectors of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredModel {
    /// Its number in the vectors' table.
    pub id: i64,
    /// Its package's hash.
    pub package: String,
    /// Every event had been gone through with it once.
    pub complete: bool,
}

/// A place in the events from the newest back: an event's start and row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The event's start.
    pub start_us: Us,
    id: i64,
}

impl Place {
    /// Before the newest event.
    pub const NEWEST: Place = Place {
        start_us: Us::MAX,
        id: i64::MAX,
    };
}

/// An event whose current picture has no vectors yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    incident: i64,
    snapshot: i64,
    /// The event.
    pub uuid: Uuid,
    /// Its current snapshot.
    pub picture: Uuid,
}

/// What one question found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The newest event without vectors among those looked at.
    pub missing: Option<Missing>,
    /// How far back it looked: at the missing event, or at the last one before that.
    pub at: Place,
    /// There is nothing older.
    pub end: bool,
}

/// The connection the search worker writes with.
pub struct SearchStore {
    conn: Connection,
}

impl SearchStore {
    /// Opens the store at `path`, which [`crate::AnalysisStore::open`] has made and brought up to date.
    pub fn open(path: &Path) -> Result<SearchStore, StoreError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
        Ok(SearchStore { conn })
    }

    /// Every model there are vectors of.
    pub fn models(&self) -> Result<Vec<StoredModel>, StoreError> {
        let mut read = self
            .conn
            .prepare_cached("SELECT id, package, complete FROM search_models ORDER BY id")?;
        let rows = read.query_map([], |r| {
            Ok(StoredModel {
                id: r.get(0)?,
                package: r.get(1)?,
                complete: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The number of the model whose package hashes to `package`, given one now if it has none.
    pub fn model(&self, package: &str) -> Result<i64, StoreError> {
        self.conn.execute(
            "INSERT INTO search_models(package) VALUES (?1) ON CONFLICT(package) DO NOTHING",
            [package],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM search_models WHERE package = ?1",
            [package],
            |r| r.get(0),
        )?)
    }

    /// Records that every event has been gone through with `model`.
    pub fn set_complete(&self, model: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE search_models SET complete = 1 WHERE id = ?1",
            [model],
        )?;
        Ok(())
    }

    /// Deletes some of `model`'s vectors, those of the events after `after`, and says after which event to go on; `None`
    /// once they and the model are gone.
    pub fn drop_model(&mut self, model: i64, after: i64) -> Result<Option<i64>, StoreError> {
        // Found by reading alone, which may go through many rows of other models: the write lock is held only to delete.
        let events: Vec<i64> = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT incident FROM search_vectors
                 WHERE incident > ?1 AND model = ?2 ORDER BY incident LIMIT ?3",
            )?
            .query_map(params![after, model, DROP], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let Some(&upto) = events.last() else {
            (self.conn).execute("DELETE FROM search_models WHERE id = ?1", [model])?;
            return Ok(None);
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut delete =
                tx.prepare_cached("DELETE FROM search_vectors WHERE incident = ?1 AND model = ?2")?;
            for event in events {
                delete.execute([event, model])?;
            }
        }
        tx.commit()?;
        Ok(Some(upto))
    }

    /// The newest event before `from`, and not from before `floor_us`, whose current picture has no vectors of `model`:
    /// one that has ended, or been open for a minute. It looks at a few hundred events at a time.
    pub fn next(
        &self,
        model: i64,
        from: Place,
        floor_us: Us,
        now_us: Us,
    ) -> Result<Step, StoreError> {
        let mut read = self.conn.prepare_cached(NEWEST_FIRST)?;
        let mut rows = read.query(params![model, from.start_us, from.id, floor_us])?;
        let mut at = from;
        for _ in 0..STEP {
            let Some(row) = rows.next()? else {
                return Ok(Step {
                    missing: None,
                    at,
                    end: true,
                });
            };
            at = Place {
                id: row.get(0)?,
                start_us: row.get(1)?,
            };
            let settled = row.get::<_, Option<Us>>(2)?.is_some()
                || at.start_us <= now_us.saturating_sub(OPEN_FOR_US);
            if settled && row.get::<_, bool>(6)? {
                let missing = Some(Missing {
                    incident: at.id,
                    snapshot: row.get(4)?,
                    uuid: uuid(row, 3)?,
                    picture: uuid(row, 5)?,
                });
                return Ok(Step {
                    missing,
                    at,
                    end: false,
                });
            }
        }
        Ok(Step {
            missing: None,
            at,
            end: false,
        })
    }

    /// How many events before `from` [`SearchStore::next`] would still find.
    pub fn waiting(&self, model: i64, from: Place, now_us: Us) -> Result<u64, StoreError> {
        let sql = "SELECT count(*) FROM incidents i
             JOIN runs r ON r.id = i.run
             JOIN snapshots s ON s.uuid = i.snapshot_uuid
             WHERE (i.start_us, i.id) < (?2, ?3) AND r.kind = 'live'
               AND (i.end_us IS NOT NULL OR i.start_us <= ?4)
               AND NOT EXISTS (SELECT 1 FROM search_vectors v
                   WHERE v.incident = i.id AND v.model = ?1 AND v.snapshot = s.id)";
        let settled = now_us.saturating_sub(OPEN_FOR_US);
        let count: i64 = self
            .conn
            .prepare_cached(sql)?
            .query_row(params![model, from.start_us, from.id, settled], |r| {
                r.get(0)
            })?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Stores the vectors of `event`'s picture in place of any `model` had for it: the crop's or whole picture's first,
    /// then the objects' own. None at all records that the picture could not be read, so it isn't tried again. An event
    /// that was deleted meanwhile is left alone.
    pub fn put(
        &mut self,
        event: &Missing,
        model: i64,
        vectors: &[Vec<i8>],
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let there: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM incidents WHERE id = ?1 AND uuid = ?2)",
            params![event.incident, event.uuid.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        if !there {
            return Ok(());
        }
        tx.prepare_cached("DELETE FROM search_vectors WHERE incident = ?1 AND model = ?2")?
            .execute(params![event.incident, model])?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO search_vectors(incident, model, part, snapshot, norm, v)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let nothing = [Vec::new()];
            let vectors = if vectors.is_empty() {
                &nothing
            } else {
                vectors
            };
            for (part, v) in (0i64..).zip(vectors) {
                let norm: i64 = v.iter().map(|n| i64::from(*n).pow(2)).sum();
                let bytes: Vec<u8> = v.iter().map(|n| n.cast_unsigned()).collect();
                insert.execute(params![
                    event.incident,
                    model,
                    part,
                    event.snapshot,
                    norm,
                    bytes
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// The direction to look in: one vector, or each of an event's.
#[derive(Clone, Debug)]
pub struct Want {
    numbers: Vec<i16>,
    norm: f32,
}

impl Want {
    /// The direction of `vector`; `None` for one of only zeros.
    pub fn new(vector: &[f32]) -> Option<Want> {
        let most = vector.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        if !most.is_finite() || most <= 0.0 {
            return None;
        }
        // 4096 numbers of up to 2047 times 127 stay inside an i32.
        let numbers: Vec<i16> = vector
            .iter()
            .map(|v| (v / most * 2047.0).round() as i16)
            .collect();
        let norm = numbers.iter().map(|n| f32::from(*n).powi(2)).sum::<f32>();
        Some(Want {
            numbers,
            norm: norm.sqrt(),
        })
    }

    /// The cosine between this and a stored vector whose squares add up to `norm`; `None` for one of another length.
    fn score(&self, v: &[u8], norm: i64) -> Option<f32> {
        if v.len() != self.numbers.len() || norm <= 0 {
            return None;
        }
        let dot: i32 = self
            .numbers
            .iter()
            .zip(v)
            .map(|(a, b)| i32::from(*a) * i32::from(b.cast_signed()))
            .sum();
        Some(dot as f32 / (self.norm * (norm as f32).sqrt()))
    }
}

/// What to find.
#[derive(Clone, Debug)]
pub struct SearchQuery {
    /// Which events may be found, as [`StoreReader::incidents`] takes it, but for its order, limit and cursor.
    pub events: IncidentQuery,
    /// The model whose vectors are looked through ([`StoredModel::id`]).
    pub model: i64,
    /// What to be near to. An event counts by its best vector for any of these.
    pub wants: Vec<Want>,
    /// An event to leave out: the one the others are to be like.
    pub but: Option<Uuid>,
    /// The lowest score to be found with.
    pub cut_off: f32,
    /// The most events to return.
    pub most: usize,
}

/// An event as [`StoreReader::searched_event`] finds it.
#[derive(Clone, Debug)]
pub struct SearchedEvent {
    /// Its camera.
    pub camera: String,
    /// Its vectors; none when it has no picture, or that isn't done yet.
    pub wants: Vec<Want>,
}

/// The best events so far, best first; of two that score the same, the newer row first.
struct Best {
    found: Vec<(f32, i64)>,
    most: usize,
}

impl Best {
    fn offer(&mut self, score: f32, id: i64) {
        let better = |e: &(f32, i64)| e.0.total_cmp(&score).then(e.1.cmp(&id)).is_gt();
        if self.found.len() >= self.most && self.found.last().is_none_or(better) {
            return;
        }
        let at = self.found.partition_point(better);
        self.found.insert(at, (score, id));
        self.found.truncate(self.most);
    }
}

impl StoreReader {
    /// The events nearest to what `query` wants, best first, with their scores: at most `query.most` of those that reach
    /// its cut-off. The events its filters allow are picked first, and only their vectors are looked at.
    pub fn search(&self, query: &SearchQuery) -> Result<Vec<(Uuid, f32)>, StoreError> {
        self.with_read_tx(|tx| {
            let mut allowed = matching_incidents(tx, &query.events)?;
            allowed.sort_unstable();
            if let Some(but) = query.but {
                let id: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM incidents WHERE uuid = ?1",
                        [but.as_bytes().as_slice()],
                        |r| r.get(0),
                    )
                    .optional()?;
                allowed.retain(|a| Some(*a) != id);
            }
            let (Some(&first), Some(&last)) = (allowed.first(), allowed.last()) else {
                return Ok(Vec::new());
            };
            let mut best = Best {
                found: Vec::new(),
                most: query.most,
            };
            let score = |row: &rusqlite::Row<'_>| -> Result<Option<f32>, StoreError> {
                let norm = row.get(1)?;
                let v = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
                let scores = query.wants.iter().filter_map(|w| w.score(v, norm));
                Ok(scores.max_by(f32::total_cmp))
            };
            let mut offer = |id: i64, score: Option<f32>| {
                if let Some(score) = score.filter(|s| *s >= query.cut_off) {
                    best.offer(score, id);
                }
            };
            let wanted = i64::try_from(allowed.len()).unwrap_or(i64::MAX);
            if wanted.saturating_mul(SPARSE) < last.saturating_sub(first) {
                let mut read = tx.prepare_cached(
                    "SELECT incident, norm, v FROM search_vectors WHERE incident = ?1 AND model = ?2",
                )?;
                for id in allowed {
                    let mut rows = read.query([id, query.model])?;
                    let mut top = None;
                    while let Some(row) = rows.next()? {
                        top = score(row)?.into_iter().chain(top).max_by(f32::total_cmp);
                    }
                    offer(id, top);
                }
            } else {
                // Both in the events' order: one goes along the other.
                let mut read = tx.prepare_cached(
                    "SELECT incident, norm, v FROM search_vectors
                     WHERE incident BETWEEN ?1 AND ?2 AND model = ?3 ORDER BY incident",
                )?;
                let mut rows = read.query([first, last, query.model])?;
                let mut allowed = allowed.into_iter().peekable();
                let mut current: (i64, Option<f32>) = (first, None);
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    while allowed.next_if(|a| *a < id).is_some() {}
                    if allowed.peek() != Some(&id) {
                        continue;
                    }
                    if id != current.0 {
                        offer(current.0, current.1);
                        current = (id, None);
                    }
                    let best = score(row)?.into_iter().chain(current.1);
                    current.1 = best.max_by(f32::total_cmp);
                }
                offer(current.0, current.1);
            }
            let mut read = tx.prepare_cached("SELECT uuid FROM incidents WHERE id = ?1")?;
            best.found
                .into_iter()
                .map(|(score, id)| Ok((read.query_row([id], |r| uuid(r, 0))?, score)))
                .collect()
        })
    }

    /// The event `id` with its vectors of `model`; `None` when there is no such event.
    pub fn searched_event(
        &self,
        id: Uuid,
        model: i64,
    ) -> Result<Option<SearchedEvent>, StoreError> {
        self.with_read_tx(|tx| {
            let found: Option<(i64, String)> = tx
                .prepare_cached("SELECT id, camera FROM incidents WHERE uuid = ?1")?
                .query_row([id.as_bytes().as_slice()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((row, camera)) = found else {
                return Ok(None);
            };
            let mut read = tx.prepare_cached(
                "SELECT v FROM search_vectors WHERE incident = ?1 AND model = ?2 ORDER BY part",
            )?;
            let vectors = read
                .query_map([row, model], |r| r.get::<_, Vec<u8>>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let numbers = |v: &Vec<u8>| -> Vec<f32> {
                v.iter().map(|b| f32::from(b.cast_signed())).collect()
            };
            Ok(Some(SearchedEvent {
                camera,
                wants: (vectors.iter())
                    .filter_map(|v| Want::new(&numbers(v)))
                    .collect(),
            }))
        })
    }

    /// The boxes stored with the snapshot `id`, as JSON; `None` for an unknown one.
    pub fn snapshot_boxes(&self, id: Uuid) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT boxes FROM snapshots WHERE uuid = ?1")?
            .query_row([id.as_bytes().as_slice()], |r| r.get(0))
            .optional()?)
    }
}

fn uuid(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Uuid> {
    let bytes: Vec<u8> = row.get(at)?;
    Uuid::from_slice(&bytes).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(at, rusqlite::types::Type::Blob, Box::new(e))
    })
}
