//! The retention estimate: what changing streams' age and byte limits would make the clean-up delete on this
//! location, judged from the index as it is now.
//!
//! Each stream's rows are read from the index in one short read (no lock of the archive's), in the order the clean-up
//! takes them, and [`deleted`] goes through them once with the stream's current limits and once with its proposed ones.
//! It chooses as [`crate::store::select::next`] does; the tests below run the clean-up itself beside it and compare the
//! two segment for segment. What the proposed limits delete and the current ones would not is the estimate: clean-up
//! that happens anyway is not counted. One stream's rows are held at a time. Measured with the `retention_estimate`
//! example on a release build: 9 cameras recording one-minute segments for 60 days, 1,555,200 segments (86,400 per
//! stream), estimated going from a 30-day to a 1-day age limit: about a second, with 10 MB in use at most (M5 Max).
//!
//! Left out, as they do not depend on a stream's limits: the clean-up a drive short of space or over its footage cap
//! makes, and a removed camera's streams, which go whatever their limits.
use crate::{ArchiveReader, Result, index, reader::join_ranges};
use sw_media::StreamKey;

/// A stream's retention limits as the clean-up applies them: `max_age_us` and `max_bytes`, zero for no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Limits {
    /// Footage older than this goes, in microseconds; zero for no age limit.
    pub age_us: u64,
    /// The oldest footage goes while the stream holds more than this, in bytes; zero for no budget.
    pub bytes: u64,
}

/// One stream to estimate on this location: its limits as they are and as proposed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    /// The stream (its archive name and kind).
    pub stream: StreamKey,
    /// Its limits on this location now.
    pub current: Limits,
    /// Its limits on this location after the change.
    pub proposed: Limits,
}

/// What the change makes the clean-up delete of one stream on this location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamEstimate {
    /// The stream.
    pub stream: StreamKey,
    /// The segments the proposed limits delete that the current ones would not.
    pub segments: u64,
    /// Their bytes.
    pub bytes: u64,
    /// Their recorded time, gaps not counted: the length of the union of their intervals.
    pub recorded_us: u64,
    /// The start of the oldest of them, `None` when nothing goes.
    pub first_us: Option<i64>,
    /// The end of the newest of them, `None` when nothing goes.
    pub last_us: Option<i64>,
    /// The start of the stream's oldest footage left here once the clean-up has run with the current limits, `None`
    /// with none left.
    pub earliest_current: Option<i64>,
    /// The same with the proposed limits.
    pub earliest_proposed: Option<i64>,
}

/// What the clean-up's choice reads of a segment.
struct Row {
    wall: i64,
    end_us: Option<i64>,
    bytes: i64,
    clean: bool,
}

impl ArchiveReader {
    /// What the clean-up would delete of each of `streams` on this location if their limits changed from their
    /// current to their proposed ones, with the time now `now_us` (Unix microseconds, as the clean-up's age cutoff
    /// reads the clock), one answer per stream in order. Each stream is estimated alone: what the clean-up deletes of
    /// one stream by its limits depends on no other stream. Footage written after a stream's read is not counted.
    pub fn retention_estimate(
        &self,
        streams: &[Proposal],
        now_us: i64,
    ) -> Result<Vec<StreamEstimate>> {
        let live = index::reader(&self.cfg.index)?;
        let sound = match index::has_sounds(&live)? {
            true => "+coalesce((SELECT sum(bytes) FROM sounds WHERE video=segments.path),0)",
            false => "",
        };
        let sql = format!(
            "SELECT wall,end_us,bytes{sound},clean FROM segments WHERE stream=? ORDER BY priority,end_us,id"
        );
        streams
            .iter()
            .map(|p| {
                let name = p.stream.to_string();
                // Test builds only: the read of the stream `SW_TEST_ESTIMATE_FAIL` names fails.
                #[cfg(feature = "test-fixtures")]
                if std::env::var("SW_TEST_ESTIMATE_FAIL").is_ok_and(|fail| fail == name) {
                    return Err(crate::Error::State("injected estimate failure"));
                }
                let rows = live
                    .prepare_cached(&sql)?
                    .query_map([name], |r| {
                        Ok(Row {
                            wall: r.get(0)?,
                            end_us: r.get(1)?,
                            bytes: r.get(2)?,
                            clean: r.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let anyway = deleted(&rows, p.current, now_us)?;
                let then = deleted(&rows, p.proposed, now_us)?;
                let going = || {
                    let gone = anyway.iter().zip(&then);
                    let rows = rows.iter().zip(gone);
                    rows.filter(|(_, (anyway, then))| **then && !**anyway)
                        .map(|(row, _)| row)
                };
                let bytes: i64 = going().map(|r| r.bytes).sum();
                let (recorded_us, joined) = join_ranges(going().filter_map(Row::span).collect());
                // The oldest footage left, as the run table counts it: segments that end after they start.
                let earliest = |gone: &[bool]| {
                    let left = rows.iter().zip(gone).filter(|(_, gone)| !**gone);
                    left.filter_map(|(row, _)| row.span()).map(|s| s.0).min()
                };
                Ok(StreamEstimate {
                    stream: p.stream.clone(),
                    segments: going().count() as u64,
                    bytes: u64::try_from(bytes).unwrap_or(0),
                    recorded_us,
                    first_us: joined.first().map(|s| s.0),
                    last_us: joined.last().map(|s| s.1),
                    earliest_current: earliest(&anyway),
                    earliest_proposed: earliest(&then),
                })
            })
            .collect()
    }
}

impl Row {
    /// Its time, `None` when it has no end or ends where it starts.
    fn span(&self) -> Option<(i64, i64)> {
        let end = self.end_us.filter(|end| *end > self.wall)?;
        Some((self.wall, end))
    }
}

/// Which of a stream's `rows` the clean-up deletes under `limits`, as [`crate::store::select::next`] chooses them one at
/// a time: while the stream holds more than its byte budget, the first in their order (priority class, then end); after
/// that, those that ended before now less the age limit. Never one still open, or one of the stream's newest hour.
fn deleted(rows: &[Row], limits: Limits, now_us: i64) -> Result<Vec<bool>> {
    let limit = |value: u64| i64::try_from(value).map(|v| (v != 0).then_some(v));
    let budget = limit(limits.bytes)?;
    let expired = limit(limits.age_us)?.map(|age| now_us.saturating_sub(age));
    let newest = rows.iter().filter_map(|r| r.end_us).max();
    let last = newest.map(|end| end.saturating_sub(3_600_000_000));
    let mut used: i64 = rows.iter().map(|r| r.bytes).sum();
    let gone = rows.iter().map(|r| {
        let goes = r.clean
            && r.end_us <= last
            && r.end_us.is_some()
            && (budget.is_some_and(|budget| used > budget)
                || expired.is_some() && r.end_us <= expired);
        if goes {
            used -= r.bytes;
        }
        goes
    });
    Ok(gone.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Archive, tests::setup};
    use rusqlite::params;
    use std::collections::BTreeSet;
    use sw_media::StreamKind;

    const MINUTE: i64 = 60_000_000;
    const HOUR: i64 = 60 * MINUTE;

    /// The time now as the clean-up's age cutoff reads it, in whole seconds.
    fn now() -> i64 {
        time::OffsetDateTime::now_utc().unix_timestamp() * 1_000_000
    }

    fn key(name: &str, kind: StreamKind) -> StreamKey {
        StreamKey::new(name, kind).unwrap()
    }

    /// Indexes a sealed segment of `stream` from `wall` lasting `len`, of `bytes`, around an event or not. No file is
    /// written: the clean-up takes a missing file on a mounted drive as already gone.
    fn segment(archive: &Archive, stream: &str, wall: i64, len: i64, bytes: i64, incident: bool) {
        archive
            .core
            .lock()
            .unwrap()
            .db_for_test()
            .execute(
                "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us,incident) VALUES(?,?,?,0,?,1,?,?)",
                params![stream, format!("{stream}/day/{wall}.mp4"), wall, bytes, wall + len, incident],
            )
            .unwrap();
    }

    /// The segments the index holds, by ID.
    fn held(archive: &Archive) -> BTreeSet<i64> {
        let core = archive.core.lock().unwrap();
        let mut q = core
            .db_for_test()
            .prepare("SELECT id FROM segments")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Sets each stream's limits on the archive, as the server does after a change, and runs the clean-up's passes
    /// until one deletes nothing more.
    fn clean(archive: &Archive, limits: &[(StreamKey, Limits)]) {
        for (stream, l) in limits {
            archive
                .set_stream_limits(stream, l.age_us, l.bytes)
                .unwrap();
        }
        loop {
            let before = archive.core.lock().unwrap().stats.evictions;
            crate::store::maintain(&archive.core).unwrap();
            if archive.core.lock().unwrap().stats.evictions == before {
                break;
            }
        }
    }

    fn earliest(archive: &Archive, stream: &StreamKey) -> Option<i64> {
        archive
            .core
            .lock()
            .unwrap()
            .db_for_test()
            .query_row(
                "SELECT min(wall) FROM segments WHERE stream=? AND end_us>wall",
                [stream.to_string()],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The estimate is what the clean-up then deletes, segment for segment, beyond what it deletes
    /// anyway under the current limits. The main stream's age is lowered (the sub stream keeps older footage), the sub
    /// stream's byte cap is lowered (its footage around events goes last), and a third stream keeps its newest hour
    /// whatever its limit says.
    #[test]
    fn the_estimate_is_what_the_clean_up_then_deletes_beyond_what_it_deletes_anyway() {
        let dir = tempfile::tempdir().unwrap();
        let archive = Archive::open(setup(dir.path())).unwrap();
        let now = now();
        let (main, sub, door) = (
            key("gate", StreamKind::Main),
            key("gate", StreamKind::Sub),
            key("door", StreamKind::Main),
        );
        // A minute every ten minutes over 40 hours on main, and over 60 hours on sub with every third one around an
        // event, each segment starting half a minute past the ten so no end lies near an hour's cutoff.
        for i in 0..240 {
            let wall = now - 40 * HOUR + i * 10 * MINUTE + MINUTE / 2;
            segment(&archive, "gate/main", wall, MINUTE, 1_000, false);
        }
        for i in 0..360 {
            let wall = now - 60 * HOUR + i * 10 * MINUTE + MINUTE / 2;
            segment(&archive, "gate/sub", wall, MINUTE, 100, i % 3 == 0);
        }
        for i in 0..30 {
            let wall = now - 5 * HOUR + i * 10 * MINUTE + MINUTE / 2;
            segment(&archive, "door/main", wall, MINUTE, 10, false);
        }
        let current = [
            (
                main.clone(),
                Limits {
                    age_us: 30 * HOUR as u64,
                    bytes: 0,
                },
            ),
            (
                sub.clone(),
                Limits {
                    age_us: 0,
                    bytes: 30_000,
                },
            ),
            (door.clone(), Limits::default()),
        ];
        let proposed = [
            (
                main.clone(),
                Limits {
                    age_us: 12 * HOUR as u64,
                    bytes: 0,
                },
            ),
            (
                sub.clone(),
                Limits {
                    age_us: 0,
                    bytes: 12_000,
                },
            ),
            (
                door.clone(),
                Limits {
                    age_us: MINUTE as u64,
                    bytes: 0,
                },
            ),
        ];
        let proposals: Vec<Proposal> = current
            .iter()
            .zip(&proposed)
            .map(|((stream, current), (_, proposed))| Proposal {
                stream: stream.clone(),
                current: *current,
                proposed: *proposed,
            })
            .collect();
        let estimate = archive
            .reader()
            .retention_estimate(&proposals, now)
            .unwrap();

        let all = held(&archive);
        clean(&archive, &current);
        let anyway = held(&archive);
        let after_current: Vec<_> = [&main, &sub, &door].map(|s| earliest(&archive, s)).into();
        clean(&archive, &proposed);
        let left = held(&archive);
        let after_proposed: Vec<_> = [&main, &sub, &door].map(|s| earliest(&archive, s)).into();
        assert!(
            anyway.len() < all.len(),
            "the current limits delete something anyway"
        );

        // Segment for segment: what the proposed limits delete beyond the current ones, stream by stream.
        let gone: BTreeSet<i64> = anyway.difference(&left).copied().collect();
        let counted: u64 = estimate.iter().map(|e| e.segments).sum();
        assert_eq!(counted, gone.len() as u64);
        for (e, (stream, _)) in estimate.iter().zip(&current) {
            assert_eq!(&e.stream, stream);
        }
        assert_eq!(
            estimate
                .iter()
                .map(|e| e.earliest_current)
                .collect::<Vec<_>>(),
            after_current
        );
        assert_eq!(
            estimate
                .iter()
                .map(|e| e.earliest_proposed)
                .collect::<Vec<_>>(),
            after_proposed
        );

        // Main: 12 h kept, so the footage from 30 h to 12 h ago goes, 108 minutes of it, gaps not counted.
        let m = &estimate[0];
        assert_eq!(m.segments, 108);
        assert_eq!(m.bytes, 108_000);
        assert_eq!(m.recorded_us, 108 * MINUTE as u64);
        assert!(m.first_us.unwrap() >= now - 30 * HOUR && m.last_us.unwrap() <= now - 12 * HOUR);
        // Sub: 36,000 bytes held; 30,000 are kept anyway and 12,000 now, so 180 more segments go.
        let s = &estimate[1];
        assert_eq!(s.bytes, 18_000);
        // The door keeps its newest hour: its oldest footage left starts within the hour before its newest end.
        let d = &estimate[2];
        let newest_end = now - 5 * HOUR + 29 * 10 * MINUTE + MINUTE / 2 + MINUTE;
        assert!(d.earliest_proposed.unwrap() > newest_end - HOUR);
        assert_eq!(d.segments, 24);
        assert_eq!(d.earliest_current, Some(now - 5 * HOUR + MINUTE / 2));
    }

    /// A lowered byte cap takes the continuous footage first, oldest first, and the footage around events only once
    /// none is left, as the clean-up does; the estimate gives the time and the dates that go.
    #[test]
    fn a_lowered_byte_cap_takes_continuous_footage_before_footage_around_events() {
        let dir = tempfile::tempdir().unwrap();
        let archive = Archive::open(setup(dir.path())).unwrap();
        let now = now();
        let main = key("gate", StreamKind::Main);
        // Ten hours: the five even ones around events, written first (so their IDs are lower), then the five odd
        // ones continuous.
        for h in (0..10).step_by(2) {
            segment(
                &archive,
                "gate/main",
                now - (10 - h) * HOUR,
                MINUTE,
                100,
                true,
            );
        }
        for h in (1..10).step_by(2) {
            segment(
                &archive,
                "gate/main",
                now - (10 - h) * HOUR,
                MINUTE,
                100,
                false,
            );
        }
        let estimate = archive
            .reader()
            .retention_estimate(
                &[Proposal {
                    stream: main.clone(),
                    current: Limits::default(),
                    proposed: Limits {
                        age_us: 0,
                        bytes: 450,
                    },
                }],
                now,
            )
            .unwrap();
        // 1,000 bytes held, 450 allowed: six segments go. First the four oldest continuous ones (the fifth is the
        // stream's newest, within its newest hour), then the two oldest around events.
        let e = &estimate[0];
        assert_eq!(
            (e.segments, e.bytes, e.recorded_us),
            (6, 600, 6 * MINUTE as u64)
        );
        assert_eq!(e.first_us, Some(now - 10 * HOUR));
        clean(
            &archive,
            &[(
                main.clone(),
                Limits {
                    age_us: 0,
                    bytes: 450,
                },
            )],
        );
        assert_eq!(held(&archive).len(), 4);
        assert_eq!(earliest(&archive, &main), e.earliest_proposed);
    }

    /// Nothing changes, nothing is counted, even where the current limits delete something.
    #[test]
    fn limits_that_do_not_change_count_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let archive = Archive::open(setup(dir.path())).unwrap();
        let now = now();
        for h in 0..10 {
            segment(
                &archive,
                "gate/sub",
                now - (10 - h) * HOUR,
                MINUTE,
                100,
                false,
            );
        }
        let limits = Limits {
            age_us: 3 * HOUR as u64,
            bytes: 0,
        };
        let e = archive
            .reader()
            .retention_estimate(
                &[Proposal {
                    stream: key("gate", StreamKind::Sub),
                    current: limits,
                    proposed: limits,
                }],
                now,
            )
            .unwrap()
            .remove(0);
        assert_eq!(
            (e.segments, e.bytes, e.recorded_us, e.first_us),
            (0, 0, 0, None)
        );
        assert_eq!(e.earliest_current, e.earliest_proposed);
        assert_eq!(e.earliest_current, Some(now - 3 * HOUR));
    }
}
