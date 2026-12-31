//! The clean-up's choice of the next segment to delete by the streams' age and byte limits, or by the space the drive
//! needs. The retention estimate ([`crate::ArchiveReader::retention_estimate`]) works out the same choice by a stream's
//! limits in one pass over its rows: a change to the choice here is made there too, and its tests compare the two.
use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// A segment the clean-up deletes: its ID, path, bytes and end.
pub(crate) type Candidate = (i64, String, u64, i64);

/// The streams with a limit and whether each is over its byte budget.
pub(crate) const LIMITS_SQL: &str =
    "SELECT stream,age_us,used>budget FROM limits WHERE age_us IS NOT NULL OR budget IS NOT NULL";
/// The oldest segment of any stream in a priority class (`?1`) that ended by `?2`, without the path `?3`, keeping every
/// stream's newest hour.
pub(crate) const GLOBAL_SQL: &str = "SELECT id,path,bytes,end_us FROM segments WHERE clean=1 AND priority=?1 AND path IS NOT ?3 AND end_us<=?2 AND end_us <= (SELECT max(h.end_us)-3600000000 FROM segments h WHERE h.stream=segments.stream) ORDER BY end_us,id LIMIT 1";
/// The same for one stream (`?3`, without the path `?4`). The two upper bounds on the end are one expression, because
/// with two SQLite may take either as the index's range, and without statistics it takes the newest hour's: that walks
/// every row of the stream (or, on `reclaim_order`, of every stream) that ended before the last hour to find none that
/// ended before the cutoff. `INDEXED BY` keeps it off `reclaim_order`, which walks other streams' rows as well.
pub(crate) const STREAM_SQL: &str = "SELECT id,path,bytes,end_us FROM segments INDEXED BY stream_reclaim WHERE clean=1 AND priority=?1 AND path IS NOT ?4 AND stream=?3 AND end_us<=min(?2,(SELECT max(end_us)-3600000000 FROM segments WHERE stream=?3)) ORDER BY end_us,id LIMIT 1";
/// Test builds only: the per-stream statement as it was before they were made faster, which the measurement runs on the
/// same index as the current one (see `holds::set_before`).
#[cfg(test)]
pub(crate) const BEFORE_STREAM_SQL: &str = "SELECT id,path,bytes,end_us FROM segments WHERE clean=1 AND priority=?1 AND path IS NOT ?4 AND end_us<=?2 AND stream=?3 AND end_us <= (SELECT max(end_us)-3600000000 FROM segments WHERE stream=?3) ORDER BY end_us,id LIMIT 1";
/// The streams being removed, and the oldest 64 sealed segments of one (`?1`, without the path `?2`) in the order the
/// clean-up takes them. A stream's own index (`stream_newest_end`) gives that order, so nothing is sorted.
pub(crate) const REMOVING_STREAMS_SQL: &str = "SELECT stream FROM limits WHERE removing=1";
pub(crate) const REMOVING_ROWS_SQL: &str = "SELECT id,path,bytes,end_us FROM segments INDEXED BY stream_newest_end WHERE stream=?1 AND clean=1 AND path IS NOT ?2 ORDER BY end_us,id LIMIT 64";

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Candidate> {
    Ok((
        r.get::<_, i64>(0)?,
        r.get::<_, String>(1)?,
        r.get::<_, i64>(2)? as u64,
        r.get::<_, i64>(3)?,
    ))
}

/// The oldest sealed segment of a removing stream, of any priority class, with no cutoff and
/// no newest-hour clause, still excluding the segment being recovered and any `skip` refuses (the current one and open
/// ones). The oldest of every removing stream's first 64 competes, so the choice is the oldest overall.
pub(crate) fn removing(
    db: &Connection,
    recovering: Option<&str>,
    skip: impl Fn(i64) -> bool,
) -> Result<Option<Candidate>> {
    let streams = db
        .prepare_cached(REMOVING_STREAMS_SQL)?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut rows = db.prepare_cached(REMOVING_ROWS_SQL)?;
    let mut best: Option<Candidate> = None;
    for stream in streams {
        for row in rows.query_map(params![stream, recovering], read)? {
            let c = row?;
            if !skip(c.0) {
                if best.as_ref().is_none_or(|old| (c.3, c.0) < (old.3, old.0)) {
                    best = Some(c);
                }
                break;
            }
        }
    }
    Ok(best)
}

/// The sealed segment the clean-up deletes next, `None` when nothing is due. With `expires` (the time now, in
/// microseconds), each stream with a limit in the `limits` table answers for itself: a stream over its byte budget
/// gives its oldest segment, any other its oldest one that ended before now less its age limit. Without it (the drive
/// is short of space, or over its cap) the oldest segment of any stream goes. Either way the lowest priority class
/// that has a candidate goes first (continuous main, continuous sub, then footage around events), oldest end first,
/// and every stream keeps its newest hour, measured on its own timeline. `recovering` is the path recovery holds, and
/// `skip` refuses a segment the writer still has open.
pub(crate) fn next(
    db: &Connection,
    recovering: Option<&str>,
    skip: impl Fn(i64) -> bool,
    expires: Option<i64>,
) -> Result<Option<Candidate>> {
    // SQL additionally protects the newest hour on each stream’s recorded timeline.
    let mut limits = db.prepare_cached(LIMITS_SQL)?;
    let policies = if let Some(now) = expires {
        limits
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<bool>>(2)?,
                ))
            })?
            .filter_map(|row| match row {
                Ok((stream, age_us, over)) => {
                    if over == Some(true) {
                        Some(Ok((Some(stream), i64::MAX)))
                    } else {
                        age_us.map(|age_us| Ok((Some(stream), now.saturating_sub(age_us))))
                    }
                }
                Err(e) => Some(Err(e)),
            })
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        vec![(None, i64::MAX)]
    };
    let mut global = db.prepare_cached(GLOBAL_SQL)?;
    #[cfg(test)]
    let stream_sql = if super::holds::before() {
        BEFORE_STREAM_SQL
    } else {
        STREAM_SQL
    };
    #[cfg(not(test))]
    let stream_sql = STREAM_SQL;
    let mut stream = db.prepare_cached(stream_sql)?;
    for class in 0..3 {
        let mut best = None;
        for (name, cutoff) in &policies {
            let candidate = match name {
                Some(name) => stream.query_row(params![class, cutoff, name, recovering], read),
                None => global.query_row(params![class, cutoff, recovering], read),
            }
            .optional()?;
            if let Some(c) = candidate
                && !skip(c.0)
                && best
                    .as_ref()
                    .is_none_or(|old: &Candidate| (c.3, c.0) < (old.3, old.0))
            {
                best = Some(c);
            }
        }
        if best.is_some() {
            return Ok(best);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::StatementStatus;

    const MINUTE: i64 = 60_000_000;
    const DAY: i64 = 86_400_000_000;
    const NOW: i64 = 1_800_000_000_000_000;

    /// The index's `segments` table with its indexes, and the `limits` table, holding `per_stream` sealed segments of
    /// a minute for each of `streams`, ending at `NOW`. Every hundredth main segment is incident footage.
    fn index(streams: &[&str], per_stream: i64, analyze: bool) -> Connection {
        let db = empty_index();
        let tx = db.unchecked_transaction().unwrap();
        for stream in streams {
            for i in 0..per_stream {
                let end = NOW - (per_stream - i - 1) * MINUTE;
                let incident = i64::from(!stream.ends_with("/sub") && i % 100 == 50);
                tx.execute(
                    "INSERT INTO segments(stream,path,wall,bytes,clean,end_us,incident) VALUES(?,?,?,1000,1,?,?)",
                    params![stream, format!("{stream}/{i}.mp4"), end - MINUTE, end, incident],
                )
                .unwrap();
            }
            tx.execute("INSERT INTO limits(stream) VALUES(?)", [stream])
                .unwrap();
        }
        tx.commit().unwrap();
        if analyze {
            db.execute_batch("ANALYZE").unwrap();
        }
        db
    }

    /// The `segments` table with its indexes, and the `limits` table, with no rows.
    fn empty_index() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE segments(id INTEGER PRIMARY KEY, stream TEXT NOT NULL, path TEXT UNIQUE NOT NULL, wall INTEGER NOT NULL,
                 bytes INTEGER NOT NULL DEFAULT 0, clean INTEGER NOT NULL DEFAULT 0, end_us INTEGER, incident INTEGER NOT NULL DEFAULT 0,
                 priority INTEGER GENERATED ALWAYS AS
                     (CASE WHEN incident THEN 2 WHEN substr(stream,-4)='/sub' THEN 1 ELSE 0 END) VIRTUAL);
             CREATE INDEX stream_newest_end ON segments(stream,end_us);
             CREATE INDEX reclaim_order ON segments(priority,end_us) WHERE clean=1;
             CREATE INDEX stream_reclaim ON segments(stream,priority,end_us) WHERE clean=1;
             CREATE TEMP TABLE limits(stream TEXT PRIMARY KEY,age_us INTEGER,budget INTEGER,used INTEGER NOT NULL DEFAULT 0,
                 removing INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
        db
    }

    fn limit(db: &Connection, stream: &str, age_us: i64) {
        db.execute(
            "UPDATE limits SET age_us=? WHERE stream=?",
            params![age_us, stream],
        )
        .unwrap();
    }

    /// The steps SQLite takes to run `sql` and read its first row, and the plan it runs it by.
    fn cost(db: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> (i32, Vec<String>) {
        let mut q = db.prepare(sql).unwrap();
        q.query(args).unwrap().next().unwrap();
        let steps = q.get_status(StatementStatus::VmStep);
        drop(q);
        let mut plan = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan = plan
            .query_map(args, |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        (steps, plan)
    }

    const STREAMS: [&str; 6] = ["a/main", "a/sub", "b/main", "b/sub", "c/main", "c/sub"];

    /// Asking one stream what is due must not walk other streams' rows, nor the whole stream's,
    /// whether the server has run `ANALYZE` or not. Nothing is due here: the cutoff is before every segment.
    #[test]
    fn a_stream_with_nothing_due_is_answered_from_its_own_index_entries() {
        for analyze in [false, true] {
            let db = index(&STREAMS, 3000, analyze);
            for class in 0..3i64 {
                for stream in STREAMS {
                    let cutoff = NOW - 90 * DAY;
                    let (steps, plan) = cost(
                        &db,
                        STREAM_SQL,
                        &[&class, &cutoff, &stream, &None::<String>],
                    );
                    assert!(
                        steps < 100,
                        "analyze {analyze}, class {class}, {stream}: {steps} steps by {plan:?}"
                    );
                    assert!(
                        plan.iter().all(|p| !p.contains("reclaim_order")),
                        "{plan:?}"
                    );
                }
            }
        }
    }

    /// The same when something is due: the oldest segment is found without walking past the rows after it.
    #[test]
    fn a_stream_with_a_segment_due_finds_it_in_a_few_steps() {
        for analyze in [false, true] {
            let db = index(&STREAMS, 3000, analyze);
            let cutoff = NOW - 2 * 3000 * MINUTE / 3;
            let (steps, plan) = cost(
                &db,
                STREAM_SQL,
                &[&0i64, &cutoff, &"b/main", &None::<String>],
            );
            assert!(steps < 100, "analyze {analyze}: {steps} steps by {plan:?}");
        }
    }

    /// No stream is being removed, which is nearly always: the check the clean-up makes first reads no segments.
    #[test]
    fn with_no_stream_removing_the_check_reads_no_segments() {
        for analyze in [false, true] {
            let db = index(&STREAMS, 3000, analyze);
            let (steps, plan) = cost(&db, REMOVING_STREAMS_SQL, &[]);
            assert!(
                steps < 100 && plan.iter().all(|p| !p.contains("segments")),
                "{steps} steps by {plan:?}"
            );
            assert_eq!(removing(&db, None, |_| false).unwrap(), None);
        }
    }

    /// A removing stream's oldest segments come from its own index entries, in order, with nothing sorted.
    #[test]
    fn a_removing_stream_is_read_in_order_without_a_sort() {
        for analyze in [false, true] {
            let db = index(&STREAMS, 3000, analyze);
            db.execute("UPDATE limits SET removing=1 WHERE stream='b/main'", [])
                .unwrap();
            let (steps, plan) = cost(&db, REMOVING_ROWS_SQL, &[&"b/main", &None::<String>]);
            assert!(steps < 1500, "analyze {analyze}: {steps} steps by {plan:?}");
            assert!(
                plan.iter()
                    .all(|p| !p.contains("TEMP B-TREE") && !p.starts_with("SCAN")),
                "{plan:?}"
            );
        }
    }

    /// Of several removing streams the oldest segment overall goes; the current and open segments and the one under
    /// recovery are passed over, and a stream with nothing left to take does not stop the others.
    #[test]
    fn the_oldest_segment_of_any_removing_stream_goes_first() {
        let db = index(&STREAMS, 200, false);
        let first = |stream: &str| -> (i64, String) {
            db.query_row(
                "SELECT id,path FROM segments WHERE stream=? ORDER BY end_us,id LIMIT 1",
                [stream],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        // Two streams' segments end at the same time, so the lower ID goes first.
        for stream in ["a/main", "c/sub"] {
            db.execute("UPDATE limits SET removing=1 WHERE stream=?", [stream])
                .unwrap();
        }
        let (a, a_path) = first("a/main");
        let (c, _) = first("c/sub");
        assert!(a < c);
        assert_eq!(removing(&db, None, |_| false).unwrap().unwrap().0, a);
        // The open segment is passed over: the stream's next one goes, and still the oldest overall.
        let next_a: i64 = db
            .query_row(
                "SELECT id FROM segments WHERE stream='a/main' ORDER BY end_us,id LIMIT 1 OFFSET 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(removing(&db, None, |id| id == a).unwrap().unwrap().0, c);
        assert_eq!(
            removing(&db, None, |id| id == a || id == c)
                .unwrap()
                .unwrap()
                .0,
            next_a
        );
        // The segment recovery holds is passed over.
        assert_eq!(
            removing(&db, Some(&a_path), |_| false).unwrap().unwrap().0,
            c
        );
        // A stream whose rows are all unavailable does not hide the other's.
        let all_a: Vec<i64> = db
            .prepare("SELECT id FROM segments WHERE stream='a/main'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            removing(&db, None, |id| all_a.contains(&id))
                .unwrap()
                .unwrap()
                .0,
            c
        );
    }

    /// The choice itself is unchanged: an age limit takes the stream's oldest segment past it, never within the last
    /// hour, the lowest priority class first, and a byte budget takes the oldest of its stream.
    #[test]
    fn the_choice_keeps_its_rules() {
        for analyze in [false, true] {
            let db = index(&STREAMS, 3000, analyze);
            let oldest = |stream: &str| -> i64 {
                db.query_row("SELECT id FROM segments WHERE stream=? AND priority=(SELECT priority FROM segments WHERE stream=? LIMIT 1) ORDER BY end_us,id LIMIT 1", [stream, stream], |r| r.get(0)).unwrap()
            };
            // Nothing due at 90 days.
            for s in STREAMS {
                limit(&db, s, 90 * DAY);
            }
            assert_eq!(next(&db, None, |_| false, Some(NOW)).unwrap(), None);
            // b/main's limit is two days: its oldest main segment goes, the 3000-minute archive being a little over two days.
            limit(&db, "b/main", 2 * DAY);
            let got = next(&db, None, |_| false, Some(NOW)).unwrap().unwrap();
            assert_eq!(got.0, oldest("b/main"));
            // A limit shorter than an hour never reaches the newest hour: the oldest that ended before it goes, and
            // every segment of the last hour stays.
            limit(&db, "b/main", 0);
            let mut gone = vec![];
            while let Some(c) = next(&db, None, |_| false, Some(NOW)).unwrap() {
                if c.3 > NOW - 60 * MINUTE {
                    panic!("a segment of the newest hour was chosen: {c:?}");
                }
                gone.push(c.0);
                db.execute("DELETE FROM segments WHERE id=?", [c.0])
                    .unwrap();
                if gone.len() > 4000 {
                    break;
                }
            }
            // The segments that ended an hour or more before the newest one, and not one more.
            assert_eq!(gone.len(), 3000 - 60);
            // Without a time (drive pressure) the oldest segment of any stream goes: main before sub before incidents.
            let got = next(&db, None, |_| false, None).unwrap().unwrap();
            assert_eq!(got.3, NOW - 2999 * MINUTE);
            // A byte budget the stream is over takes its oldest segment whatever its age limit.
            for s in STREAMS {
                limit(&db, s, 90 * DAY);
            }
            db.execute(
                "UPDATE limits SET budget=1, used=2 WHERE stream='c/sub'",
                [],
            )
            .unwrap();
            let got = next(&db, None, |_| false, Some(NOW)).unwrap().unwrap();
            assert_eq!(got.0, oldest("c/sub"));
        }
    }

    /// The three priority classes, each as a stream name and whether its segments are incident footage: continuous main,
    /// continuous sub, and footage around events (kept in a main stream).
    const CLASSES: [(i64, &str, bool); 3] = [
        (0, "a/main", false),
        (1, "a/sub", false),
        (2, "a/main", true),
    ];
    const HOUR: i64 = 60 * MINUTE;

    /// An index of exact rows: (ID, stream, end, incident). Every segment is sealed and clean, its path is `p<ID>`, and
    /// each stream also has a newest segment ending at `NOW` (ID 900 and up) so its newest hour is known; those can
    /// never be chosen. Every stream has a row in `limits`, with no limit.
    fn rows(list: &[(i64, &str, i64, bool)]) -> Connection {
        let db = empty_index();
        let mut streams: Vec<&str> = list.iter().map(|r| r.1).collect();
        streams.sort();
        streams.dedup();
        for (i, stream) in streams.iter().enumerate() {
            db.execute("INSERT INTO limits(stream) VALUES(?)", [stream])
                .unwrap();
            db.execute(
                "INSERT INTO segments(id,stream,path,wall,bytes,clean,end_us,incident) VALUES(?,?,?,0,1000,1,?,0)",
                params![900 + i as i64, stream, format!("p{}", 900 + i), NOW],
            )
            .unwrap();
        }
        for (id, stream, end, incident) in list {
            db.execute(
                "INSERT INTO segments(id,stream,path,wall,bytes,clean,end_us,incident) VALUES(?,?,?,0,1000,1,?,?)",
                params![id, stream, format!("p{id}"), end, incident],
            )
            .unwrap();
        }
        db
    }

    /// The ID the clean-up would take: by the age limits already set (`Some(NOW)`) or by drive pressure (`None`).
    fn pick(db: &Connection, recovering: Option<&str>, expires: Option<i64>) -> Option<i64> {
        next(db, recovering, |_| false, expires)
            .unwrap()
            .map(|c| c.0)
    }

    /// Both ways of asking: every stream limited to `age_us` (the per-stream query), and with no time (the cross-stream one).
    fn both(db: &Connection, age_us: i64, recovering: Option<&str>) -> (Option<i64>, Option<i64>) {
        let streams: Vec<String> = db
            .prepare("SELECT stream FROM limits")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for stream in streams {
            limit(db, &stream, age_us);
        }
        (pick(db, recovering, Some(NOW)), pick(db, recovering, None))
    }

    /// Segments that end at the same moment go in order of ID, within a stream and between two streams of the same class,
    /// by either query.
    #[test]
    fn segments_ending_together_go_by_the_lower_id() {
        let t = NOW - 5 * HOUR;
        for (class, stream, incident) in CLASSES {
            let other = stream.replace("a/", "b/");
            let db = rows(&[
                (5, stream, t, incident),
                (3, stream, t, incident),
                (7, stream, t, incident),
                (4, &other, t, incident),
                (2, &other, t, incident),
            ]);
            assert_eq!(both(&db, HOUR, None), (Some(2), Some(2)), "class {class}");
            db.execute("DELETE FROM segments WHERE id=2", []).unwrap();
            assert_eq!(both(&db, HOUR, None), (Some(3), Some(3)), "class {class}");
        }
    }

    /// The segment recovery holds is never chosen, even when it would win: the next one goes instead, by either query.
    #[test]
    fn the_recovering_segment_is_passed_over() {
        let t = NOW - 5 * HOUR;
        for (class, stream, incident) in CLASSES {
            let db = rows(&[
                (1, stream, t, incident),
                (2, stream, t + MINUTE, incident),
                (3, stream, t + 2 * MINUTE, incident),
            ]);
            assert_eq!(both(&db, HOUR, None), (Some(1), Some(1)), "class {class}");
            assert_eq!(
                both(&db, HOUR, Some("p1")),
                (Some(2), Some(2)),
                "class {class}"
            );
            assert_eq!(
                both(&db, HOUR, Some("p2")),
                (Some(1), Some(1)),
                "class {class}"
            );
            // Nothing but the recovering segment is due.
            let db = rows(&[(1, stream, t, incident)]);
            assert_eq!(both(&db, HOUR, Some("p1")), (None, None), "class {class}");
        }
    }

    /// An age limit takes a segment that ended exactly at its cutoff and not one a microsecond later, in every class.
    #[test]
    fn the_age_cutoff_is_inclusive_to_the_microsecond() {
        let age = 3 * HOUR;
        let cutoff = NOW - age;
        for (class, stream, incident) in CLASSES {
            let db = rows(&[
                (1, stream, cutoff, incident),
                (2, stream, cutoff + 1, incident),
            ]);
            limit(&db, stream, age);
            assert_eq!(
                pick(&db, None, Some(NOW)),
                Some(1),
                "class {class}: on the cutoff"
            );
            db.execute("DELETE FROM segments WHERE id=1", []).unwrap();
            assert_eq!(
                pick(&db, None, Some(NOW)),
                None,
                "class {class}: a microsecond past it"
            );
        }
    }

    /// Every stream keeps its newest hour: a segment that ended exactly an hour before the stream's newest end can go, and
    /// one that ended a microsecond later cannot, whatever the limit, by either query.
    #[test]
    fn the_newest_hour_boundary_is_inclusive_to_the_microsecond() {
        for (class, stream, incident) in CLASSES {
            let db = rows(&[
                (1, stream, NOW - HOUR, incident),
                (2, stream, NOW - HOUR + 1, incident),
            ]);
            // An age limit of nothing: the cutoff is now, and the hour is what holds the rest back.
            assert_eq!(
                both(&db, 0, None),
                (Some(1), Some(1)),
                "class {class}: on the boundary"
            );
            db.execute("DELETE FROM segments WHERE id=1", []).unwrap();
            assert_eq!(
                both(&db, 0, None),
                (None, None),
                "class {class}: a microsecond inside it"
            );
        }
        // A stream's newest hour is its own: b/main's newest ends half an hour after its segment 2, so that segment is
        // in its last hour although a/main's newer end would not protect it and a/main's segment 1 is far from its own.
        let db = rows(&[
            (1, "a/main", NOW - 3 * HOUR, false),
            (2, "b/main", NOW - 3 * HOUR, false),
        ]);
        db.execute(
            "UPDATE segments SET end_us=? WHERE id=901",
            [NOW - 3 * HOUR + 30 * MINUTE],
        )
        .unwrap();
        assert_eq!(both(&db, 0, None), (Some(1), Some(1)));
        db.execute("DELETE FROM segments WHERE id=1", []).unwrap();
        assert_eq!(both(&db, 0, None), (None, None));
    }

    /// A stream with a limit and no segments, or none that is due, does not hide another stream's due segment.
    #[test]
    fn an_empty_limited_stream_does_not_hide_a_due_segment() {
        let t = NOW - 5 * HOUR;
        for (class, stream, incident) in CLASSES {
            let db = rows(&[
                (10, stream, t, incident),
                (11, "z/main", NOW - 2 * MINUTE, false),
            ]);
            // The limits table is read in the order its rows went in: the empty limited streams go first, so the
            // search has to get past two misses before it reaches the due stream, and z/main (segments, none due)
            // comes after it.
            db.execute("DELETE FROM limits", []).unwrap();
            for (name, age_us) in [
                ("empty/main", 1),
                ("empty/sub", 1),
                (stream, HOUR),
                ("z/main", HOUR),
            ] {
                db.execute(
                    "INSERT INTO limits(stream,age_us) VALUES(?,?)",
                    params![name, age_us],
                )
                .unwrap();
            }
            assert_eq!(pick(&db, None, Some(NOW)), Some(10), "class {class}");
        }
    }

    /// Drive pressure takes the lowest class that has a candidate before an older segment of a higher one, and the age
    /// limits do the same: here each class's candidate is older than the one before it.
    #[test]
    fn a_lower_priority_class_goes_before_an_older_segment_of_a_higher_one() {
        let db = rows(&[
            (1, "a/main", NOW - 9 * HOUR, true),
            (2, "a/sub", NOW - 8 * HOUR, false),
            (3, "a/main", NOW - 7 * HOUR, false),
            (4, "a/main", NOW - 6 * HOUR, true),
        ]);
        for name in ["a/main", "a/sub"] {
            limit(&db, name, HOUR);
        }
        for (gone, due) in [(None, 3), (Some(3), 2), (Some(2), 1), (Some(1), 4)] {
            if let Some(id) = gone {
                db.execute("DELETE FROM segments WHERE id=?", [id]).unwrap();
            }
            assert_eq!(
                pick(&db, None, None),
                Some(due),
                "pressure after {gone:?} is gone"
            );
            assert_eq!(
                pick(&db, None, Some(NOW)),
                Some(due),
                "age limit after {gone:?} is gone"
            );
        }
    }
}
