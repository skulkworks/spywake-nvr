//! Per-stream counters make a runtime budget edit independent of archive size.
//!
//! The same triggers keep a copy of each stream's bytes in the index itself, `main.stream_bytes`,
//! so the status's per-stream figures are read on a connection of their own ([`crate::Archive::stream_bytes`])
//! and never through the archive's. It is a derived copy, emptied and filled again from the segments at every open, so
//! it needs no index version: an older server leaves it as it is, and the next open makes it right.
use super::*;

pub(super) fn initialize(db: &Connection, config: &Config) -> Result<u64> {
    create(db)?;
    for (name, policy) in &config.retention {
        let age = policy
            .days
            .map(|days| i64::from(days).saturating_mul(86_400_000_000));
        set(db, name, age, policy.bytes.map(i64::try_from).transpose()?)?;
    }
    mark_removing(db, &config.removing)?;
    Ok(db
        .query_row("SELECT coalesce(sum(used),0) FROM limits", [], |r| {
            r.get::<_, i64>(0)
        })?
        .try_into()?)
}

/// The `limits` table the clean-up chooses by ([`super::select::next`]): one row for each stream the segments hold,
/// with its bytes and those of its sound, kept by triggers as segments are written and deleted, and no limit until one is set.
pub(crate) fn create(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TEMP TABLE limits(stream TEXT PRIMARY KEY,age_us INTEGER,budget INTEGER,used INTEGER NOT NULL DEFAULT 0,
            removing INTEGER NOT NULL DEFAULT 0);
        INSERT INTO limits(stream,used) SELECT stream,sum(bytes) FROM
            (SELECT stream,bytes FROM segments UNION ALL SELECT stream,bytes FROM sounds) GROUP BY stream;
        CREATE TABLE IF NOT EXISTS main.stream_bytes(stream TEXT PRIMARY KEY,used INTEGER NOT NULL) WITHOUT ROWID;
        DELETE FROM main.stream_bytes;
        INSERT INTO main.stream_bytes(stream,used) SELECT stream,used FROM limits;
        CREATE TEMP TRIGGER limit_insert AFTER INSERT ON main.segments BEGIN
            INSERT INTO limits(stream,used) VALUES(NEW.stream,NEW.bytes)
                ON CONFLICT(stream) DO UPDATE SET used=used+NEW.bytes;
            INSERT INTO main.stream_bytes(stream,used) VALUES(NEW.stream,NEW.bytes)
                ON CONFLICT(stream) DO UPDATE SET used=used+NEW.bytes;
        END;
        CREATE TEMP TRIGGER limit_update AFTER UPDATE OF bytes ON main.segments BEGIN
            UPDATE limits SET used=used+NEW.bytes-OLD.bytes WHERE stream=NEW.stream;
            UPDATE main.stream_bytes SET used=used+NEW.bytes-OLD.bytes WHERE stream=NEW.stream;
        END;
        CREATE TEMP TRIGGER limit_delete AFTER DELETE ON main.segments BEGIN
            UPDATE limits SET used=used-OLD.bytes WHERE stream=OLD.stream;
            UPDATE main.stream_bytes SET used=used-OLD.bytes WHERE stream=OLD.stream;
        END;
        CREATE TEMP TRIGGER limit_sound_insert AFTER INSERT ON main.sounds BEGIN
            UPDATE limits SET used=used+NEW.bytes WHERE stream=NEW.stream;
            UPDATE main.stream_bytes SET used=used+NEW.bytes WHERE stream=NEW.stream;
        END;
        CREATE TEMP TRIGGER limit_sound_update AFTER UPDATE OF bytes ON main.sounds BEGIN
            UPDATE limits SET used=used+NEW.bytes-OLD.bytes WHERE stream=NEW.stream;
            UPDATE main.stream_bytes SET used=used+NEW.bytes-OLD.bytes WHERE stream=NEW.stream;
        END;
        CREATE TEMP TRIGGER limit_sound_delete AFTER DELETE ON main.sounds BEGIN
            UPDATE limits SET used=used-OLD.bytes WHERE stream=OLD.stream;
            UPDATE main.stream_bytes SET used=used-OLD.bytes WHERE stream=OLD.stream;
        END;
    ")?;
    Ok(())
}

/// Sets one stream's age limit in microseconds and its byte budget, `None` for none.
fn set(db: &Connection, stream: &str, age: Option<i64>, bytes: Option<i64>) -> Result<()> {
    db.execute(
        "INSERT INTO limits(stream,age_us,budget) VALUES(?,?,?)
        ON CONFLICT(stream) DO UPDATE SET age_us=excluded.age_us,budget=excluded.budget",
        params![stream, age, bytes],
    )?;
    Ok(())
}

/// Sets one stream's age limit in microseconds and its byte budget as a configuration gives them, zero for none.
pub(crate) fn set_limits(db: &Connection, stream: &str, age_us: u64, bytes: u64) -> Result<()> {
    let age = i64::try_from(age_us)?;
    let bytes = i64::try_from(bytes)?;
    set(
        db,
        stream,
        (age != 0).then_some(age),
        (bytes != 0).then_some(bytes),
    )
}

/// Marks the `main` and `sub` streams of each archive name as removing. Never unmarked.
fn mark_removing(db: &Connection, names: &std::collections::BTreeSet<String>) -> Result<()> {
    for name in names {
        for kind in ["main", "sub"] {
            db.execute(
                "INSERT INTO limits(stream,removing) VALUES(?,1) ON CONFLICT(stream) DO UPDATE SET removing=1",
                [format!("{name}/{kind}")],
            )?;
        }
    }
    Ok(())
}

impl Store {
    pub(crate) fn set_removing(
        &mut self,
        names: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        mark_removing(&self.db, names)?;
        if !names.is_subset(&self.sound_removed) {
            self.sound_removed = Arc::new(&*self.sound_removed | names);
            self.sound_due = true;
        }
        Ok(())
    }
    pub(in crate::store) fn has_limits(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM limits WHERE age_us IS NOT NULL OR budget IS NOT NULL)",
            [],
            |r| r.get(0),
        )?)
    }
    pub(crate) fn set_stream_limits(
        &mut self,
        stream: &str,
        age_us: u64,
        bytes: u64,
    ) -> Result<()> {
        set_limits(&self.db, stream, age_us, bytes)?;
        self.next_age_check = Instant::now();
        Ok(())
    }
}

impl crate::Archive {
    /// Replace one stream's maximum age in microseconds and byte budget. Zero disables the corresponding limit.
    pub fn set_stream_limits(
        &self,
        key: &sw_media::StreamKey,
        age_us: u64,
        bytes: u64,
    ) -> Result<()> {
        self.core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .set_stream_limits(&key.to_string(), age_us, bytes)
    }
    /// Mark removed cameras' archive names as removing: their `main` and `sub` streams are
    /// pruned before any other footage, 8 segments a maintenance pass, until none are left. A name stays removing.
    pub fn set_removing(&self, names: &std::collections::BTreeSet<String>) -> Result<()> {
        self.core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .set_removing(names)
    }
    /// Set the location's free-space reserve in bytes. The recorder also maintains its adaptive reserve.
    pub fn set_free_space_reserve(&self, bytes: u64) -> Result<()> {
        self.core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .configured_reserve = bytes;
        Ok(())
    }
    /// Set or clear the location's aggregate footage byte cap. The next retention pass uses the new value.
    pub fn set_quota_bytes(&self, bytes: Option<u64>) -> Result<()> {
        self.core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .quota_bytes = bytes;
        Ok(())
    }
    /// Drain and seal one writer, commit its index and retire the handle. A subsequent writer call reopens just this stream.
    pub fn close_writer(&mut self, key: &sw_media::StreamKey) -> Result<()> {
        let (lane, worker) = self
            .lanes
            .remove(&key.to_string())
            .ok_or(Error::State("unknown storage lane"))?;
        lane.drain();
        worker
            .join()
            .map_err(|_| Error::State("storage worker panicked"))?
    }
    /// [`Archive::close_writer`], waiting at most `wait` for the writer to drain: `Ok(true)` once it is sealed
    /// and joined; `Ok(false)` while its worker is still in a call that has not answered (a drive that does not
    /// answer). The worker then finishes whatever it was given once the drive answers, and the shutdown waits for it.
    /// Until it has, the stream stays reserved: [`Archive::writer`] refuses it, so one stream never has two workers.
    pub fn close_writer_within(
        &mut self,
        key: &sw_media::StreamKey,
        wait: std::time::Duration,
    ) -> Result<bool> {
        self.reap_closing();
        let name = key.to_string();
        let (lane, worker) = self
            .lanes
            .remove(&name)
            .ok_or(Error::State("unknown storage lane"))?;
        lane.drain();
        let deadline = std::time::Instant::now() + wait;
        while !worker.is_finished() {
            if std::time::Instant::now() >= deadline {
                self.closing.insert(name, worker);
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        worker
            .join()
            .map_err(|_| Error::State("storage worker panicked"))??;
        Ok(true)
    }
    /// Starts closing the stream's writer without waiting for it: its queue drains and its worker joins the closing
    /// set, which reserves the stream until [`Archive::join_closed_writer`] or a later reap finds it ended. A caller
    /// closing several writers starts them all, then waits for them together within one deadline.
    pub fn begin_close_writer(&mut self, key: &sw_media::StreamKey) -> Result<()> {
        self.reap_closing();
        let name = key.to_string();
        let (lane, worker) = self
            .lanes
            .remove(&name)
            .ok_or(Error::State("unknown storage lane"))?;
        lane.drain();
        self.closing.insert(name, worker);
        Ok(())
    }
    /// Joins the stream's closing writer once it has ended, giving its error: `Ok(true)` when no writer of the stream
    /// is closing any more, `Ok(false)` while it is still in a call.
    pub fn join_closed_writer(&mut self, key: &sw_media::StreamKey) -> Result<bool> {
        let name = key.to_string();
        match self.closing.get(&name) {
            None => Ok(true),
            Some(worker) if worker.is_finished() => {
                let worker = self
                    .closing
                    .remove(&name)
                    .ok_or(Error::State("unknown storage lane"))?;
                worker
                    .join()
                    .map_err(|_| Error::State("storage worker panicked"))??;
                Ok(true)
            }
            Some(_) => Ok(false),
        }
    }
    /// Whether the stream has a writer alive on this archive: active, or closing and still in a call.
    /// The engine asks every archive it holds, retiring ones included, before it starts a stream's writer anywhere.
    pub fn stream_alive(&mut self, key: &sw_media::StreamKey) -> bool {
        self.reap_closing();
        let name = key.to_string();
        self.lanes.contains_key(&name) || self.closing.contains_key(&name)
    }
    /// Joins writers closed late ([`Archive::close_writer_within`]) that have since ended; how many are still running.
    pub fn closing_writers(&mut self) -> usize {
        self.reap_closing();
        self.closing.len()
    }
    /// Whether the stream's writer closed late and its worker is still running ([`Archive::close_writer_within`]).
    pub fn stream_closing(&mut self, key: &sw_media::StreamKey) -> bool {
        self.reap_closing();
        self.closing.contains_key(&key.to_string())
    }
    pub(crate) fn reap_closing(&mut self) {
        let ended: Vec<String> = self
            .closing
            .iter()
            .filter(|(_, w)| w.is_finished())
            .map(|(name, _)| name.clone())
            .collect();
        for name in ended {
            if let Some(worker) = self.closing.remove(&name) {
                // A late writer's error was the drive's; the location's status already reports it.
                let _ = worker.join();
            }
        }
    }
}

/// Indexed bytes by stream from `stream_bytes`, the copy of the counters kept in the index, on any connection to it:
/// one row per stream, so cheap to read every second. Streams with none are left out.
pub(crate) fn stream_bytes(db: &Connection) -> Result<std::collections::BTreeMap<String, u64>> {
    let mut q = db.prepare_cached("SELECT stream,used FROM stream_bytes WHERE used>0")?;
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut out = std::collections::BTreeMap::new();
    for row in rows {
        let (stream, used) = row?;
        out.insert(stream, u64::try_from(used)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::{
        Archive, index,
        tests::{params, setup},
    };
    use sw_media::{AccessUnit, StreamKey, StreamKind, UnitSink};

    #[test]
    fn close_commits_one_lane_and_peer_keeps_writing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup(dir.path());
        let mut archive = Archive::open(cfg.clone()).unwrap();
        let a = StreamKey::new("a", StreamKind::Main).unwrap();
        let b = StreamKey::new("b", StreamKind::Sub).unwrap();
        let first = archive.writer(&a, false).unwrap();
        let peer = archive.writer(&b, false).unwrap();
        let frame = |n: i64| AccessUnit {
            key: true,
            parameters: params(),
            data: vec![1; 64].into(),
            sequence: n as u64,
            camera_tick: 4500 * n,
            wall_us: 1_000_000 + 50_000 * n,
            arrival_us: 1_000_000 + 50_000 * n,
            nominal_ticks: 4500,
        };
        first.push(frame(1)).unwrap();
        peer.push(frame(1)).unwrap();
        archive.close_writer(&a).unwrap();
        assert!(first.push(frame(2)).is_err());
        let db = index::reader(&cfg.index).unwrap();
        let sealed: i64 = db
            .query_row(
                "SELECT count(*) FROM segments WHERE stream='a/main' AND clean=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sealed, 1);
        archive.set_stream_limits(&a, 3_601_123_456, 1024).unwrap();
        archive.set_free_space_reserve(2048).unwrap();
        let core = archive.core.lock().unwrap();
        assert_eq!(core.configured_reserve, 2048);
        let limits: (i64, i64, i64) = core
            .db
            .query_row(
                "SELECT age_us,budget,used FROM limits WHERE stream='a/main'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((limits.0, limits.1), (3_601_123_456, 1024));
        assert!(limits.2 > 0);
        drop(core);
        peer.push(frame(2)).unwrap();
        let next = archive.writer(&a, true).unwrap();
        next.push(frame(3)).unwrap();
        archive.shutdown().unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM frames", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4
        );
    }

    #[test]
    fn set_quota_bytes_prunes_on_next_pass_and_clears_with_none() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup(dir.path());
        let day = dir.path().join("gate/main/2026-12-13");
        std::fs::create_dir_all(&day).unwrap();
        for name in ["s1.mp4", "s2.mp4", "s3.mp4"] {
            std::fs::write(day.join(name), b"x").unwrap();
        }
        let mut archive = Archive::open(cfg).unwrap();
        {
            let mut core = archive.core.lock().unwrap();
            for (i, name) in ["s1.mp4", "s2.mp4", "s3.mp4"].into_iter().enumerate() {
                let wall = (i as i64 + 1) * 4_000_000_000;
                core.db
                    .execute(
                        "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('gate/main',?,?,0,100,1,?)",
                        rusqlite::params![format!("gate/main/2026-12-13/{name}"), wall, wall + 100],
                    )
                    .unwrap();
            }
            core.total = 300;
        }
        // With no cap, a maintenance pass prunes nothing.
        crate::store::maintain(&archive.core).unwrap();
        assert_eq!(archive.status().unwrap().used_bytes, 300);

        // Lowering the cap on the open archive prunes oldest sealed segments on the next pass.
        archive.set_quota_bytes(Some(200)).unwrap();
        crate::store::maintain(&archive.core).unwrap();
        assert_eq!(archive.status().unwrap().used_bytes, 200);
        assert!(!day.join("s1.mp4").exists());
        assert!(day.join("s2.mp4").exists());
        assert!(day.join("s3.mp4").exists());

        // Clearing the cap to None stops further cap pruning even with older sealed segments left.
        archive.set_quota_bytes(None).unwrap();
        crate::store::maintain(&archive.core).unwrap();
        assert_eq!(archive.status().unwrap().used_bytes, 200);
        assert!(day.join("s2.mp4").exists());
        assert!(day.join("s3.mp4").exists());

        archive.shutdown().unwrap();
    }
}
