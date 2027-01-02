//! Read-only bindings over a finite half-open interval. SQLite snapshots never span media I/O.
mod beside;
mod coverage;
mod cursor;
mod export;
mod footage;
mod lookup;
mod removal;
use crate::{
    Config, Error, Result, index, mp4,
    playback::{self, Payload},
    store,
};
pub use coverage::CoveragePage;
pub use cursor::{Playback, PlaybackItem};
#[cfg(any(test, feature = "test-fixtures"))]
pub use export::fake_sound;
pub use export::{ExportLimits, ExportPart, ExportStream, SoundFit, SoundPart};
pub use footage::{Footage, IndexReader, RunCursor};
pub use lookup::Travel;
pub(crate) use removal::quarantine_counts_at;
pub use removal::{StreamFigures, join_ranges};
use rusqlite::{Connection, params};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use sw_media::{Parameters, StreamKey};

/// A stable saved picture identity. Sequence distinguishes tied presentation times.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Position {
    /// Presentation timestamp in Unix microseconds.
    pub wall_us: i64,
    /// Recorded decode sequence.
    pub sequence: u64,
}

/// Cost of decoding from the preceding key through the selected picture, inclusive.
#[derive(Clone, Copy, Debug)]
pub struct DecodeCost {
    /// First independent picture of the decode chain.
    pub key: Position,
    /// Number of compressed pictures including the target.
    pub pictures: u64,
    /// Input payload bytes including the target.
    pub bytes: u64,
    /// Presentation-time distance from key to target in microseconds.
    pub span_us: u64,
}
impl DecodeCost {
    /// Whether the dependency chain fits the v0 interactive seek budget.
    pub fn interactive(&self) -> bool {
        self.pictures <= 128 && self.span_us <= 8_000_000 && self.bytes <= 32 * 1024 * 1024
    }
}

/// Cloneable entry point for independent archive reads.
#[derive(Clone)]
pub struct ArchiveReader {
    pub(crate) cfg: Arc<Config>,
    /// The archive's writer state, or None for a reader opened with [`ArchiveReader::open_read_only`], which sees
    /// only what the writer has committed to the index.
    pub(super) core: Option<Arc<Mutex<store::Store>>>,
}

/// Finite recording binding. Keeps segment watermarks and a bounded tail of frame
/// metadata. Each picture and export fragment is acquired when requested.
pub struct RecordingRange {
    reader: ArchiveReader,
    db: Connection,
    stream: String,
    start: i64,
    end: i64,
    segments: Vec<Segment>,
    /// The newest fragment of sound when the binding was captured.
    sound_mark: i64,
    /// Where the coverage of a binding that follows recording stands, so extending it folds only what changed.
    cover: coverage::Checkpoint,
}

/// What extending a binding took in.
pub struct Extension {
    /// The binding's newest footage moved later.
    pub grew: bool,
    /// Coverage from interval `.0` on, replacing what was there before; the intervals before it are unchanged. None
    /// when no segment changed.
    pub coverage: Option<(usize, Vec<(i64, i64)>)>,
}

#[derive(Clone)]
struct Frame {
    pos: Position,
    tick: i64,
    sample: mp4::Sample,
    byte_end: u64,
    off: Option<u64>,
}
impl Frame {
    fn end(&self) -> i64 {
        self.pos
            .wall_us
            .saturating_add((i64::from(self.sample.duration) * 1_000_000 + 89999) / 90000)
    }
}
#[derive(Clone)]
struct Located {
    segment: usize,
    frame: Frame,
}
struct Segment {
    legacy_init: std::cell::OnceCell<Vec<u8>>,
    format_id: Option<i64>,
    path: PathBuf,
    wall: i64,
    end: i64,
    committed: Option<(i64, i64)>,
    tail: Vec<Frame>,
}
impl ArchiveReader {
    /// A reader of an archive that another process (a running server) may be recording into, opened without the
    /// archive's writer lock and without starting any worker: it never takes or waits for the lock, never writes the
    /// index (it opens it read-only) and never touches a segment for writing. It sees what the writer has committed
    /// to the index, not the pictures the writer still holds in memory (the newest seconds of a stream being
    /// recorded). A segment that retention removes while a [`Playback`] reads it is skipped, and the cursor goes on
    /// after a gap. Fails when the index does not exist.
    pub fn open_read_only(cfg: Config) -> Result<ArchiveReader> {
        // Opened once here so a missing or unreadable index fails now rather than at the first read.
        index::reader(&cfg.index)?;
        Ok(ArchiveReader {
            cfg: Arc::new(cfg),
            core: None,
        })
    }

    /// The writer's state, locked; None for a read-only reader.
    pub(crate) fn lock_core(&self) -> Result<Option<std::sync::MutexGuard<'_, store::Store>>> {
        self.core
            .as_ref()
            .map(|core| {
                core.lock()
                    .map_err(|_| Error::State("archive lock poisoned"))
            })
            .transpose()
    }

    /// Capture a finite range; its start may require a key from earlier in the same segment.
    pub fn bind(&self, key: &StreamKey, start: i64, end: i64) -> Result<RecordingRange> {
        ensure!(start < end, "empty interval");
        let stream = key.to_string();
        let mut db = index::reader(&self.cfg.index)?;
        let sound_mark = crate::sound::newest(self, &db)?;
        let segments = self.capture(&mut db, &stream, start, end)?;
        Ok(RecordingRange {
            sound_mark,
            reader: self.clone(),
            db,
            stream,
            start,
            end,
            segments,
            cover: Default::default(),
        })
    }
    /// The segments of one stream overlapping an interval, with the writer's tail pictures, as one consistent copy.
    fn capture(
        &self,
        db: &mut Connection,
        stream: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<Segment>> {
        let tx = db.transaction()?;
        let recent = {
            let core = self.lock_core()?;
            tx.query_row("SELECT id FROM recovery", [], |_| Ok(()))?;
            core.and_then(|core| core.recent.get(stream).cloned())
                .unwrap_or_default()
        };
        let mut entries = BTreeMap::new();
        {
            let mut q=tx.prepare_cached("SELECT id,path,wall,end_us,bytes,format_id FROM segments WHERE stream=?1 AND wall<?3
                AND wall>=coalesce((SELECT wall FROM segments WHERE stream=?1 AND wall<?2 AND +end_us IS NOT NULL ORDER BY wall DESC LIMIT 1),
                    -9223372036854775808)
                ORDER BY wall,id")?;
            for row in q.query_map(params![stream, start, end], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })? {
                let (id, path, wall, last, bytes, format_id) = row?;
                let path = PathBuf::from(path);
                entries.insert(
                    (wall, path.clone()),
                    Segment {
                        legacy_init: Default::default(),
                        format_id,
                        path,
                        wall,
                        end: last.unwrap_or(wall),
                        committed: Some((id, bytes)),
                        tail: vec![],
                    },
                );
            }
        }
        tx.commit()?;
        for ((wall, path), tail) in recent {
            if wall >= end {
                continue;
            }
            let path = path.strip_prefix(&self.cfg.root)?.to_owned();
            let segment = entries
                .entry((wall, path.clone()))
                .or_insert_with(|| Segment {
                    legacy_init: Default::default(),
                    format_id: tail.format_id,
                    path,
                    wall,
                    end: wall,
                    committed: None,
                    tail: vec![],
                });
            for p in tail.written.into_iter().chain(tail.pending) {
                let frame = Frame {
                    pos: Position {
                        wall_us: p.wall,
                        sequence: p.sequence,
                    },
                    tick: p.camera_tick,
                    sample: p.sample,
                    byte_end: p.byte_end,
                    off: match p.payload {
                        Payload::Disk(off) => Some(off),
                        Payload::Buffered { .. } => None,
                    },
                };
                segment.end = segment.end.max(frame.end());
                segment.tail.push(frame);
            }
        }
        let mut segments = entries.into_values().collect::<Vec<_>>();
        segments.retain(|s| s.end > s.wall || !s.tail.is_empty());
        segments.sort_by_key(|s| (s.wall, index::base_sequence(&s.path, s.wall)));
        Ok(segments)
    }

    /// Latest independent picture at or before the requested time, including buffered footage.
    pub fn keyframe_before(&self, key: &StreamKey, at: i64) -> Result<Option<Position>> {
        let range = self.bind(key, at.min(i64::MAX - 1), at.saturating_add(1))?;
        Ok(range
            .find(
                Position {
                    wall_us: at,
                    sequence: u64::MAX,
                },
                false,
                true,
                true,
            )?
            .map(|x| x.frame.pos))
    }

    /// Maximal playable intervals, clipped to the request and split on source or format changes.
    pub fn coverage(&self, key: &StreamKey, start: i64, end: i64) -> Result<Vec<(i64, i64)>> {
        Ok(self
            .coverage_page(key, start, end, usize::MAX, None)?
            .intervals)
    }
}
impl RecordingRange {
    pub(crate) fn reader(&self) -> &ArchiveReader {
        &self.reader
    }
    pub(crate) fn stream(&self) -> &str {
        &self.stream
    }
    pub(crate) fn sound_mark(&self) -> i64 {
        self.sound_mark
    }
    /// The binding's segments: file, start and end.
    pub(crate) fn places(&self) -> impl Iterator<Item = (PathBuf, i64, i64)> + '_ {
        let all = self.segments.iter();
        all.map(|s| (s.path.clone(), s.wall, s.end))
    }
    /// Add what was recorded since this binding was captured, up to its end, for a binding that follows recording.
    /// Pictures already captured keep their places, so positions and cursors over the binding stay valid; a segment
    /// pruned since stays listed and reads as pruned. Only the segments from the newest one with an end on are read
    /// again, and coverage is folded again only from there.
    pub fn extend(&mut self) -> Result<Extension> {
        fn newest(segments: &[Segment]) -> Option<i64> {
            segments.iter().map(|s| s.end).max()
        }
        let before = newest(&self.segments);
        let from = self
            .segments
            .last()
            .map_or(self.start, |s| s.wall.max(self.start))
            .min(self.end.saturating_sub(1));
        self.sound_mark = crate::sound::newest(&self.reader, &self.db)?;
        let fresh = self
            .reader
            .capture(&mut self.db, &self.stream, from, self.end)?;
        let order = |s: &Segment| (s.wall, index::base_sequence(&s.path, s.wall));
        let mut changed: Option<usize> = None;
        for s in fresh {
            // Segments are in wall order: the copy of an older one is found among those at its wall or later.
            let found = self
                .segments
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, old)| old.wall >= s.wall)
                .find(|(_, old)| old.wall == s.wall && old.path == s.path)
                .map(|(i, _)| i);
            if let Some(i) = found {
                // The new copy is consistent on its own: pictures that left the writer's tail are now committed.
                let old = &mut self.segments[i];
                let (end, format_id) = (old.end.max(s.end), old.format_id.or(s.format_id));
                // Coverage depends on a segment's end and format only.
                if (end, format_id) != (old.end, old.format_id) {
                    changed = Some(changed.map_or(i, |c| c.min(i)));
                }
                old.end = end;
                old.committed = s.committed.or(old.committed);
                old.tail = s.tail;
                old.format_id = format_id;
            } else if self
                .segments
                .last()
                .is_none_or(|last| order(last) < order(&s))
            {
                changed = Some(changed.unwrap_or(self.segments.len()));
                self.segments.push(s);
            }
        }
        let coverage = changed.map(|i| {
            let base = if i >= self.cover.at {
                self.cover
            } else {
                coverage::Checkpoint::default()
            };
            self.refold(base)
        });
        Ok(Extension {
            grew: newest(&self.segments) > before,
            coverage,
        })
    }
    fn init(&self, i: usize) -> Result<Vec<u8>> {
        let mut f = self
            .reader
            .cfg
            .open_segment(&self.segments[i].path, false)
            .map_err(media_error)?;
        Ok(mp4::read_init(&mut f)?)
    }
    fn same_format(&self, left: usize, right: usize) -> Result<bool> {
        match (
            self.segments[left].format_id,
            self.segments[right].format_id,
        ) {
            (Some(a), Some(b)) => Ok(a == b),
            _ => match (self.format_init(left), self.format_init(right)) {
                (Ok(a), Ok(b)) => Ok(a == b),
                (Err(Error::Pruned), _) | (_, Err(Error::Pruned)) => Ok(false),
                (Err(e), _) | (_, Err(e)) => Err(e),
            },
        }
    }
    fn format_init(&self, i: usize) -> Result<Vec<u8>> {
        if let Some(init) = self.indexed_init(i)? {
            return Ok(init);
        }
        let init = self.init(i)?;
        self.remember_init(i, &init)?;
        Ok(init)
    }
    /// A segment's init box as the index (or an earlier read of this binding) has it, without opening its file.
    fn indexed_init(&self, i: usize) -> Result<Option<Vec<u8>>> {
        use rusqlite::OptionalExtension;
        let segment = &self.segments[i];
        let path = segment
            .path
            .to_str()
            .ok_or(Error::State("invalid segment path"))?;
        if let Some(init)=self.db.query_row("SELECT init FROM formats WHERE id=coalesce(?1,(SELECT format_id FROM segments WHERE path=?2))",
            params![segment.format_id,path], |r|r.get(0)).optional()? { return Ok(Some(init)); }
        Ok(segment.legacy_init.get().cloned())
    }
    /// Keep an init box read from a segment's file, in this binding and, for a segment the index has no format for,
    /// in the index.
    fn remember_init(&self, i: usize, init: &[u8]) -> Result<()> {
        let segment = &self.segments[i];
        let path = segment
            .path
            .to_str()
            .ok_or(Error::State("invalid segment path"))?;
        let _ = segment.legacy_init.set(init.to_vec());
        // A read-only reader never writes the index: the init box stays in this binding only.
        if segment.format_id.is_none()
            && let Some(mut core) = self.reader.lock_core()?
        {
            core.cache_format(path, init)?;
        }
        Ok(())
    }
    fn reset(&self, i: usize) -> bool {
        self.segments[i]
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.split('~').any(|p| p == "r"))
    }
}
fn media_error(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        Error::Pruned
    } else {
        Error::Io(e)
    }
}
