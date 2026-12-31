//! What a stretch of a camera's past is worked out again from: its tracks with every
//! stored sample, its events, the breaks no event goes on across, and the settings that were in force.

use rusqlite::{OptionalExtension, params};
use sw_geom::Us;

use crate::query::{load_track_zones, read_chunk_count, read_track_base};
use crate::{
    AnalysisStore, IncidentQuery, IncidentRecord, SampleRow, StoreError, StoreReader, TrackRecord,
    decode_chunk,
};

/// The close reasons after which live analysis starts again with nothing: whatever is seen next is another event.
const BREAK_REASONS: [&str; 3] = ["server_restart", "settings_changed", "analysis_failed"];

/// A server start, and the newest time anything was stored for before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restart {
    /// The newest time stored before the start, `None` when nothing was.
    pub last_us: Option<Us>,
    /// When the server started.
    pub started_us: Us,
}

/// The settings a camera was analysed with from a time on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsRow {
    /// From when they were in force.
    pub from_us: Us,
    /// The settings, as live analysis wrote them (JSON).
    pub settings: String,
}

/// One camera's stored tracks and events, whole, for the events that began in a range ([`StoreReader::day`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredDay {
    /// Every live track that could have been part of them, with its samples, in start order.
    pub tracks: Vec<(TrackRecord, Vec<SampleRow>)>,
    /// The stored events, of every kind live analysis finds, that began in the range, in start order.
    pub incidents: Vec<IncidentRecord>,
    /// Times after which live analysis started again with nothing, ascending.
    pub breaks: Vec<Us>,
    /// The settings in force at the start of the range and each change in it, ascending; empty where none was written.
    pub settings: Vec<SettingsRow>,
    /// The server's starts in the range, ascending, and the first one after it: the server may have been off until then.
    pub restarts: Vec<Restart>,
}

impl AnalysisStore {
    /// Notes that the server started at `now_us`, with the newest time the store holds anything for: called once at a
    /// start, before anything new is written. The lookups are index reads, one per camera.
    pub fn note_start(&mut self, now_us: Us) -> Result<(), StoreError> {
        let mut last: Option<Us> = None;
        for camera in self.cameras()? {
            for sql in [
                "SELECT max(last_us) FROM tracks WHERE camera = ?1",
                "SELECT max(at_us) FROM previews WHERE camera = ?1",
            ] {
                let newest: Option<Us> = self.conn.query_row(sql, [&camera], |r| r.get(0))?;
                last = last.max(newest);
            }
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO restarts(started_us, last_us) VALUES (?1, ?2)",
            params![now_us, last.map(|t| t.min(now_us))],
        )?;
        Ok(())
    }
}

impl StoreReader {
    /// The camera's events that began in `[from_us, to_us)` with everything they were made from, in one read
    /// transaction for the tracks. An event open across `from_us` belongs to the time before, but its tracks are read
    /// too, from where it began, so the grouping starts at a moment with nothing open.
    pub fn day(&self, camera: &str, from_us: Us, to_us: Us) -> Result<StoredDay, StoreError> {
        let mut out = StoredDay::default();
        if to_us <= from_us {
            return Ok(out);
        }
        let mut query = IncidentQuery {
            cameras: vec![camera.to_owned()],
            kinds: ["object", "motion", "left_object", "object_removed"]
                .map(str::to_owned)
                .to_vec(),
            start_us: Some(from_us),
            end_us: Some(to_us),
            ascending: true,
            ..IncidentQuery::default()
        };
        let mut found = Vec::new();
        loop {
            let (page, next) = self.incidents(&query)?;
            found.extend(page);
            match next {
                Some(cursor) => query.cursor = Some(cursor),
                None => break,
            }
        }
        // Where the grouping starts and ends: with no object event open, and with the last one that began in the range
        // over. Events split for their length are one activity, followed back to its start.
        let object = || found.iter().filter(|i| i.row.kind == "object");
        let mut lo = object()
            .map(|i| i.row.activity_start_us)
            .min()
            .map_or(from_us, |t| t.min(from_us));
        let hi = object()
            .map(|i| i.row.end_us.unwrap_or(i.row.activity_end_us))
            .max()
            .map_or(to_us, |t| t.max(to_us))
            .saturating_add(1_000_000);
        self.with_read_tx(|tx| {
            let mut before = tx.prepare_cached(
                "SELECT i.activity_start_us FROM incidents i JOIN runs r ON r.id = i.run
                 WHERE i.camera = ?1 AND i.start_us < ?2 AND i.start_us > ?2 - 86400000000 AND i.end_us = ?2
                   AND i.kind = 'object' AND i.end_reason = 'split' AND r.kind = 'live'",
            )?;
            while let Some(start) = before
                .query_row(params![camera, lo], |r| r.get::<_, Us>(0))
                .optional()?
            {
                lo = start;
            }

            let mut tracks = tx.prepare_cached(
                "SELECT t.id, t.uuid, t.run, t.camera, t.class, t.start_us, t.last_us, t.end_us,
                        t.end_reason, t.confirmed_us, t.moved_us, t.stationary_since_us,
                        t.max_confidence, t.samples, r.uuid, r.model, t.counted_us
                 FROM tracks t JOIN runs r ON r.id = t.run
                 WHERE t.camera = ?1 AND t.last_us >= ?2 AND t.start_us < ?3 AND r.kind = 'live'
                 ORDER BY t.start_us ASC, t.id ASC",
            )?;
            let mut chunks = tx.prepare_cached(
                "SELECT start_us, count, data FROM sample_chunks
                 WHERE track = ?1 AND start_us < ?2 ORDER BY start_us ASC",
            )?;
            let mut rows = tracks.query(params![camera, lo, hi])?;
            while let Some(row) = rows.next()? {
                let (id, mut record) = read_track_base(row)?;
                record.zones = load_track_zones(tx, id)?;
                let mut samples = Vec::with_capacity(record.row.samples as usize);
                let mut found = chunks.query(params![id, hi])?;
                while let Some(chunk) = found.next()? {
                    let data: Vec<u8> = chunk.get(2)?;
                    samples.extend(decode_chunk(
                        chunk.get(0)?,
                        read_chunk_count(chunk, 1)?,
                        &data,
                    )?);
                }
                samples.retain(|s| s.at_us < hi);
                out.tracks.push((record, samples));
            }

            let mut restarts = tx.prepare_cached(
                "SELECT started_us, last_us FROM restarts WHERE started_us >= ?1
                   AND started_us <= ifnull((SELECT min(started_us) FROM restarts WHERE started_us >= ?2), ?2)
                 ORDER BY started_us ASC",
            )?;
            let mut rows = restarts.query(params![lo, hi])?;
            while let Some(row) = rows.next()? {
                out.restarts.push(Restart {
                    started_us: row.get(0)?,
                    last_us: row.get(1)?,
                });
            }

            let mut settings = tx.prepare_cached(
                "SELECT s.from_us, s.settings FROM camera_settings s JOIN runs r ON r.id = s.run
                 WHERE s.camera = ?1 AND s.from_us < ?2 AND r.kind = 'live' ORDER BY s.from_us ASC",
            )?;
            let mut rows = settings.query(params![camera, to_us])?;
            while let Some(row) = rows.next()? {
                let next = SettingsRow {
                    from_us: row.get(0)?,
                    settings: row.get(1)?,
                };
                // Only the last of those from before the range is in force in it.
                if next.from_us <= from_us {
                    out.settings.clear();
                }
                out.settings.push(next);
            }
            Ok(())
        })?;
        // A break is told by the event it closed, also in a store from before the restarts were noted: the next thing
        // seen came after that event's last activity.
        out.breaks = out
            .restarts
            .iter()
            .map(|r| r.started_us)
            .filter(|&at| at < hi)
            .chain(
                object()
                    .filter(|i| {
                        i.row
                            .end_reason
                            .as_deref()
                            .is_some_and(|r| BREAK_REASONS.contains(&r))
                    })
                    .map(|i| i.row.activity_end_us.saturating_add(1)),
            )
            .collect();
        out.breaks.sort_unstable();
        out.breaks.dedup();
        found.retain(|i| i.row.activity_start_us >= from_us && i.row.activity_start_us < to_us);
        out.incidents = found;
        Ok(out)
    }

    /// The first time from `at_us` on that the camera's settings were written, with them, and every later change: what
    /// says whether a setting has been the same since. Oldest first, at most `limit`.
    pub fn settings_since(
        &self,
        camera: &str,
        at_us: Us,
        limit: u32,
    ) -> Result<Vec<SettingsRow>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT s.from_us, s.settings FROM camera_settings s JOIN runs r ON r.id = s.run
                 WHERE s.camera = ?1 AND s.from_us >= ?2 AND r.kind = 'live' ORDER BY s.from_us ASC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![camera, at_us, limit], |r| {
                Ok(SettingsRow {
                    from_us: r.get(0)?,
                    settings: r.get(1)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// The start of the camera's oldest stored event, `None` when it has none.
    pub fn oldest_event(&self, camera: &str) -> Result<Option<Us>, StoreError> {
        Ok(self.conn.query_row(
            "SELECT min(start_us) FROM incidents WHERE camera = ?1",
            [camera],
            |r| r.get(0),
        )?)
    }
}
