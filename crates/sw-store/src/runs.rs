//! Recorded runs per stream: maximal intervals of segments split only where the gap is over `CONTIGUITY_US`, so epoch
//! and format changes with no missing time stay inside one run. Triggers on `segments` (schema.sql) handle retention
//! deleting a run's first segment where they can prove the result equals a rebuild: the run was that segment alone, or
//! the next segment follows it in the same run without overlapping it. Any other change marks the stream dirty from its
//! time. `fold` rebuilds the dirty part inside the writer's own transaction. A reader that meets an unfolded part
//! applies the same computation in memory, so its answer never depends on when the writer commits.
//!
//! What keeps this equal to a rebuild: stored runs are a fold of segments that agree with the current ones before the
//! dirty start (a change at time t lowers the dirty start to t, and the fast path changes the stored run in step and
//! only where the next segment is before the dirty start). `recompute` resumes from the last stored run starting at or
//! before the dirty start only where that run's stored state covers exactly the segments before it.
use crate::playback::CONTIGUITY_US;
use rusqlite::{Connection, OptionalExtension, params};

/// One run: its exact start and exclusive end in Unix microseconds and the microseconds recorded inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// Start of the first segment.
    pub start: i64,
    /// Latest end of its segments.
    pub end: i64,
    /// Recorded time; less than `end - start` by the short gaps inside the run.
    pub recorded: i64,
}

/// A stored run with the state it had before its newest segment time, so extending that segment costs no scan.
#[derive(Clone, Copy)]
struct Stored {
    run: Run,
    last_wall: i64,
    prev_end: i64,
    prev_recorded: i64,
}
impl Stored {
    fn begin(wall: i64, end: i64) -> Self {
        Self {
            run: Run {
                start: wall,
                end,
                recorded: end - wall,
            },
            last_wall: wall,
            prev_end: wall,
            prev_recorded: 0,
        }
    }
    /// Add the next segment in (wall, id) order, or return false when a gap separates it.
    fn add(&mut self, wall: i64, end: i64) -> bool {
        if wall > self.run.end.saturating_add(CONTIGUITY_US) {
            return false;
        }
        if wall != self.last_wall {
            self.prev_end = self.run.end;
            self.prev_recorded = self.run.recorded;
            self.last_wall = wall;
        }
        self.run.recorded += (end - wall.max(self.run.end)).max(0);
        self.run.end = self.run.end.max(end);
        true
    }
}
fn stored(r: &rusqlite::Row) -> rusqlite::Result<Stored> {
    Ok(Stored {
        run: Run {
            start: r.get(0)?,
            end: r.get(1)?,
            recorded: r.get(2)?,
        },
        last_wall: r.get(3)?,
        prev_end: r.get(4)?,
        prev_recorded: r.get(5)?,
    })
}
const COLUMNS: &str = "start_us,end_us,recorded_us,last_wall,prev_end,prev_recorded";

/// Recompute a stream's runs from segment time `from`. Returns the start from which stored runs are replaced and the
/// runs that replace them. Only reads, so readers use it too.
fn recompute(db: &Connection, stream: &str, from: i64) -> rusqlite::Result<(i64, Vec<Stored>)> {
    let before = db
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM runs WHERE stream=? AND start_us<=? ORDER BY start_us DESC LIMIT 1"
        ))?
        .query_row(params![stream, from], stored)
        .optional()?;
    match before {
        None => Ok((from, scan(db, stream, from, None)?)),
        Some(r) if from > r.last_wall => Ok((r.run.start, scan(db, stream, from, Some(r))?)),
        // The usual case: the newest segment grew. Resume from the run as it was before that segment. The state before
        // the wall before that is not stored, so when nothing at `from` joins the run any more, scan it from its start.
        Some(r) if from == r.last_wall && r.run.start < from => {
            let resumed = Stored {
                run: Run {
                    start: r.run.start,
                    end: r.prev_end,
                    recorded: r.prev_recorded,
                },
                last_wall: r.run.start,
                prev_end: r.prev_end,
                prev_recorded: r.prev_recorded,
            };
            let runs = scan(db, stream, from, Some(resumed))?;
            if runs.first().is_some_and(|f| f.last_wall >= from) {
                Ok((r.run.start, runs))
            } else {
                Ok((r.run.start, scan(db, stream, r.run.start, None)?))
            }
        }
        Some(r) => Ok((r.run.start, scan(db, stream, r.run.start, None)?)),
    }
}

/// Continue `current` with every valid segment from wall `from` on, in (wall, id) order.
fn scan(
    db: &Connection,
    stream: &str,
    from: i64,
    mut current: Option<Stored>,
) -> rusqlite::Result<Vec<Stored>> {
    let mut runs = Vec::new();
    let mut q = db.prepare_cached(
        "SELECT wall,end_us FROM segments WHERE stream=? AND wall>=? AND +end_us>wall ORDER BY wall,id",
    )?;
    let mut rows = q.query(params![stream, from])?;
    while let Some(row) = rows.next()? {
        let (wall, end): (i64, i64) = (row.get(0)?, row.get(1)?);
        if !current.as_mut().is_some_and(|c| c.add(wall, end)) {
            runs.extend(current.take());
            current = Some(Stored::begin(wall, end));
        }
    }
    runs.extend(current);
    Ok(runs)
}

/// Rebuild every dirty stream inside the caller's transaction. A change before a stream's newest segment time counts as
/// a rewrite; retention trimming the start of a run on the fast path never reaches here.
pub(crate) fn fold(db: &Connection) -> rusqlite::Result<()> {
    let dirty = db
        .prepare_cached("SELECT stream,dirty_from FROM run_streams WHERE dirty_from IS NOT NULL")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (stream, from) in dirty {
        let (_, rewrites) = dirty_from(db, &stream)?;
        let (cutoff, runs) = recompute(db, &stream, from)?;
        db.prepare_cached("DELETE FROM runs WHERE stream=? AND start_us>=?")?
            .execute(params![stream, cutoff])?;
        let mut insert = db.prepare_cached(&format!(
            "INSERT INTO runs(stream,{COLUMNS}) VALUES(?,?,?,?,?,?,?)"
        ))?;
        for s in runs {
            insert.execute(params![
                stream,
                s.run.start,
                s.run.end,
                s.run.recorded,
                s.last_wall,
                s.prev_end,
                s.prev_recorded
            ])?;
        }
        db.prepare_cached("UPDATE run_streams SET dirty_from=NULL,rewrites=? WHERE stream=?")?
            .execute(params![i64::try_from(rewrites).unwrap_or(i64::MAX), stream])?;
    }
    Ok(())
}

/// Mark every stream dirty from its first segment, so the next fold builds all runs. Used by the schema upgrade.
pub(crate) fn rebuild(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "DELETE FROM runs;
         UPDATE run_streams SET dirty_from=NULL;
         INSERT INTO run_streams(stream,dirty_from)
             SELECT stream,min(wall) FROM segments WHERE end_us>wall GROUP BY stream
             ON CONFLICT(stream) DO UPDATE SET dirty_from=excluded.dirty_from;",
    )?;
    fold(db)
}

/// The stream's dirty start and its rewrite count, counting the unfolded change as the fold will.
fn dirty_from(db: &Connection, stream: &str) -> rusqlite::Result<(Option<i64>, u64)> {
    Ok(db
        .prepare_cached(
            "SELECT dirty_from,rewrites+coalesce(dirty_from<(SELECT last_wall FROM runs WHERE stream=?1
                 ORDER BY start_us DESC LIMIT 1),0) FROM run_streams WHERE stream=?1",
        )?
        .query_row([stream], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64))
        })
        .optional()?
        .unwrap_or((None, 0)))
}

/// Whether the stream has an unfolded part, which only the writer's own transaction can see.
pub(crate) fn dirty(db: &Connection, stream: &str) -> rusqlite::Result<bool> {
    Ok(dirty_from(db, stream)?.0.is_some())
}

/// Runs of a stream from the last one starting at or before `start` through the last one starting before `end`,
/// unclipped and oldest first. The first may end before `start`: the caller extends it with the writer's tail first.
pub(crate) fn overlapping(
    db: &Connection,
    stream: &str,
    start: i64,
    end: i64,
) -> rusqlite::Result<Vec<Run>> {
    // Stored runs count only before the dirty part's cutoff, so the one at or before `start` is looked for there.
    let (cutoff, rebuilt) = match dirty_from(db, stream)? {
        (Some(from), _) => recompute(db, stream, from)?,
        (None, _) => (i64::MAX, Vec::new()),
    };
    let mut runs = db
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM runs WHERE stream=?1 AND start_us<min(?3,?4)
             AND start_us>=coalesce((SELECT max(start_us) FROM runs WHERE stream=?1 AND start_us<=?2 AND start_us<?4),
                 -9223372036854775808)
             ORDER BY start_us"
        ))?
        .query_map(params![stream, start, end, cutoff], |r| Ok(stored(r)?.run))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !rebuilt.is_empty() {
        runs.extend(rebuilt.into_iter().map(|s| s.run));
        let first = runs.partition_point(|r| r.start <= start).saturating_sub(1);
        runs.drain(..first);
        runs.retain(|r| r.start < end);
    }
    Ok(runs)
}

/// What footage needs from the index: the earliest run start, the two newest runs (oldest first) and the rewrite count.
pub(crate) fn newest(
    db: &Connection,
    stream: &str,
) -> rusqlite::Result<(Option<i64>, Vec<Run>, u64)> {
    let (dirty, rewrites) = dirty_from(db, stream)?;
    let (cutoff, rebuilt) = match dirty {
        Some(from) => recompute(db, stream, from)?,
        None => (i64::MAX, Vec::new()),
    };
    let earliest: Option<i64> = db
        .prepare_cached("SELECT min(start_us) FROM runs WHERE stream=? AND start_us<?")?
        .query_row(params![stream, cutoff], |r| r.get(0))?;
    let mut runs = db
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM runs WHERE stream=? AND start_us<? ORDER BY start_us DESC LIMIT 2"
        ))?
        .query_map(params![stream, cutoff], |r| Ok(stored(r)?.run))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    runs.reverse();
    let earliest = earliest.or(rebuilt.first().map(|s| s.run.start));
    runs.extend(rebuilt.into_iter().map(|s| s.run));
    let skip = runs.len().saturating_sub(2);
    runs.drain(..skip);
    Ok((earliest, runs, rewrites))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Archive, index,
        tests::{params, setup, unit, wait},
    };
    use std::sync::Arc;
    use sw_media::{Parameters, StreamKey, StreamKind, UnitSink};

    /// Runs rebuilt from every segment: what the incrementally kept table must equal.
    pub(crate) fn reference(db: &Connection, stream: &str) -> Vec<Run> {
        let mut runs: Vec<Stored> = Vec::new();
        let mut q = db
            .prepare(
                "SELECT wall,end_us FROM segments WHERE stream=? AND end_us>wall ORDER BY wall,id",
            )
            .unwrap();
        let mut rows = q.query([stream]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            let (wall, end) = (r.get(0).unwrap(), r.get(1).unwrap());
            if !runs.last_mut().is_some_and(|c| c.add(wall, end)) {
                runs.push(Stored::begin(wall, end));
            }
        }
        runs.into_iter().map(|s| s.run).collect()
    }
    pub(crate) fn kept(db: &Connection, stream: &str) -> Vec<Run> {
        db.prepare("SELECT start_us,end_us,recorded_us FROM runs WHERE stream=? ORDER BY start_us")
            .unwrap()
            .query_map([stream], |r| {
                Ok(Run {
                    start: r.get(0)?,
                    end: r.get(1)?,
                    recorded: r.get(2)?,
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
    /// What every reader gets, before or after the fold: the same runs as a rebuild from every segment.
    fn check(db: &Connection, stream: &str) {
        let expected = reference(db, stream);
        assert_eq!(
            overlapping(db, stream, i64::MIN, i64::MAX).unwrap(),
            expected
        );
        let (earliest, newest_two, _) = newest(db, stream).unwrap();
        assert_eq!(earliest, expected.first().map(|r| r.start));
        assert_eq!(newest_two, expected[expected.len().saturating_sub(2)..]);
        // From any time inside a run or the gap after it, the run is the one at or before that time.
        for (i, r) in expected.iter().enumerate() {
            let after = expected
                .get(i + 1)
                .map_or(r.end + 10_000_000, |n| n.start - 1);
            for at in [r.start, r.end - 1, r.end, after] {
                assert_eq!(
                    overlapping(db, stream, at, at + 1).unwrap(),
                    [*r],
                    "at {at}"
                );
            }
        }
        if let Some(first) = expected.first() {
            assert_eq!(
                overlapping(db, stream, first.start - 1, first.start).unwrap(),
                []
            );
        }
    }
    /// Index a segment as recovery does, already ended (or not, with `end` None), and return its id.
    fn segment(db: &Connection, stream: &str, wall: i64, end: Option<i64>) -> i64 {
        static PATHS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = PATHS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        db.execute(
            "INSERT INTO segments(stream,path,wall,rtp,end_us) VALUES(?,?,?,0,?)",
            params![stream, format!("{stream}/{path}.mp4"), wall, end],
        )
        .unwrap();
        db.last_insert_rowid()
    }
    fn delete(db: &Connection, id: i64) {
        db.execute("DELETE FROM segments WHERE id=?", [id]).unwrap();
    }
    /// The stored table equals a rebuild after the fold, with no placeholder in it.
    fn folded(db: &Connection, stream: &str) {
        fold(db).unwrap();
        assert_eq!(kept(db, stream), reference(db, stream));
        let placeholders: i64 = db
            .query_row(
                "SELECT count(*) FROM runs WHERE last_wall=-9223372036854775808",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(placeholders, 0);
        check(db, stream);
    }
    fn run(start: i64, end: i64, recorded: i64) -> Run {
        Run {
            start,
            end,
            recorded,
        }
    }

    #[test]
    fn deleting_a_short_middle_segment_then_the_first_in_one_batch_keeps_the_run_right() {
        // S1, an S2 of at most 2,000 µs and S3 are contiguous, with a later run. Deleting S2 marks the
        // stream dirty at S2; deleting S1 then finds S3 next, which passes every other fast-path condition, so "not
        // dirty at or before the next wall" sends it down the slow path. The answer would be right without that
        // condition too: the fast path only moves the run's start to the next wall, at or after the dirty point, and
        // every reader and the fold recompute from the dirty point, replacing that run. The condition is a guard.
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        let s1 = segment(&tx, "a/main", 0, Some(60_000));
        let s2 = segment(&tx, "a/main", 60_000, Some(61_000));
        segment(&tx, "a/main", 61_000, Some(120_000));
        segment(&tx, "a/main", 200_000, Some(260_000));
        folded(&tx, "a/main");
        assert_eq!(
            kept(&tx, "a/main"),
            [run(0, 120_000, 120_000), run(200_000, 260_000, 60_000)]
        );
        delete(&tx, s2);
        check(&tx, "a/main");
        delete(&tx, s1);
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(
            kept(&tx, "a/main"),
            [run(61_000, 120_000, 59_000), run(200_000, 260_000, 60_000)]
        );
        tx.commit().unwrap();
    }

    #[test]
    fn one_delete_statement_removing_segments_at_several_walls_keeps_the_runs_right() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        for wall in [0, 60_000, 120_000, 180_000] {
            segment(&tx, "a/main", wall, Some(wall + 60_000));
        }
        for wall in [300_000, 360_000, 420_000] {
            segment(&tx, "a/main", wall, Some(wall + 60_000));
        }
        folded(&tx, "a/main");
        // The first run's first and third segments and the second run's newest, in one statement.
        let deleted = tx
            .execute(
                "DELETE FROM segments WHERE stream='a/main' AND wall IN (0,120000,420000)",
                [],
            )
            .unwrap();
        assert_eq!(deleted, 3);
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(
            kept(&tx, "a/main"),
            [
                run(60_000, 120_000, 60_000),
                run(180_000, 240_000, 60_000),
                run(300_000, 420_000, 120_000)
            ]
        );
        tx.commit().unwrap();
    }

    #[test]
    fn one_update_statement_changing_several_segments_keeps_the_runs_right() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        for wall in [0, 60_000, 120_000, 180_000, 240_000] {
            segment(&tx, "a/main", wall, Some(wall + 60_000));
        }
        folded(&tx, "a/main");
        // Every segment from 60 s on ends 10 s early: four holes in one statement.
        let changed = tx
            .execute(
                "UPDATE segments SET end_us=end_us-10000 WHERE stream='a/main' AND wall>=60000",
                [],
            )
            .unwrap();
        assert_eq!(changed, 4);
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(
            kept(&tx, "a/main"),
            [
                run(0, 110_000, 110_000),
                run(120_000, 170_000, 50_000),
                run(180_000, 230_000, 50_000),
                run(240_000, 290_000, 50_000)
            ]
        );
        tx.commit().unwrap();
    }

    #[test]
    fn an_interior_segments_end_shrinking_while_still_after_its_wall_splits_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        segment(&tx, "a/main", 0, Some(60_000));
        let s2 = segment(&tx, "a/main", 60_000, Some(120_000));
        segment(&tx, "a/main", 120_000, Some(180_000));
        folded(&tx, "a/main");
        tx.execute("UPDATE segments SET end_us=100000 WHERE id=?", [s2])
            .unwrap();
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(
            kept(&tx, "a/main"),
            [run(0, 100_000, 100_000), run(120_000, 180_000, 60_000)]
        );
        tx.commit().unwrap();
    }

    #[test]
    fn a_wall_moving_without_its_end_keeps_the_runs_right() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        segment(&tx, "a/main", 0, Some(60_000));
        let s2 = segment(&tx, "a/main", 60_000, Some(120_000));
        let s3 = segment(&tx, "a/main", 120_000, Some(180_000));
        folded(&tx, "a/main");
        // Later: a hole opens before the moved segment.
        tx.execute("UPDATE segments SET wall=90000 WHERE id=?", [s2])
            .unwrap();
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(
            kept(&tx, "a/main"),
            [run(0, 60_000, 60_000), run(90_000, 180_000, 90_000)]
        );
        // Earlier, into the segment before it: the run holds together.
        tx.execute("UPDATE segments SET wall=100000 WHERE id=?", [s3])
            .unwrap();
        check(&tx, "a/main");
        folded(&tx, "a/main");
        tx.commit().unwrap();
    }

    #[test]
    fn a_run_that_loses_its_newest_segment_keeps_real_state_and_later_retention_stays_right() {
        // Removing the newest segment of a run, then deleting the run's first or second segment.
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        for (stream, lost) in [("a/main", "delete"), ("b/main", "null"), ("c/main", "move")] {
            let ids: Vec<i64> = (0..3)
                .map(|i| segment(&tx, stream, i * 100_000, Some(i * 100_000 + 100_000)))
                .collect();
            folded(&tx, stream);
            assert_eq!(kept(&tx, stream), [run(0, 300_000, 300_000)]);
            match lost {
                "delete" => delete(&tx, ids[2]),
                "null" => {
                    tx.execute("UPDATE segments SET end_us=NULL WHERE id=?", [ids[2]])
                        .unwrap();
                }
                _ => {
                    tx.execute(
                        "UPDATE segments SET wall=500_000,end_us=600_000 WHERE id=?",
                        [ids[2]],
                    )
                    .unwrap();
                }
            }
            check(&tx, stream);
            folded(&tx, stream);
            assert_eq!(kept(&tx, stream)[0], run(0, 200_000, 200_000));
            // Retention takes the first segment: the run starts at the second and keeps its end.
            delete(&tx, ids[0]);
            check(&tx, stream);
            folded(&tx, stream);
            assert_eq!(kept(&tx, stream)[0], run(100_000, 200_000, 100_000));
        }
        // The other order: the second segment goes, so the run is the first alone.
        let ids: Vec<i64> = (0..3)
            .map(|i| segment(&tx, "d/main", i * 100_000, Some(i * 100_000 + 100_000)))
            .collect();
        folded(&tx, "d/main");
        delete(&tx, ids[2]);
        folded(&tx, "d/main");
        delete(&tx, ids[1]);
        check(&tx, "d/main");
        folded(&tx, "d/main");
        assert_eq!(kept(&tx, "d/main"), [run(0, 100_000, 100_000)]);
        tx.commit().unwrap();
    }

    #[test]
    fn deleting_a_runs_segments_newest_first_in_one_batch_with_a_later_run_never_fails() {
        // Recovery removes both segments of the first run, the later one first, before one fold.
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        let s1 = segment(&tx, "a/main", 0, Some(60_000));
        let s2 = segment(&tx, "a/main", 60_000, Some(120_000));
        segment(&tx, "a/main", 200_000, Some(260_000));
        folded(&tx, "a/main");
        tx.commit().unwrap();
        let tx = db.transaction().unwrap();
        delete(&tx, s2);
        check(&tx, "a/main");
        delete(&tx, s1);
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(kept(&tx, "a/main"), [run(200_000, 260_000, 60_000)]);
        tx.commit().unwrap();
        // The same with the later run not yet folded.
        let tx = db.transaction().unwrap();
        let s1 = segment(&tx, "b/main", 0, Some(60_000));
        let s2 = segment(&tx, "b/main", 60_000, Some(120_000));
        folded(&tx, "b/main");
        segment(&tx, "b/main", 200_000, Some(260_000));
        delete(&tx, s2);
        delete(&tx, s1);
        check(&tx, "b/main");
        folded(&tx, "b/main");
        assert_eq!(kept(&tx, "b/main"), [run(200_000, 260_000, 60_000)]);
        tx.commit().unwrap();
    }

    #[test]
    fn deleting_a_first_segment_that_overlaps_the_next_rebuilds_the_run() {
        // The next segment starts before the deleted one ends, as a clock step back at rotation leaves it.
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        let s1 = segment(&tx, "a/main", 0, Some(100_000));
        segment(&tx, "a/main", 50_000, Some(80_000));
        folded(&tx, "a/main");
        delete(&tx, s1);
        check(&tx, "a/main");
        folded(&tx, "a/main");
        assert_eq!(kept(&tx, "a/main"), [run(50_000, 80_000, 30_000)]);
        let s1 = segment(&tx, "b/main", 0, Some(100_000));
        segment(&tx, "b/main", 50_000, Some(80_000));
        segment(&tx, "b/main", 90_000, Some(120_000));
        folded(&tx, "b/main");
        assert_eq!(kept(&tx, "b/main"), [run(0, 120_000, 120_000)]);
        delete(&tx, s1);
        check(&tx, "b/main");
        folded(&tx, "b/main");
        assert_eq!(
            kept(&tx, "b/main"),
            [run(50_000, 80_000, 30_000), run(90_000, 120_000, 30_000)]
        );
        tx.commit().unwrap();
    }

    #[test]
    fn a_reader_finds_the_run_before_its_start_when_the_unfolded_part_removes_the_stored_run_there()
    {
        // The second run's only segment loses its end before the fold.
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let tx = db.transaction().unwrap();
        segment(&tx, "a/main", 0, Some(547_000));
        let r2 = segment(&tx, "a/main", 550_000, Some(600_000));
        folded(&tx, "a/main");
        tx.execute("UPDATE segments SET end_us=NULL WHERE id=?", [r2])
            .unwrap();
        assert_eq!(
            overlapping(&tx, "a/main", 550_000, 700_000).unwrap(),
            [run(0, 547_000, 547_000)]
        );
        check(&tx, "a/main");
        folded(&tx, "a/main");
        tx.commit().unwrap();
    }

    #[test]
    fn runs_follow_every_insert_update_and_delete_the_writer_recovery_and_retention_make() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        // Segments on a grid, each followed by a gap of one of these lengths (joined up to 2000 µs), plus segments
        // off the grid that overlap others or share their wall, lose their end, or move.
        const GAPS: [i64; 6] = [0, 1000, 2000, 2001, 50_000, 99_000];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut paths = 0;
        let mut seen = [0u64; 11];
        for round in 0..500 {
            let tx = db.transaction().unwrap();
            let before = ["a/main", "a/sub"].map(|s| newest(&tx, s).unwrap().2);
            for _ in 0..=next(4) {
                let stream = ["a/main", "a/sub"][next(2) as usize];
                let slot = next(120) as i64;
                let wall = slot * 100_000;
                let end = wall + 100_000 - GAPS[next(6) as usize];
                let newest_row: Option<(i64, Option<i64>)> = tx
                    .query_row(
                        "SELECT id,end_us FROM segments WHERE stream=? ORDER BY wall DESC LIMIT 1",
                        [stream],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .unwrap();
                let any: Option<(i64, i64, Option<i64>)> = tx
                    .query_row(
                        "SELECT id,wall,end_us FROM segments WHERE stream=? ORDER BY id LIMIT 1 OFFSET ?",
                        params![stream, next(40) as i64],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .unwrap();
                let op = next(11) as usize;
                seen[op] += 1;
                match op {
                    // A new segment as the writer opens it, then its end as each commit extends it.
                    0 | 1 => {
                        let last: i64 = tx
                            .query_row(
                                "SELECT coalesce(max(wall),-100000) FROM segments WHERE stream=?",
                                [stream],
                                |r| r.get(0),
                            )
                            .unwrap();
                        paths += 1;
                        tx.execute(
                            "INSERT INTO segments(stream,path,wall,rtp) VALUES(?,?,?,0)",
                            params![stream, paths.to_string(), last + 100_000],
                        )
                        .unwrap();
                    }
                    2 => {
                        if let Some((id, end_us)) = newest_row {
                            let grown = end_us.unwrap_or(0).max(0) + 30_000;
                            tx.execute(
                                "UPDATE segments SET end_us=min(wall+100000-?, max(wall+1, ?)) WHERE id=?",
                                params![GAPS[next(6) as usize], grown, id],
                            )
                            .unwrap();
                        }
                    }
                    // Recovery: a repaired segment anywhere, removed and indexed again.
                    3 => {
                        tx.execute(
                            "DELETE FROM segments WHERE stream=? AND wall=?",
                            params![stream, wall],
                        )
                        .unwrap();
                        check(&tx, stream);
                        paths += 1;
                        tx.execute(
                            "INSERT INTO segments(stream,path,wall,rtp,end_us) VALUES(?,?,?,0,?)",
                            params![stream, paths.to_string(), wall, end],
                        )
                        .unwrap();
                    }
                    // Retention: the oldest segment, or one further on when priorities differ.
                    4 => {
                        tx.execute(
                            "DELETE FROM segments WHERE id=(SELECT id FROM segments WHERE stream=? ORDER BY wall LIMIT 1)",
                            [stream],
                        )
                        .unwrap();
                    }
                    5 => {
                        tx.execute(
                            "DELETE FROM segments WHERE stream=? AND wall=?",
                            params![stream, wall],
                        )
                        .unwrap();
                    }
                    // The newest segment removed.
                    6 => {
                        if let Some((id, _)) = newest_row {
                            delete(&tx, id);
                        }
                    }
                    // Every segment of a run that has a later run, newest first, one statement each.
                    7 => {
                        let runs = reference(&tx, stream);
                        if runs.len() >= 2 {
                            let r = runs[next(runs.len() as u64 - 1) as usize];
                            let ids: Vec<i64> = tx
                                .prepare("SELECT id FROM segments WHERE stream=? AND wall>=? AND wall<=? AND end_us>wall ORDER BY wall DESC,id DESC")
                                .unwrap()
                                .query_map(params![stream, r.start, r.end], |r| r.get(0))
                                .unwrap()
                                .collect::<rusqlite::Result<_>>()
                                .unwrap();
                            for id in ids {
                                delete(&tx, id);
                                check(&tx, stream);
                            }
                        }
                    }
                    // A segment that starts inside another or at its wall.
                    8 => {
                        if let Some((_, w, e)) = any {
                            let at = match (next(2), e) {
                                (0, Some(e)) if e > w => w + next((e - w) as u64) as i64,
                                _ => w,
                            };
                            segment(&tx, stream, at, Some(at + 1 + next(150_000) as i64));
                        }
                    }
                    // A segment loses its end, or its end is no later than its wall.
                    9 => {
                        if let Some((id, w, _)) = any {
                            let lost =
                                [None, Some(w), Some(w - 1 - next(1000) as i64)][next(3) as usize];
                            tx.execute(
                                "UPDATE segments SET end_us=? WHERE id=?",
                                params![lost, id],
                            )
                            .unwrap();
                        }
                    }
                    // A segment's wall moves, earlier or later, its length kept where it had one.
                    _ => {
                        if let Some((id, _, _)) = any {
                            let by = next(300_000) as i64 - 150_000;
                            tx.execute(
                                "UPDATE segments SET wall=wall+?1,end_us=end_us+?1 WHERE id=?2",
                                params![by, id],
                            )
                            .unwrap();
                        }
                    }
                }
                // A reader between the writer's statements and its fold sees the same runs.
                check(&tx, stream);
            }
            let pending = ["a/main", "a/sub"].map(|s| newest(&tx, s).unwrap().2);
            fold(&tx).unwrap();
            for (i, stream) in ["a/main", "a/sub"].into_iter().enumerate() {
                assert_eq!(kept(&tx, stream), reference(&tx, stream), "round {round}");
                check(&tx, stream);
                let (dirty, rewrites): (Option<i64>, i64) = tx
                    .query_row(
                        "SELECT dirty_from,rewrites FROM run_streams WHERE stream=?",
                        [stream],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .unwrap()
                    .unwrap_or((None, 0));
                assert_eq!(dirty, None);
                assert!(rewrites as u64 >= before[i]);
                // The count a reader got before the fold is the one stored by it.
                assert_eq!(pending[i], rewrites as u64);
                assert_eq!(newest(&tx, stream).unwrap().2, rewrites as u64);
            }
            tx.commit().unwrap();
        }
        assert!(seen.iter().all(|&n| n > 0), "{seen:?}");
        let (rewrites, placeholders): (i64, i64) = db
            .query_row(
                "SELECT (SELECT sum(rewrites) FROM run_streams),(SELECT count(*) FROM runs WHERE last_wall=-9223372036854775808)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(rewrites > 0);
        assert_eq!(placeholders, 0);
    }

    #[test]
    fn an_index_written_before_round_ten_upgrades_in_place_and_builds_its_runs() {
        // tests/v8-index.db was written by the store at 6281b11 (schema version 8): gate/main recorded 5 s, stopped,
        // resumed 2 s later and changed format at 12 s without a gap; gate/sub recorded 10 s.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/v8-index.db"),
            &path,
        )
        .unwrap();
        let version = |db: &Connection| -> i32 {
            db.pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap()
        };
        assert_eq!(version(&Connection::open(&path).unwrap()), 8);
        let run = |start, end| Run {
            start,
            end,
            recorded: end - start,
        };
        for _ in 0..2 {
            let db = index::open(&path).unwrap();
            assert_eq!(version(&db), 10);
            assert_eq!(
                kept(&db, "gate/main"),
                [run(1_000_000, 7_000_000), run(9_000_000, 15_000_000)]
            );
            assert_eq!(kept(&db, "gate/sub"), [run(1_000_000, 11_000_000)]);
            let (segments, dirty, rewrites): (i64, i64, i64) = db
                .query_row(
                    "SELECT (SELECT count(*) FROM segments),(SELECT count(dirty_from) FROM run_streams),(SELECT sum(rewrites) FROM run_streams)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!((segments, dirty, rewrites), (12, 0, 0));
        }
    }

    #[test]
    fn an_index_from_round_ten_gets_the_new_delete_trigger_and_its_runs_rebuilt() {
        // Schema 9 had the faulty delete trigger and could store a wrong run.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        {
            let db = index::open(&path).unwrap();
            segment(&db, "a/main", 0, Some(100_000));
            segment(&db, "a/main", 100_000, Some(200_000));
            db.execute_batch(
                "DELETE FROM runs; INSERT INTO runs VALUES('a/main',0,200_000,200_000,-9223372036854775808,200_000,200_000);
                 DROP TRIGGER runs_delete; CREATE TRIGGER runs_delete AFTER DELETE ON segments BEGIN SELECT 1; END;
                 PRAGMA user_version=9;",
            )
            .unwrap();
        }
        let db = index::open(&path).unwrap();
        let version: i32 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 10);
        assert_eq!(kept(&db, "a/main"), [run(0, 200_000, 200_000)]);
        let trigger: String = db
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='runs_delete'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(trigger.contains("last_wall>=w"), "{trigger}");
        folded(&db, "a/main");
    }

    #[test]
    fn thirty_days_of_ten_cameras_and_both_streams_read_their_runs_from_the_index_in_milliseconds()
    {
        // 864,000 one-minute segments: twenty streams recording for thirty days with a one-minute gap every six hours.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        let base = 1_800_000_000_000_000i64;
        let end = base + 30 * 86_400_000_000;
        let streams: Vec<String> = (0..10)
            .flat_map(|c| ["main", "sub"].map(|k| format!("cam{c}/{k}")))
            .collect();
        {
            let mut db = index::open(&path).unwrap();
            let tx = db.transaction().unwrap();
            for stream in &streams {
                tx.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<43199)
                     INSERT INTO segments(stream,path,wall,rtp,clean,end_us)
                     SELECT ?1,?1||'/'||i||'.mp4',?2+i*60000000,0,1,?2+i*60000000+60000000 FROM n WHERE i%360<>359",
                    params![stream, base],
                )
                .unwrap();
            }
            fold(&tx).unwrap();
            tx.commit().unwrap();
        }
        // What ArchiveReader::runs reads per stream: a fresh read connection and snapshot, the earliest time and the runs.
        let mut times = vec![];
        for _ in 0..3 {
            let started = std::time::Instant::now();
            for stream in &streams {
                let mut db = index::reader(&path).unwrap();
                let tx = db.transaction().unwrap();
                let (earliest, _, _) = newest(&tx, stream).unwrap();
                let runs = overlapping(&tx, stream, base, end).unwrap();
                assert_eq!((earliest, runs.len()), (Some(base), 120));
                assert_eq!(
                    runs[0],
                    Run {
                        start: base,
                        end: base + 359 * 60_000_000,
                        recorded: 359 * 60_000_000
                    }
                );
            }
            times.push(started.elapsed());
        }
        let best = times.iter().min().unwrap();
        eprintln!("twenty streams of thirty days: {times:?}");
        assert!(*best < std::time::Duration::from_millis(100), "{times:?}");
    }

    #[test]
    fn retention_deleting_the_oldest_segment_of_a_thirty_day_run_moves_its_start_without_a_scan() {
        // One stream recording for thirty days in one-minute segments with no gap: 43,200 segments in one run.
        let dir = tempfile::tempdir().unwrap();
        let mut db = index::open(&dir.path().join("index.db")).unwrap();
        let base = 1_800_000_000_000_000i64;
        let minute = 60_000_000i64;
        let tx = db.transaction().unwrap();
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<43199)
             INSERT INTO segments(stream,path,wall,rtp,clean,end_us)
             SELECT 'cam/main','cam/main/'||i||'.mp4',?1+i*?2,0,1,?1+(i+1)*?2 FROM n",
            params![base, minute],
        )
        .unwrap();
        fold(&tx).unwrap();
        tx.commit().unwrap();
        // What retention does per segment: delete the oldest, fold, commit.
        let (mut times, mut statements) = (vec![], vec![]);
        for i in 0..200 {
            let started = std::time::Instant::now();
            let tx = db.transaction().unwrap();
            tx.execute(
                "DELETE FROM segments WHERE id=(SELECT id FROM segments WHERE stream='cam/main' ORDER BY wall LIMIT 1)",
                [],
            )
            .unwrap();
            let (dirty, _) = dirty_from(&tx, "cam/main").unwrap();
            fold(&tx).unwrap();
            statements.push(started.elapsed());
            tx.commit().unwrap();
            times.push(started.elapsed());
            assert_eq!(dirty, None, "delete {i} took the slow path");
        }
        times.sort();
        statements.sort();
        let (median, worst) = (times[times.len() / 2], times[times.len() - 1]);
        eprintln!(
            "retention delete of the oldest segment of a thirty-day run: delete and fold median {:?} (worst {:?}); with the commit median {median:?} (worst {worst:?})",
            statements[statements.len() / 2],
            statements[statements.len() - 1]
        );
        assert_eq!(
            kept(&db, "cam/main"),
            [run(
                base + 200 * minute,
                base + 43_200 * minute,
                43_000 * minute
            )]
        );
        // A scan of the run's segments took about 1.7 ms here in a release build; the fast path takes tens of µs.
        assert!(
            statements[statements.len() / 2] < std::time::Duration::from_millis(1),
            "{statements:?}"
        );
    }

    #[test]
    fn runs_include_the_writers_tail_and_keep_a_run_that_starts_before_the_interval() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup(dir.path());
        let key = StreamKey::new("yard", StreamKind::Main).unwrap();
        let mut a = Archive::open(cfg).unwrap();
        let reader = a.reader();
        let w = a.writer(&key, false).unwrap();
        let p = params();
        let at = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        for seq in 0..40 {
            w.push(unit(seq, seq % 10 == 0, p.clone())).unwrap();
        }
        w.discontinuity().unwrap();
        for seq in 60..100 {
            w.push(unit(seq, seq % 10 == 0, p.clone())).unwrap();
        }
        wait(|| {
            reader
                .runs(&key, 0, i64::MAX)
                .unwrap()
                .1
                .last()
                .is_some_and(|r| r.end == at(100))
        });
        let run = |a: u64, b: u64| Run {
            start: at(a),
            end: at(b),
            recorded: at(b) - at(a),
        };
        assert_eq!(
            reader.runs(&key, 0, i64::MAX).unwrap(),
            (Some(at(0)), vec![run(0, 40), run(60, 100)])
        );
        // An interval inside the second run, before its newest pictures are committed or not: the whole run, unclipped.
        assert_eq!(reader.runs(&key, at(80), at(90)).unwrap().1, [run(60, 100)]);
        assert_eq!(reader.runs(&key, at(45), at(55)).unwrap().1, []);
        drop(w);
        a.shutdown().unwrap();
    }

    #[test]
    fn writer_runs_join_format_changes_and_split_at_gaps_as_coverage_does() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup(dir.path());
        let key = StreamKey::new("yard", StreamKind::Main).unwrap();
        let mut a = Archive::open(cfg.clone()).unwrap();
        let reader = a.reader();
        let w = a.writer(&key, false).unwrap();
        let p = params();
        let wide = Arc::new(Parameters {
            width: 1280,
            ..(*p).clone()
        });
        let at = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        // Recording: one run from the first picture, nothing ended yet, also before any commit.
        for seq in 0..60 {
            w.push(unit(seq, seq % 10 == 0, p.clone())).unwrap();
        }
        wait(|| {
            reader
                .footage(&key, i64::MAX)
                .unwrap()
                .is_some_and(|f| f.last_end_us == Some(at(60)))
        });
        let f = reader.footage(&key, at(60)).unwrap().unwrap();
        assert_eq!(
            (f.recording_since_us, f.last_end_us, f.earliest_us),
            (Some(at(0)), None, at(0))
        );
        // Several streams at once: each answered as alone, in the order asked for.
        let other = StreamKey::new("yard", StreamKind::Sub).unwrap();
        assert_eq!(
            (reader.index_reader().unwrap())
                .footage_batch(&[other, key.clone()], at(60))
                .unwrap(),
            [None, Some(f)]
        );
        // The same footage long after the newest picture is not recording.
        let stale = reader.footage(&key, at(60) + 5_000_001).unwrap().unwrap();
        assert_eq!(
            (stale.recording_since_us, stale.last_end_us),
            (None, Some(at(60)))
        );
        // A format change with no missing time stays inside the run; exact coverage still splits there.
        for seq in 60..120 {
            w.push(unit(seq, seq % 10 == 0, wide.clone())).unwrap();
        }
        wait(|| {
            a.coverage(&key, 0, i64::MAX)
                .unwrap()
                .last()
                .is_some_and(|r| r.1 == at(120))
        });
        assert_eq!(
            a.coverage(&key, 0, i64::MAX).unwrap(),
            [(at(0), at(60)), (at(60), at(120))]
        );
        // Recording stops: the run ends at the newest picture.
        let generation = reader.footage_generation().unwrap();
        w.discontinuity().unwrap();
        wait(|| reader.footage_generation().unwrap() != generation);
        let f = reader.footage(&key, at(121)).unwrap().unwrap();
        assert_eq!((f.recording_since_us, f.last_end_us), (None, Some(at(120))));
        // It resumes after a gap: a new run starts and the last one keeps its end.
        for seq in 160..200 {
            w.push(unit(seq, seq % 10 == 0, wide.clone())).unwrap();
        }
        wait(|| {
            reader
                .footage(&key, at(200))
                .unwrap()
                .unwrap()
                .recording_since_us
                == Some(at(160))
        });
        assert_eq!(
            reader.footage(&key, at(200)).unwrap().unwrap().last_end_us,
            Some(at(120))
        );
        a.core.lock().unwrap().commit_for_test().unwrap();
        {
            let db = index::reader(&cfg.index).unwrap();
            let runs = kept(&db, &key.to_string());
            assert_eq!(runs, reference(&db, &key.to_string()));
            assert_eq!(
                runs.iter()
                    .map(|r| (r.start, r.recorded))
                    .collect::<Vec<_>>()[0],
                (at(0), at(120) - at(0))
            );
            assert_eq!(runs[0].end, at(120));
        }
        // Retention removes the oldest segment: the run's start moves and nothing counts as a rewrite.
        {
            a.core
                .lock()
                .unwrap()
                .execute_for_test(
                    "DELETE FROM segments WHERE id=(SELECT id FROM segments ORDER BY wall LIMIT 1)",
                )
                .unwrap();
        }
        let db = index::reader(&cfg.index).unwrap();
        let runs = kept(&db, &key.to_string());
        assert_eq!(runs, reference(&db, &key.to_string()));
        assert!(runs[0].start > at(0));
        let f = reader.footage(&key, at(200)).unwrap().unwrap();
        assert_eq!((f.earliest_us, f.rewrites), (runs[0].start, 0));
        w.discontinuity().unwrap();
        drop(w);
        a.shutdown().unwrap();
    }
}
