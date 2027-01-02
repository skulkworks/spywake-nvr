//! A stream's recorded sound, read beside its pictures. Blocking, as every read of the archive.
use crate::{
    ArchiveReader, Config, RecordingRange, Result, index, join_ranges,
    sound_mp4::{self, Block},
    store::{RecentSound, sound::BREAK_US},
};
use bytes::Bytes;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::Arc,
};
use sw_media::{SoundFormat, StreamKey};

/// One recorded block, without its bytes.
#[derive(Clone, Debug)]
pub struct SoundPiece {
    /// When its first sample was heard, on the clock of the stream's pictures.
    pub wall_us: i64,
    /// How long it lasts.
    pub duration_us: u32,
    /// How many bytes [`Sounds::read`] gives for it.
    pub bytes: u32,
    /// Its format, the same `Arc` for blocks that follow each other in one format.
    pub format: Arc<SoundFormat>,
}

/// A fragment of a file of sound.
#[derive(Clone)]
struct Fragment {
    path: Arc<PathBuf>,
    format: Arc<SoundFormat>,
    wall: i64,
    end: i64,
    off: u64,
    packed: Vec<u8>,
}
/// A segment whose sound may be asked for.
struct Place {
    video: PathBuf,
    wall: i64,
}
/// A fragment whose bytes were read, for the blocks of it that are asked for next.
struct Loaded {
    blocks: Vec<Block>,
    bytes: Bytes,
}
impl Loaded {
    fn block(&self, piece: &SoundPiece) -> Option<Bytes> {
        let mut from = 0usize;
        for block in &self.blocks {
            let to = from + block.size as usize;
            if block.wall == piece.wall_us && block.size == piece.bytes {
                return (to <= self.bytes.len()).then(|| self.bytes.slice(from..to));
            }
            from = to;
        }
        None
    }
}

/// Recorded blocks in the order of time. What can't be read is left out: sound never fails a picture's reader.
///
/// Two of them from one binding give the same blocks, however much was recorded in between, unless sound is deleted.
pub struct Sounds {
    cfg: Arc<Config>,
    /// None when there is nothing to read from.
    db: Option<Connection>,
    places: Vec<Place>,
    /// The newest fragment that counts.
    mark: i64,
    /// Fragments the index hadn't committed when this began.
    recent: Vec<RecentSound>,
    from: i64,
    to: i64,
    /// Where going through the blocks stands: the next place, and what is left of the last one.
    next: usize,
    fragments: VecDeque<Fragment>,
    blocks: VecDeque<(Block, Arc<SoundFormat>)>,
    /// The fragment those are from, with all its blocks.
    going: Option<(Fragment, Vec<Block>)>,
    last: i64,
    formats: HashMap<i64, Option<Arc<SoundFormat>>>,
    /// Where reading them stands: the fragments of one place, the file, and the fragment that is in memory.
    found: Option<(usize, Vec<Fragment>)>,
    file: Option<(Arc<PathBuf>, File)>,
    loaded: Option<Loaded>,
    /// The last file that couldn't be opened or read: deleted meanwhile, or damaged. It isn't tried again for each block.
    lost: Option<Arc<PathBuf>>,
}

impl Sounds {
    /// Goes on with the blocks that start in `[from, to)`, as [`RecordingRange::sounds_now`] finds them, or with `now` false
    /// as [`RecordingRange::sounds`] does, without opening anything anew. `range` is the binding this was made from.
    pub fn turn_to(&mut self, range: &RecordingRange, from: i64, to: i64, now: bool) -> Result<()> {
        let mark = if now { i64::MAX } else { range.sound_mark() };
        self.recent = range.recent_sounds(mark)?;
        self.places = range.sound_places(from, to);
        (self.mark, self.from, self.to) = (mark, from, to);
        (self.next, self.last, self.found) = (0, i64::MIN, None);
        self.fragments.clear();
        self.blocks.clear();
        Ok(())
    }

    /// The next block. None at the end. Reads no sound, so a whole range can be gone through to add up its size.
    pub fn next_piece(&mut self) -> Result<Option<SoundPiece>> {
        loop {
            while let Some((block, format)) = self.blocks.pop_front() {
                if block.wall < self.from || block.wall >= self.to || block.wall <= self.last {
                    continue;
                }
                self.last = block.wall;
                return Ok(Some(SoundPiece {
                    wall_us: block.wall,
                    duration_us: sound_mp4::micros(block.length, format.rate),
                    bytes: block.size,
                    format,
                }));
            }
            if let Some(f) = self.fragments.pop_front() {
                if f.end > self.from && f.wall < self.to {
                    // A row that makes no sense is as good as none.
                    let blocks = sound_mp4::unpack(&f.packed, f.wall, f.format.rate);
                    let blocks = blocks.unwrap_or_default();
                    let all = blocks.iter().map(|b| (*b, f.format.clone()));
                    self.blocks = all.collect();
                    self.going = Some((f, blocks));
                }
                continue;
            }
            if self.next >= self.places.len() {
                return Ok(None);
            }
            self.fragments = self.fragments_of(self.next).into();
            self.next += 1;
        }
    }

    /// A block's bytes as the camera sent them, or None when they are gone.
    pub fn read(&mut self, piece: &SoundPiece) -> Result<Option<Bytes>> {
        let found = self.loaded.as_ref().and_then(|l| l.block(piece));
        if found.is_some() {
            return Ok(found);
        }
        self.loaded = self.load(piece.wall_us);
        Ok(self.loaded.as_ref().and_then(|l| l.block(piece)))
    }

    /// Reads the fragment with the block that starts at `at`.
    fn load(&mut self, at: i64) -> Option<Loaded> {
        // Whoever reads each block as it comes has it in the fragment that is being gone through.
        let here = |(_, blocks): &&(Fragment, Vec<Block>)| blocks.iter().any(|b| b.wall == at);
        if let Some((f, blocks)) = self.going.as_ref().filter(here).cloned() {
            return self.loaded(&f, blocks);
        }
        let known = self.places.partition_point(|p| p.wall <= at);
        // Nearly always the last of them. A segment that ran on while the clock was put back may hold it too.
        for i in (known.saturating_sub(3)..known).rev() {
            if self.found.as_ref().is_none_or(|(n, _)| *n != i) {
                let fragments = self.fragments_of(i);
                self.found = Some((i, fragments));
            }
            let (_, fragments) = self.found.as_ref()?;
            // Two fragments may overlap by a hair, so it is the one that has the block.
            let around = fragments.iter().filter(|f| (f.wall..f.end).contains(&at));
            let found = around.cloned().find_map(|f| {
                let blocks = sound_mp4::unpack(&f.packed, f.wall, f.format.rate).ok()?;
                blocks.iter().any(|b| b.wall == at).then_some((f, blocks))
            });
            let Some((f, blocks)) = found else {
                continue;
            };
            return self.loaded(&f, blocks);
        }
        None
    }
    fn loaded(&mut self, f: &Fragment, blocks: Vec<Block>) -> Option<Loaded> {
        if self.lost.as_ref() == Some(&f.path) {
            return None;
        }
        let size = blocks.iter().map(|b| b.size as usize).sum();
        match self.bytes(f, size) {
            Ok(bytes) => Some(Loaded {
                blocks,
                bytes: bytes.into(),
            }),
            Err(_) => {
                self.lost = Some(f.path.clone());
                None
            }
        }
    }

    fn bytes(&mut self, f: &Fragment, size: usize) -> std::io::Result<Vec<u8>> {
        if self.file.as_ref().is_none_or(|(path, _)| *path != f.path) {
            self.file = Some((f.path.clone(), self.cfg.open_segment(&f.path, false)?));
        }
        let Some((_, file)) = &mut self.file else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        let mut bytes = vec![0; size];
        file.seek(SeekFrom::Start(f.off))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// A segment's fragments, in the order they were written.
    fn fragments_of(&mut self, place: usize) -> Vec<Fragment> {
        let Some(video) = self.places.get(place).map(|p| p.video.clone()) else {
            return vec![];
        };
        let committed = self.committed(&video).unwrap_or_else(|e| {
            eprintln!("recorded sound left out: {e}");
            vec![]
        });
        let mut all: Vec<(i64, Fragment)> = committed;
        for r in self.recent.iter().filter(|r| r.video == video) {
            if all.iter().all(|(id, _)| *id != r.id) {
                // One format is one `Arc`, whether it was committed or not.
                let format = (self.formats.values().flatten())
                    .find(|f| **f == r.format)
                    .unwrap_or(&r.format);
                all.push((
                    r.id,
                    Fragment {
                        path: Arc::new(r.path.clone()),
                        format: format.clone(),
                        wall: r.wall,
                        end: r.end,
                        off: r.off,
                        packed: r.packed.clone(),
                    },
                ));
            }
        }
        all.sort_by_key(|(id, f)| (f.wall, *id));
        all.into_iter().map(|(_, f)| f).collect()
    }
    fn committed(&mut self, video: &std::path::Path) -> Result<Vec<(i64, Fragment)>> {
        let Some(db) = &self.db else {
            return Ok(vec![]);
        };
        let files = db
            .prepare_cached("SELECT id,path,format_id FROM sounds WHERE video=? ORDER BY wall")?
            .query_map([video.to_str()], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut all = vec![];
        for (id, path, format_id) in files {
            if let std::collections::hash_map::Entry::Vacant(v) = self.formats.entry(format_id) {
                let header: Option<Vec<u8>> = db
                    .query_row("SELECT init FROM formats WHERE id=?", [format_id], |r| {
                        r.get(0)
                    })
                    .optional()?;
                v.insert(header.and_then(|h| sound_mp4::format(&h)).map(Arc::new));
            }
            let Some(Some(format)) = self.formats.get(&format_id) else {
                continue;
            };
            let path = Arc::new(PathBuf::from(path));
            let mut q = db.prepare_cached(
                "SELECT id,wall,end_us,off,blocks FROM sound_blocks WHERE sound=? AND id<=? ORDER BY id",
            )?;
            let rows = q.query_map(params![id, self.mark], |r| {
                Ok((
                    r.get(0)?,
                    Fragment {
                        path: path.clone(),
                        format: format.clone(),
                        wall: r.get(1)?,
                        end: r.get(2)?,
                        off: r.get::<_, i64>(3)? as u64,
                        packed: r.get(4)?,
                    },
                ))
            })?;
            for row in rows {
                all.push(row?);
            }
        }
        Ok(all)
    }
}

/// The newest fragment of sound there is, for a binding that is made now.
pub(crate) fn newest(reader: &ArchiveReader, db: &Connection) -> Result<i64> {
    if let Some(core) = reader.lock_core()? {
        return Ok(core.next_sound - 1);
    }
    if !index::has_sounds(db)? {
        return Ok(0);
    }
    Ok(
        db.query_row("SELECT coalesce(max(id),0) FROM sound_blocks", [], |r| {
            r.get(0)
        })?,
    )
}

impl RecordingRange {
    /// The blocks that start in `[from, to)`, from the files of the binding's own segments.
    pub fn sounds(&self, from: i64, to: i64) -> Result<Sounds> {
        self.sounds_up_to(from, to, self.sound_mark())
    }
    /// [`RecordingRange::sounds`] with what was recorded since the binding was made too. Sound is written a second or two
    /// after its pictures, so a reader that follows recording finds here what its binding just missed.
    pub fn sounds_now(&self, from: i64, to: i64) -> Result<Sounds> {
        self.sounds_up_to(from, to, i64::MAX)
    }
    fn sounds_up_to(&self, from: i64, to: i64, mark: i64) -> Result<Sounds> {
        let cfg = self.reader().cfg.clone();
        let db = index::reader(&cfg.index)?;
        let db = index::has_sounds(&db)?.then_some(db);
        Ok(Sounds {
            cfg,
            db,
            places: self.sound_places(from, to),
            mark,
            recent: self.recent_sounds(mark)?,
            from,
            to,
            next: 0,
            fragments: VecDeque::new(),
            blocks: VecDeque::new(),
            going: None,
            last: i64::MIN,
            formats: HashMap::new(),
            found: None,
            file: None,
            loaded: None,
            lost: None,
        })
    }
    /// The fragments up to `mark` that the index may not have committed yet.
    fn recent_sounds(&self, mark: i64) -> Result<Vec<RecentSound>> {
        let Some(core) = self.reader().lock_core()? else {
            return Ok(vec![]);
        };
        let ours = |r: &&RecentSound| *r.stream == *self.stream() && r.id <= mark;
        Ok(core.recent_sounds.iter().filter(ours).cloned().collect())
    }
    /// The segments whose sound may be in `[from, to)`.
    fn sound_places(&self, from: i64, to: i64) -> Vec<Place> {
        self.places()
            .filter(|(_, wall, end)| *wall < to && *end > from.saturating_sub(BREAK_US))
            .map(|(video, wall, _)| Place { video, wall })
            .collect()
    }
}

impl ArchiveReader {
    /// How far a stream is recorded, None without any of it. After the clock was put back that is later than now, and
    /// recording goes on from there, so nothing recorded later is from before this time.
    pub fn recorded_to(&self, key: &StreamKey) -> Result<Option<i64>> {
        match self.lock_core()? {
            Some(core) => core.timeline_floor(&key.to_string()),
            None => Ok(None),
        }
    }
    /// Where a stream has recorded sound in `[start, end)`, in order, with breaks of under `join_us` joined.
    pub fn sound_coverage(
        &self,
        key: &StreamKey,
        start: i64,
        end: i64,
        join_us: i64,
    ) -> Result<Vec<(i64, i64)>> {
        let stream = key.to_string();
        let mut ranges = vec![];
        let db = index::reader(&self.cfg.index)?;
        // Taken before the index is read: what is committed in between is then in both, never in neither.
        if let Some(core) = self.lock_core()? {
            let of = core.recent_sounds.iter().filter(|r| *r.stream == *stream);
            ranges.extend(of.map(|r| (r.wall, r.end)));
        }
        if index::has_sounds(&db)? {
            // A file lasts as long as its segment, so the first one that reaches into the range started not long before.
            let mut files = db.prepare(
                "SELECT id,wall,end_us,gap_us FROM sounds WHERE stream=?1 AND wall<?3 AND wall>=coalesce(
                    (SELECT min(wall) FROM (SELECT wall FROM sounds WHERE stream=?1 AND wall<?2 ORDER BY wall DESC LIMIT 4)),?2)
                 ORDER BY wall",
            )?;
            let mut inside =
                db.prepare("SELECT wall,end_us FROM sound_blocks WHERE sound=? ORDER BY id")?;
            let rows = files.query_map(params![stream, start, end], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (id, wall, until, gap) = row?;
                if gap < join_us {
                    ranges.push((wall, until));
                    continue;
                }
                for part in inside.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))? {
                    ranges.push(part?);
                }
            }
        }
        // Joined while each ends `join_us` late, so that a shorter break is none.
        let clipped = ranges
            .into_iter()
            .map(|(a, b): (i64, i64)| (a.max(start), b.min(end)))
            .filter(|(a, b)| a < b)
            .map(|(a, b)| (a, b.saturating_add(join_us.max(1) - 1)))
            .collect();
        let (_, joined) = join_ranges(clipped);
        Ok(joined
            .into_iter()
            .map(|(a, b)| (a, b.saturating_sub(join_us.max(1) - 1)))
            .collect())
    }
}
