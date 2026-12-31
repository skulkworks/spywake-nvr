//! The footage state of a stream for a timeline: where the open run started, where the last one ended, and the
//! earliest retained time. Read from the run table and the writer's in-memory tail in one snapshot, without media.
use super::ArchiveReader;
use crate::{
    Result, index,
    playback::CONTIGUITY_US,
    runs::{self, Run},
};
use sw_media::StreamKey;

/// A stream whose newest picture is older than this is not recording, even with a segment still open.
pub(crate) const STALE_US: i64 = 5_000_000;

/// Footage of one stream, as the `footage` mirror kind publishes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footage {
    /// Start of the run being recorded now; None when the stream is not recording.
    pub recording_since_us: Option<i64>,
    /// Exclusive end of the newest run that has ended, if any.
    pub last_end_us: Option<i64>,
    /// Start of the oldest retained footage.
    pub earliest_us: i64,
    /// Increases when footage already indexed changed other than at its newest or oldest end.
    pub rewrites: u64,
}

/// Spans of the writer's in-memory tail of a stream, oldest first.
fn tail_spans(core: &crate::store::Store, stream: &str) -> Vec<(i64, i64)> {
    core.recent
        .get(stream)
        .into_iter()
        .flatten()
        .filter_map(|((wall, _), tail)| {
            let end = tail
                .written
                .iter()
                .chain(&tail.pending)
                .map(|p| p.end())
                .max()?;
            (end > *wall).then_some((*wall, end))
        })
        .collect()
}
/// Extend runs (oldest first) with tail spans, which are never older than the newest indexed picture.
fn extend(runs: &mut Vec<Run>, spans: Vec<(i64, i64)>) {
    for (start, end) in spans {
        match runs.last_mut() {
            Some(last) if start <= last.end.saturating_add(CONTIGUITY_US) => {
                last.recorded += (end - start.max(last.end)).max(0);
                last.end = last.end.max(end);
            }
            _ => runs.push(Run {
                start,
                end,
                recorded: end - start,
            }),
        }
    }
}

/// One storage location's index, read through one connection for any number of streams and requests: what the
/// every-second footage read and `GET /coverage` use.
pub struct IndexReader {
    reader: ArchiveReader,
    db: rusqlite::Connection,
}

/// The writer's tail spans of a stream, and whether the stream has an open segment.
type Tail = (Vec<(i64, i64)>, bool);
/// A read transaction, and each stream's tail.
type Snapshot<'a> = (rusqlite::Transaction<'a>, Vec<Tail>);
/// One read snapshot of the index taken while the writer's state is held, as `bind` does.
fn snapshot<'a>(
    reader: &ArchiveReader,
    db: &'a mut rusqlite::Connection,
    streams: &[String],
) -> Result<Snapshot<'a>> {
    let tx = db.transaction()?;
    let core = reader.lock_core()?;
    tx.prepare_cached("SELECT id FROM recovery")?
        .query_row([], |_| Ok(()))?;
    // A read-only reader sees no writer's tail and no open segment.
    let tails = streams
        .iter()
        .map(|stream| {
            core.as_ref().map_or((Vec::new(), false), |core| {
                (
                    tail_spans(core, stream),
                    core.recording.contains(stream.as_str()),
                )
            })
        })
        .collect();
    drop(core);
    Ok((tx, tails))
}

impl IndexReader {
    /// How long a read waits for a busy index before it fails. The every-second footage read sets it short, so a
    /// busy location is skipped for that second.
    pub fn busy_timeout(&self, wait: std::time::Duration) -> Result<()> {
        Ok(self.db.busy_timeout(wait)?)
    }

    /// Footage of a stream at time `now_us` (the clock pictures are stamped with), or None when it has nothing
    /// retained and is not recording.
    pub fn footage(&mut self, key: &StreamKey, now_us: i64) -> Result<Option<Footage>> {
        let read = self.footage_batch(std::slice::from_ref(key), now_us)?;
        Ok(read.into_iter().next().flatten())
    }

    /// [`IndexReader::footage`] of each of `keys`, in their order, from one snapshot.
    pub fn footage_batch(
        &mut self,
        keys: &[StreamKey],
        now_us: i64,
    ) -> Result<Vec<Option<Footage>>> {
        let streams: Vec<String> = keys.iter().map(StreamKey::to_string).collect();
        let (db, tails) = snapshot(&self.reader, &mut self.db, &streams)?;
        let read = |(stream, (spans, open)): (&String, Tail)| {
            let (earliest, mut runs, rewrites) = runs::newest(&db, stream)?;
            extend(&mut runs, spans);
            let Some(newest) = runs.last().copied() else {
                return Ok(None);
            };
            let recording = open && newest.end >= now_us.saturating_sub(STALE_US);
            let previous = runs.len().checked_sub(2).map(|i| runs[i].end);
            Ok(Some(Footage {
                recording_since_us: recording.then_some(newest.start),
                last_end_us: if recording {
                    previous
                } else {
                    Some(newest.end)
                },
                earliest_us: earliest.unwrap_or(newest.start).min(newest.start),
                rewrites,
            }))
        };
        streams.iter().zip(tails).map(read).collect()
    }

    /// Runs of a stream that overlap `[start, end)`, unclipped and oldest first, including pictures the writer holds
    /// in memory, and the start of the stream's oldest retained footage. Reads the run table only, never media, and
    /// in pages, so what it holds does not depend on how many runs there are.
    pub fn runs(&mut self, key: &StreamKey, start: i64, end: i64) -> Result<RunCursor<'_>> {
        ensure!(start < end, "empty interval");
        let stream = key.to_string();
        let (db, mut tails) = snapshot(&self.reader, &mut self.db, std::slice::from_ref(&stream))?;
        let spans = tails.pop().map_or_else(Vec::new, |(spans, _)| spans);
        let (earliest, _, _) = runs::newest(&db, &stream)?;
        let earliest = earliest.or(spans.first().map(|s| s.0));
        // An unfolded part is seen only inside the writer's own transaction; it is read whole.
        let unfolded = runs::dirty(&db, &stream)?
            .then(|| runs::overlapping(&db, &stream, start, end))
            .transpose()?
            .map(Vec::into_iter);
        let lower: i64 = db
            .prepare_cached("SELECT coalesce(max(start_us),-9223372036854775808) FROM runs WHERE stream=? AND start_us<=?")?
            .query_row(rusqlite::params![stream, start], |r| r.get(0))?;
        Ok(RunCursor {
            db,
            stream,
            start,
            end,
            from: lower,
            first: true,
            page: Default::default(),
            unfolded,
            held: None,
            spans: Some(spans),
            earliest,
        })
    }
}

/// Runs of one stream read in pages; see `IndexReader::runs`.
pub struct RunCursor<'a> {
    db: rusqlite::Transaction<'a>,
    stream: String,
    start: i64,
    end: i64,
    /// Start of the next page: at or after it on the first page, after it later.
    from: i64,
    first: bool,
    page: std::collections::VecDeque<Run>,
    unfolded: Option<std::vec::IntoIter<Run>>,
    /// The newest stored run read so far, held back so the writer's tail can extend it.
    held: Option<Run>,
    /// The writer's tail, until it has been applied.
    spans: Option<Vec<(i64, i64)>>,
    /// Start of the stream's oldest retained footage, anywhere.
    pub earliest: Option<i64>,
}
const PAGE: i64 = 256;
impl RunCursor<'_> {
    fn stored(&mut self) -> Result<Option<Run>> {
        if let Some(unfolded) = &mut self.unfolded {
            return Ok(unfolded.next());
        }
        if self.page.is_empty() && self.from < self.end {
            let sql = if self.first {
                "SELECT start_us,end_us,recorded_us FROM runs WHERE stream=? AND start_us>=? AND start_us<? ORDER BY start_us LIMIT ?"
            } else {
                "SELECT start_us,end_us,recorded_us FROM runs WHERE stream=? AND start_us>? AND start_us<? ORDER BY start_us LIMIT ?"
            };
            self.first = false;
            let rows = self
                .db
                .prepare_cached(sql)?
                .query_map(
                    rusqlite::params![self.stream, self.from, self.end, PAGE],
                    |r| {
                        Ok(Run {
                            start: r.get(0)?,
                            end: r.get(1)?,
                            recorded: r.get(2)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if (rows.len() as i64) < PAGE {
                self.from = self.end;
            }
            if let Some(last) = rows.last() {
                self.from = self.from.max(last.start);
            }
            self.page.extend(rows);
        }
        Ok(self.page.pop_front())
    }
    /// The next run overlapping the interval, oldest first.
    pub fn next_run(&mut self) -> Result<Option<Run>> {
        loop {
            let run = match self.stored()? {
                Some(run) => self.held.replace(run),
                None => {
                    // The stored runs are done: the writer's tail extends the newest, then follows it.
                    if let Some(spans) = self.spans.take() {
                        let mut tail: Vec<Run> = self.held.take().into_iter().collect();
                        extend(&mut tail, spans);
                        self.unfolded = Some(tail.into_iter());
                        self.page.clear();
                        self.from = self.end;
                        continue;
                    }
                    self.held.take()
                }
            };
            match run {
                Some(r) if r.end > self.start && r.start < self.end => return Ok(Some(r)),
                Some(_) => continue,
                None if self.held.is_none() && self.spans.is_none() => return Ok(None),
                None => continue,
            }
        }
    }
}

impl ArchiveReader {
    /// A reader of this location's index with its own connection, for reading many streams.
    pub fn index_reader(&self) -> Result<IndexReader> {
        Ok(IndexReader {
            reader: self.clone(),
            db: index::reader(&self.cfg.index)?,
        })
    }

    /// Footage of a stream at time `now_us`, or None when it has nothing retained and is not recording.
    pub fn footage(&self, key: &StreamKey, now_us: i64) -> Result<Option<Footage>> {
        self.index_reader()?.footage(key, now_us)
    }

    /// Runs of a stream that overlap `[start, end)`, unclipped and oldest first, including pictures the writer holds
    /// in memory, and the start of the stream's oldest retained footage. Reads the run table only, never media.
    pub fn runs(&self, key: &StreamKey, start: i64, end: i64) -> Result<(Option<i64>, Vec<Run>)> {
        let mut reader = self.index_reader()?;
        let mut cursor = reader.runs(key, start, end)?;
        let mut runs = vec![];
        while let Some(r) = cursor.next_run()? {
            runs.push(r);
        }
        Ok((cursor.earliest, runs))
    }

    /// A counter that moves whenever a stream starts or stops holding an open segment. Polling it is cheap; read
    /// `footage` again when it moves.
    /// A read-only reader's counter never moves.
    pub fn footage_generation(&self) -> Result<u64> {
        Ok(self.lock_core()?.map_or(0, |core| core.footage_generation))
    }
}

#[cfg(test)]
mod tests {
    use crate::{Archive, tests::setup};
    use sw_media::{StreamKey, StreamKind};

    /// A day of a stream that recorded one second in every two is read in pages of at most `PAGE` runs,
    /// holding back one, with every run in order.
    #[test]
    fn runs_of_a_stream_that_flaps_every_two_seconds_are_read_in_pages() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(setup(dir.path())).unwrap();
        archive
            .core
            .lock()
            .unwrap()
            .execute_for_test(
                "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<43199)
                 INSERT INTO segments(stream,path,wall,rtp,end_us,clean)
                 SELECT 'gate/main','gate/main/'||i||'.mp4',i*2000000,0,i*2000000+1000000,1 FROM n",
            )
            .unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let mut index = archive.reader().index_reader().unwrap();
        // The same connection serves several reads.
        for _ in 0..2 {
            let mut cursor = index.runs(&key, 0, 86_400_000_000).unwrap();
            assert_eq!(cursor.earliest, Some(0));
            let mut count = 0i64;
            while let Some(run) = cursor.next_run().unwrap() {
                assert_eq!(
                    (run.start, run.end),
                    (count * 2_000_000, count * 2_000_000 + 1_000_000)
                );
                assert!(cursor.page.len() as i64 <= super::PAGE);
                count += 1;
            }
            assert_eq!(count, 43_200);
        }
        archive.shutdown().unwrap();
    }

    /// Measured: one pass of the every-second footage read over ten cameras with both streams, thirty days
    /// each in one-minute segments, through one kept connection. Run in a release build:
    /// `cargo test --release -p sw-store footage_pass -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timed measurement; run in a release build"]
    fn footage_pass_over_ten_cameras_with_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(setup(dir.path())).unwrap();
        let base = 1_800_000_000_000_000i64;
        let streams: Vec<StreamKey> = (0..10)
            .flat_map(|c| {
                [StreamKind::Main, StreamKind::Sub]
                    .map(|k| StreamKey::new(&format!("cam{c}"), k).unwrap())
            })
            .collect();
        for key in &streams {
            archive
                .core
                .lock()
                .unwrap()
                .execute_for_test(&format!(
                    "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<43199)
                     INSERT INTO segments(stream,path,wall,rtp,clean,end_us)
                     SELECT '{key}','{key}/'||i||'.mp4',{base}+i*60000000,0,1,{base}+i*60000000+60000000 FROM n
                     WHERE i%360<>359"
                ))
                .unwrap();
        }
        let now = base + 30 * 86_400_000_000;
        let mut index = archive.reader().index_reader().unwrap();
        let mut passes = vec![];
        for _ in 0..50 {
            let started = std::time::Instant::now();
            for key in &streams {
                assert!(index.footage(key, now).unwrap().is_some());
            }
            passes.push(started.elapsed());
        }
        let first = passes[0];
        passes.sort();
        eprintln!(
            "footage pass over 20 streams: first {first:?}, then median {:?}, worst {:?}",
            passes[passes.len() / 2],
            passes[passes.len() - 1]
        );
        archive.shutdown().unwrap();
    }
}
