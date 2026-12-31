//! `backup.sqlite`: what waits and what was copied, for each place. It is the server's own record of the files it wrote, so
//! nothing it doesn't list is ever deleted.
//!
//! A copy is `waiting`, then `copying` until its files are where they belong, then `stored`. One whose footage was deleted
//! here first is `missed`, and one cleared from the place, or never copied because the place holds only newer ones, is
//! `cleared`. A row outlives its copy while the event is still here, so it isn't copied again.
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use std::{collections::HashSet, path::Path, time::Duration};

type Result<T> = rusqlite::Result<T>;

const DAY_US: i64 = 86_400_000_000;
/// How long missed events are told of, and a finished row is kept once its event is gone from here.
pub const REMEMBERED_US: i64 = 30 * DAY_US;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS places(
    place TEXT PRIMARY KEY,          -- the place's ID in the configuration
    mark TEXT UNIQUE,                -- the random ID written into the folder the server made; none while a new one is to be
    parent TEXT NOT NULL,            -- the folder the owner chose
    name TEXT NOT NULL,              -- the server's folder in it
    on_system INTEGER NOT NULL,      -- it was made on the disk the computer starts from
    clock_us INTEGER NOT NULL DEFAULT 0 -- the time that copies age by
);
CREATE TABLE IF NOT EXISTS copies(
    id INTEGER PRIMARY KEY,
    place TEXT NOT NULL,
    event TEXT NOT NULL,             -- the event's ID
    camera TEXT NOT NULL,
    start_us INTEGER NOT NULL,
    end_us INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('waiting','copying','stored','missed','cleared')),
    queued_us INTEGER NOT NULL,
    changed_us INTEGER NOT NULL,     -- when it got its state
    next_us INTEGER NOT NULL DEFAULT 0, -- not tried before this
    tries INTEGER NOT NULL DEFAULT 0,
    folder TEXT,                     -- in the place: day/event
    bytes INTEGER NOT NULL DEFAULT 0,
    early INTEGER NOT NULL DEFAULT 0, -- cleared for room, not for age
    UNIQUE(place, event)
);
CREATE INDEX IF NOT EXISTS copies_state ON copies(place, state, start_us);
CREATE TABLE IF NOT EXISTS files(
    copy INTEGER NOT NULL REFERENCES copies(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    size INTEGER NOT NULL,
    sha256 BLOB NOT NULL CHECK(length(sha256)=32),
    stored_us INTEGER NOT NULL,
    PRIMARY KEY(copy, name)
) WITHOUT ROWID;
-- Since version 2, for online storage. A server from before leaves these alone.
CREATE TABLE IF NOT EXISTS online(
    copy INTEGER PRIMARY KEY REFERENCES copies(id) ON DELETE CASCADE,
    open INTEGER NOT NULL,           -- the event was still going on when last looked at
    data INTEGER NOT NULL DEFAULT 0, -- its data and picture: 1 once the first are listed, 2 once the last are
    small INTEGER NOT NULL DEFAULT 0, -- 1 once its whole small video is listed
    full INTEGER NOT NULL DEFAULT 0  -- the same for the full video
);
CREATE TABLE IF NOT EXISTS parts(
    id INTEGER PRIMARY KEY,
    copy INTEGER NOT NULL REFERENCES copies(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('details','picture','close-up','small','full')),
    n INTEGER NOT NULL,
    name TEXT NOT NULL,              -- in the event's folder in the bucket
    start_us INTEGER NOT NULL DEFAULT 0, -- the stretch of video in it
    end_us INTEGER NOT NULL DEFAULT 0,
    zero_us INTEGER NOT NULL DEFAULT 0, -- where the event's video begins, which its times count from
    tag TEXT NOT NULL DEFAULT '',    -- which picture it is
    stored_us INTEGER,               -- when the store said it has it; none until then, 0 when it was gone from here first
    size INTEGER NOT NULL DEFAULT 0, -- as stored, locked
    sha256 BLOB CHECK(sha256 IS NULL OR length(sha256)=32),
    locked_until_us INTEGER,         -- when the store's lock on it ends
    UNIQUE(copy, kind, n)
);
CREATE INDEX IF NOT EXISTS parts_unsent ON parts(copy) WHERE stored_us IS NULL;
CREATE TABLE IF NOT EXISTS stores(
    place TEXT PRIMARY KEY,
    tried TEXT NOT NULL,             -- the store and key that were tried out
    lock TEXT NOT NULL,              -- what was found, as JSON
    checked_us INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS keys(
    id INTEGER PRIMARY KEY,
    locks_to TEXT NOT NULL,          -- the half that locks; the other is the owner's alone
    made_us INTEGER NOT NULL
);
PRAGMA user_version=2;
";

mod online;
pub use online::{Kind, NewPart, Part, Sending};

/// An event as the queue takes it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Event {
    /// Its ID.
    pub id: String,
    /// Its camera's ID.
    pub camera: String,
    /// Its start and end, with what is recorded around it.
    pub start_us: i64,
    /// Exclusive.
    pub end_us: i64,
}

/// An event's copy at a place.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Copy {
    /// Its row.
    pub id: i64,
    /// The event.
    pub event: Event,
    /// The folder it is in, or was about to be put in.
    pub folder: Option<String>,
    /// The size of its files.
    pub bytes: u64,
}

/// A file the server wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    /// Its name in the event's folder.
    pub name: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its checksum.
    pub sha256: [u8; 32],
}

/// The server's folder at a place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    /// What its mark says.
    pub mark: String,
    /// The folder the owner chose.
    pub parent: String,
    /// Its name in there.
    pub name: String,
    /// Whether that is on the disk the computer starts from.
    pub on_system: bool,
}

/// A place's figures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Figures {
    /// Copies there, their size and how much time they cover.
    pub stored: u64,
    /// In bytes.
    pub stored_bytes: u64,
    /// Start of the oldest.
    pub oldest_us: Option<i64>,
    /// When the newest copy was finished, and its camera.
    pub last: Option<(i64, String)>,
    /// Events waiting, or being copied now.
    pub waiting: u64,
    /// About how much they come to, once there are copies to tell by.
    pub waiting_bytes: Option<u64>,
    /// When the one that waits longest was queued.
    pub waiting_since_us: Option<i64>,
    /// Events missed in the last 30 days, and when the newest of them began.
    pub missed: u64,
    /// See `missed`.
    pub missed_last_us: Option<i64>,
    /// Whether copies were cleared for room in the last day.
    pub cleared_early: bool,
    /// Copies there, among `stored`, of events that were deleted here before all of them was sent.
    pub partial: u64,
}

/// A connection to the queue. Each thread that uses it has its own.
pub struct Queue {
    db: Connection,
}

fn copy(row: &Row<'_>) -> Result<Copy> {
    Ok(Copy {
        id: row.get(0)?,
        event: Event {
            id: row.get(1)?,
            camera: row.get(2)?,
            start_us: row.get(3)?,
            end_us: row.get(4)?,
        },
        folder: row.get(5)?,
        bytes: unsigned(row.get(6)?),
    })
}

const COPY: &str = "SELECT id,event,camera,start_us,end_us,folder,bytes FROM copies";

fn unsigned(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Queue {
    /// Opens `backup.sqlite`, made when it isn't there.
    pub fn open(path: &Path) -> Result<Queue> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        tx.commit()?;
        Ok(Queue { db })
    }

    /// Adds the events the place doesn't have a row for. Returns how many were new.
    pub fn add(&mut self, place: &str, events: &[Event], now_us: i64) -> Result<usize> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut added = 0;
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO copies(place,event,camera,start_us,end_us,state,queued_us,changed_us)
                 VALUES(?1,?2,?3,?4,?5,'waiting',?6,?6)",
            )?;
            for e in events {
                added +=
                    insert.execute(params![place, e.id, e.camera, e.start_us, e.end_us, now_us])?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// The IDs of the events the place has a row for, of those from `from_us` on.
    pub fn known(&self, place: &str, from_us: i64) -> Result<HashSet<String>> {
        self.db
            .prepare_cached("SELECT event FROM copies WHERE place=? AND start_us>=?")?
            .query_map(params![place, from_us], |r| r.get(0))?
            .collect()
    }

    /// The events waiting at a place.
    pub fn waiting(&self, place: &str) -> Result<Vec<Copy>> {
        self.db
            .prepare_cached(&format!(
                "{COPY} WHERE place=? AND state='waiting' ORDER BY start_us DESC"
            ))?
            .query_map([place], copy)?
            .collect()
    }

    /// The event to copy next: the newest that waits and isn't put off.
    pub fn next(&self, place: &str, now_us: i64) -> Result<Option<Copy>> {
        self.db
            .prepare_cached(&format!(
                "{COPY} WHERE place=? AND state='waiting' AND next_us<=? ORDER BY start_us DESC,id DESC LIMIT 1"
            ))?
            .query_row(params![place, now_us], copy)
            .optional()
    }

    /// The copies that were being made when the server stopped.
    pub fn unfinished(&self, place: &str) -> Result<Vec<Copy>> {
        self.db
            .prepare_cached(&format!("{COPY} WHERE place=? AND state='copying'"))?
            .query_map([place], copy)?
            .collect()
    }

    /// The oldest copy there, of those from before `before_us`.
    pub fn oldest(&self, place: &str, before_us: i64) -> Result<Option<Copy>> {
        self.db
            .prepare_cached(&format!(
                "{COPY} WHERE place=? AND state='stored' AND start_us<? ORDER BY start_us,id LIMIT 1"
            ))?
            .query_row(params![place, before_us], copy)
            .optional()
    }

    /// A copy's files.
    pub fn files(&self, id: i64) -> Result<Vec<StoredFile>> {
        self.db
            .prepare_cached("SELECT name,size,sha256 FROM files WHERE copy=? ORDER BY name")?
            .query_map([id], |r| {
                Ok(StoredFile {
                    name: r.get(0)?,
                    size: unsigned(r.get(1)?),
                    sha256: r.get(2)?,
                })
            })?
            .collect()
    }

    fn set(&self, id: i64, state: &str, now_us: i64) -> Result<()> {
        self.db
            .prepare_cached("UPDATE copies SET state=?,changed_us=? WHERE id=?")?
            .execute(params![state, now_us, id])?;
        Ok(())
    }

    /// The copy is being made.
    pub fn begin(&self, id: i64, now_us: i64) -> Result<()> {
        self.set(id, "copying", now_us)
    }

    /// The copy's files are written and are about to become `folder`. What a restart goes by to tell whether they did.
    pub fn placing(
        &mut self,
        id: i64,
        folder: &str,
        files: &[StoredFile],
        now_us: i64,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM files WHERE copy=?", [id])?;
        let mut bytes = 0;
        for f in files {
            tx.execute(
                "INSERT INTO files VALUES(?,?,?,?,?)",
                params![id, f.name, signed(f.size), f.sha256.as_slice(), now_us],
            )?;
            bytes += f.size;
        }
        tx.execute(
            "UPDATE copies SET folder=?,bytes=? WHERE id=?",
            params![folder, signed(bytes), id],
        )?;
        tx.commit()
    }

    /// The copy is where it belongs.
    pub fn stored(&self, id: i64, now_us: i64) -> Result<()> {
        self.set(id, "stored", now_us)
    }

    /// The copy waits again, and isn't tried before `next_us`.
    pub fn wait(&mut self, id: i64, next_us: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM files WHERE copy=?", [id])?;
        tx.execute(
            "UPDATE copies SET state='waiting',folder=NULL,bytes=0,next_us=? WHERE id=?",
            params![next_us, id],
        )?;
        tx.commit()
    }

    /// The event couldn't be read here: it is put off for 10 s, then twice as long each time up to 5 minutes.
    pub fn put_off(&mut self, id: i64, now_us: i64) -> Result<()> {
        let tries: u32 = self.db.query_row(
            "UPDATE copies SET tries=min(tries+1,30) WHERE id=? RETURNING tries",
            [id],
            |r| r.get(0),
        )?;
        self.wait(id, now_us + super::place::pause(tries).as_micros() as i64)
    }

    /// The event's footage was deleted here before it was copied.
    pub fn missed(&self, id: i64, now_us: i64) -> Result<()> {
        self.set(id, "missed", now_us)
    }

    /// The copy is gone from the place, or won't be made; `early` when that was for room.
    pub fn cleared(&mut self, id: i64, early: bool, now_us: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM files WHERE copy=?", [id])?;
        tx.execute(
            "UPDATE copies SET state='cleared',changed_us=?,folder=NULL,bytes=0,early=? WHERE id=?",
            params![now_us, early, id],
        )?;
        tx.commit()
    }

    /// Takes a waiting event out of the queue: it isn't to be copied any more.
    pub fn drop_waiting(&self, id: i64) -> Result<()> {
        self.db
            .prepare_cached("DELETE FROM copies WHERE id=? AND state='waiting'")?
            .execute([id])?;
        Ok(())
    }

    /// Nothing the place had counts any more: its folder is gone and a new one is made.
    pub fn start_over(&mut self, place: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM copies WHERE place=? AND state<>'missed'",
            [place],
        )?;
        tx.execute("UPDATE places SET mark=NULL WHERE place=?", [place])?;
        tx.commit()
    }

    /// The folder the server made at a place.
    pub fn made(&self, place: &str) -> Result<Option<Made>> {
        self.db
            .prepare_cached(
                "SELECT mark,parent,name,on_system FROM places WHERE place=? AND mark IS NOT NULL",
            )?
            .query_row([place], |r| {
                Ok(Made {
                    mark: r.get(0)?,
                    parent: r.get(1)?,
                    name: r.get(2)?,
                    on_system: r.get(3)?,
                })
            })
            .optional()
    }

    /// Whether the place has had a folder on a disk of its own, not the one the computer starts from.
    pub fn had_disk(&self, place: &str) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM places WHERE place=? AND NOT on_system)",
            [place],
            |r| r.get(0),
        )
    }

    /// The place this server made the folder with this mark for.
    pub fn owner(&self, mark: &str) -> Result<Option<String>> {
        self.db
            .prepare_cached("SELECT place FROM places WHERE mark=?")?
            .query_row([mark], |r| r.get(0))
            .optional()
    }

    /// Lets events from `from_us` on that were cleared by their age be copied again: they are kept for longer now.
    pub fn bring_back(&self, place: &str, from_us: i64) -> Result<()> {
        self.db
            .prepare_cached(
                "DELETE FROM copies WHERE place=? AND state='cleared' AND NOT early AND start_us>=?",
            )?
            .execute(params![place, from_us])?;
        Ok(())
    }

    /// Records the place's folder. A folder this server made for a place that is gone since brings its copies along.
    pub fn set_made(&mut self, place: &str, made: &Made) -> Result<()> {
        let tx = self.db.transaction()?;
        let before: Option<String> = tx
            .query_row("SELECT place FROM places WHERE mark=?", [&made.mark], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(before) = before.filter(|b| b != place) {
            tx.execute(
                "DELETE FROM copies WHERE place=?1 AND event IN (SELECT event FROM copies WHERE place=?2)",
                [place, &before],
            )?;
            tx.execute("UPDATE copies SET place=? WHERE place=?", [place, &before])?;
            tx.execute("DELETE FROM places WHERE place=?", [&before])?;
        }
        tx.execute(
            "INSERT INTO places(place,mark,parent,name,on_system) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(place) DO UPDATE SET mark=?2,parent=?3,name=?4,on_system=?5",
            params![place, made.mark, made.parent, made.name, made.on_system],
        )?;
        tx.commit()
    }

    /// The time copies age by, after `ran` more of the server running. A computer whose clock jumps ahead by a year must not
    /// clear every copy, so this follows the clock no faster than twice as fast as time passes, and never ahead of it.
    pub fn clock(&self, place: &str, now_us: i64, ran: Duration) -> Result<i64> {
        let ran = i64::try_from(ran.as_micros()).unwrap_or(i64::MAX / 4);
        let clock: Option<i64> = self
            .db
            .prepare_cached(
                "UPDATE places SET clock_us=CASE WHEN clock_us=0 THEN ?2 ELSE max(clock_us,min(?2,clock_us+2*?3)) END
                 WHERE place=?1 RETURNING clock_us",
            )?
            .query_row(params![place, now_us, ran], |r| r.get(0))
            .optional()?;
        Ok(clock.unwrap_or(now_us).min(now_us))
    }

    /// Forgets finished rows of events that are gone from here for long. `here` holds the events the server still has.
    pub fn forget(&mut self, now_us: i64, here: &HashSet<String>) -> Result<()> {
        let tx = self.db.transaction()?;
        let old: Vec<(i64, String)> = tx
            .prepare(
                "SELECT id,event FROM copies WHERE state IN ('missed','cleared') AND changed_us<?",
            )?
            .query_map([now_us - REMEMBERED_US], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        for (id, _) in old.iter().filter(|(_, event)| !here.contains(event)) {
            tx.execute("DELETE FROM copies WHERE id=?", [id])?;
        }
        tx.commit()
    }

    /// The place's figures.
    pub fn figures(&self, place: &str, now_us: i64) -> Result<Figures> {
        let mut f = Figures::default();
        let mut covered = 0i64;
        self.db
            .prepare_cached(
                "SELECT count(*),coalesce(sum(bytes),0),min(start_us),coalesce(sum(end_us-start_us),0)
                 FROM copies WHERE place=? AND state='stored'",
            )?
            .query_row([place], |r| {
                f.stored = unsigned(r.get(0)?);
                f.stored_bytes = unsigned(r.get(1)?);
                f.oldest_us = r.get(2)?;
                covered = r.get(3)?;
                Ok(())
            })?;
        f.partial = self
            .db
            .prepare_cached(
                "SELECT count(*) FROM copies c WHERE place=? AND state='stored'
                 AND EXISTS(SELECT 1 FROM parts p WHERE p.copy=c.id AND p.stored_us=0)",
            )?
            .query_row([place], |r| r.get(0))
            .map(unsigned)?;
        f.last = self
            .db
            .prepare_cached(
                "SELECT changed_us,camera FROM copies WHERE place=? AND state='stored' ORDER BY changed_us DESC LIMIT 1",
            )?
            .query_row([place], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        self.db
            .prepare_cached(
                "SELECT count(*),min(queued_us),coalesce(sum(end_us-start_us),0)
                 FROM copies WHERE place=? AND state IN ('waiting','copying')",
            )?
            .query_row([place], |r| {
                f.waiting = unsigned(r.get(0)?);
                f.waiting_since_us = r.get(1)?;
                let time: i64 = r.get(2)?;
                f.waiting_bytes = (covered > 0)
                    .then(|| (time as f64 / covered as f64 * f.stored_bytes as f64) as u64);
                Ok(())
            })?;
        self.db
            .prepare_cached(
                "SELECT coalesce(sum(state='missed'),0),max(CASE WHEN state='missed' THEN start_us END),
                        coalesce(max(early AND changed_us>?3),0)
                 FROM copies WHERE place=?1 AND state IN ('missed','cleared') AND changed_us>?2",
            )?
            .query_row(
                params![place, now_us - REMEMBERED_US, now_us - DAY_US],
                |r| {
                    f.missed = unsigned(r.get(0)?);
                    f.missed_last_us = r.get(1)?;
                    f.cleared_early = r.get(2)?;
                    Ok(())
                },
            )?;
        Ok(f)
    }
}
