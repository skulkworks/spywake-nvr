//! A stream's sound, kept in files of its own beside its segments, by one worker for the whole archive.
//!
//! The camera's blocks wait in their stream's [`SoundLane`] until its pictures say where they belong: a block is kept when
//! it starts while a segment's pictures run, and only then. So sound is recorded exactly where pictures are, with the
//! seconds before an event too, and blocks that come before or after the pictures of their moment find their segment all the
//! same.
//!
//! Nothing here is on the pictures' way. The picture's worker only notes how far its segment reaches. What can't be written
//! is left out: sound waits in bounded memory, and isn't written at all while the pictures of its stream are behind.
use super::*;
use crate::{
    mp4,
    sound_mp4::{self, Block},
};
use bytes::Bytes;
use std::{collections::BTreeMap, path::Path};
use sw_media::{SoundFormat, SoundUnit};

/// A fragment is written once it is this long.
const FRAGMENT_US: i64 = 1_000_000;
/// And at the latest this long after its first block came.
const FRAGMENT_WAIT: Duration = Duration::from_secs(2);
/// A break this long starts a new fragment, so that the index can tell where sound is without reading the blocks.
pub(crate) const BREAK_US: i64 = 500_000;
/// How long after a segment's end its last sound may still come: a camera's reports may put it up to 3 s before.
const LATE: Duration = Duration::from_secs(4);
/// The most that waits for a stream: over four minutes of G.711.
const MAX_WAITING: usize = 2 * 1024 * 1024;
/// What a waiting block takes beside its bytes.
const UNIT: usize = 128;
/// Pictures that have waited this long for the drive are behind, and sound keeps out of their way.
const BEHIND: Duration = Duration::from_secs(2);
/// How often the worker looks for sound to write.
const LOOK: Duration = Duration::from_millis(250);
/// Files of sound deleted in one go.
const BATCH: usize = 32;
/// How often sound that is to be deleted is looked for again: an index made anew may have found some.
const DELETE_AGAIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });

/// The name of a segment's file of sound. A new format, or a file that failed, starts another.
pub(crate) fn name(video: &Path, part: u32) -> PathBuf {
    match part {
        0 | 1 => video.with_extension("m4a"),
        n => video.with_extension(format!("{n}.m4a")),
    }
}
/// The segment a file of sound belongs to, None for a name that isn't ours.
pub(crate) fn video(sound: &str) -> Option<String> {
    let stem = sound.strip_suffix(".m4a")?;
    let (dir, file) = stem.rsplit_once('/')?;
    let file = match file.split_once('.') {
        Some((file, part)) if part.bytes().all(|b| b.is_ascii_digit()) && !part.is_empty() => file,
        Some(_) => return None,
        None => file,
    };
    Some(format!("{dir}/{file}.mp4"))
}

/// A segment as its sound sees it.
pub(super) struct Place {
    id: i64,
    /// Its file, below the footage directory.
    video: PathBuf,
    /// What is added to a camera's times in this segment.
    offset: i64,
}
/// The time a segment's pictures cover, by the camera's times.
struct Span {
    place: Arc<Place>,
    start: i64,
    end: i64,
    closed: Option<Instant>,
}
#[derive(Default)]
struct Waiting {
    units: VecDeque<SoundUnit>,
    bytes: usize,
    /// The newest segments, oldest first.
    spans: VecDeque<Span>,
    dropped: u64,
    closed: bool,
}
impl Waiting {
    fn place(&self, wall: i64) -> Option<usize> {
        let here = |s: &Span| (s.start..s.end).contains(&wall);
        self.spans.iter().rposition(here)
    }
    fn pop(&mut self) -> Option<SoundUnit> {
        let unit = self.units.pop_front()?;
        self.bytes -= UNIT + unit.data.len();
        Some(unit)
    }
    fn retain(&mut self, keep: impl Fn(&Self, &SoundUnit) -> bool) {
        let units = std::mem::take(&mut self.units);
        let units: VecDeque<_> = units.into_iter().filter(|u| keep(self, u)).collect();
        self.bytes = units.iter().map(|u| UNIT + u.data.len()).sum();
        self.units = units;
    }
}
/// What [`SoundLane::take`] found.
#[derive(Default)]
struct Taken {
    blocks: Vec<(Arc<Place>, SoundUnit)>,
    dropped: u64,
    /// Nothing more comes for the newest segment.
    over: bool,
    /// Nothing more comes at all.
    closed: bool,
}
/// The sound of one stream between its camera and the worker.
#[derive(Default)]
pub struct SoundLane {
    waiting: std::sync::Mutex<Waiting>,
    works: Arc<SoundWorks>,
}
impl SoundLane {
    pub fn new(works: Arc<SoundWorks>) -> Self {
        Self {
            waiting: Default::default(),
            works,
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The camera's next block.
    pub fn push(&self, unit: SoundUnit) {
        let mut w = self.lock();
        if w.closed {
            return;
        }
        w.bytes += UNIT + unit.data.len();
        w.units.push_back(unit);
        while w.bytes > MAX_WAITING && w.pop().is_some() {
            w.dropped += 1;
        }
    }
    /// Lets go of what waits from before `wall` and is neither in a segment nor in `given`, the time of the pictures that
    /// are on their way into one.
    pub(super) fn forget(&self, wall: i64, given: Option<(i64, i64)>) {
        let given = |u: &SoundUnit| given.is_some_and(|(a, b)| (a..b).contains(&u.wall_us));
        let mut w = self.lock();
        if w.units.front().is_some_and(|u| u.wall_us < wall) {
            w.retain(|w, u| u.wall_us >= wall || given(u) || w.place(u.wall_us).is_some());
        }
    }
    /// Lets go of everything from before `wall`, in a segment or not.
    fn delete(&self, wall: i64) {
        let mut w = self.lock();
        if w.units.iter().any(|u| u.wall_us < wall) {
            w.retain(|_, u| u.wall_us >= wall);
        }
    }
    /// The pictures' worker has gone on: how far its open segment reaches now. `continued` when a picture did it, so that
    /// a new segment follows the last one without a break.
    pub(super) fn follow(&self, segment: Option<&Segment>, continued: bool) {
        let mut w = self.lock();
        let open = w.spans.back().filter(|s| s.closed.is_none());
        match (open.map(|s| s.place.id), segment) {
            (Some(id), Some(s)) if id == s.id => {
                if let Some(span) = w.spans.back_mut() {
                    span.end = s.covered;
                }
            }
            (None, None) => {}
            (_, segment) => {
                let start = segment.map(|s| s.wall - s.wall_offset);
                if let Some(old) = w.spans.back_mut().filter(|s| s.closed.is_none()) {
                    old.closed = Some(Instant::now());
                    if let Some(start) = start.filter(|_| continued) {
                        old.end = old.end.max(start);
                    }
                }
                if let (Some(s), Some(start)) = (segment, start) {
                    w.spans.push_back(Span {
                        place: Arc::new(Place {
                            id: s.id,
                            video: s.rel.clone(),
                            offset: s.wall_offset,
                        }),
                        start,
                        end: s.covered,
                        closed: None,
                    });
                }
                if w.spans.len() > 8 {
                    w.spans.pop_front();
                }
            }
        }
    }
    /// No more comes: the stream's writer has ended.
    pub(super) fn close(&self) {
        self.lock().closed = true;
        self.works.look();
    }
    /// The blocks whose segment is known by now.
    fn take(&self) -> Taken {
        let mut w = self.lock();
        let mut taken = Taken {
            dropped: std::mem::take(&mut w.dropped),
            ..Default::default()
        };
        while let Some(wall) = w.units.front().map(|u| u.wall_us) {
            if let Some(i) = w.place(wall) {
                w.spans.drain(..i);
                let place = w.spans[0].place.clone();
                if let Some(unit) = w.pop() {
                    taken.blocks.push((place, unit));
                }
            } else if w.spans.back().is_none_or(|s| wall >= s.end) {
                // Its picture hasn't come, or there is none yet: an event may still reach back to it.
                break;
            } else {
                // From a time without pictures. That is no loss.
                w.pop();
            }
        }
        let late = |s: &Span| s.closed.is_some_and(|t| t.elapsed() > LATE);
        taken.over = w.spans.back().is_some_and(late);
        taken.closed = w.closed;
        taken
    }
}

/// The streams whose sound the worker looks after.
#[derive(Default)]
pub struct SoundWorks {
    coming: std::sync::Mutex<Coming>,
    ready: std::sync::Condvar,
}
#[derive(Default)]
struct Coming {
    lanes: Vec<Arc<Lane>>,
    look: bool,
    stop: bool,
}
impl SoundWorks {
    fn lock(&self) -> std::sync::MutexGuard<'_, Coming> {
        self.coming.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn look(&self) {
        self.lock().look = true;
        self.ready.notify_all();
    }
    pub fn add(&self, lane: Arc<Lane>) {
        self.lock().lanes.push(lane);
    }
    /// The worker ends once every stream it has has ended.
    pub fn stop(&self) {
        self.lock().stop = true;
        self.ready.notify_all();
    }
}

/// A file being written, and what waits to go into it.
struct Writing {
    place: Arc<Place>,
    format: Arc<SoundFormat>,
    part: u32,
    file: Option<Open>,
    pending: Vec<(Block, Bytes)>,
    since: Instant,
    /// Start and end of the segment's last block so far.
    last: Option<(i64, i64)>,
    complained: bool,
}
struct Open {
    rel: PathBuf,
    file: File,
    /// Its row in the index, 0 until it has one.
    id: i64,
    bytes: u64,
    seq: u32,
    first: i64,
    end: i64,
    gap: i64,
    /// Where the next block starts, in samples from the first.
    next: u64,
    generation: u64,
}
impl Writing {
    fn new(place: Arc<Place>, format: Arc<SoundFormat>, part: u32) -> Self {
        Self {
            place,
            format,
            part,
            file: None,
            pending: vec![],
            since: Instant::now(),
            last: None,
            complained: false,
        }
    }
}

/// One fragment the index has and may not have committed yet, for readers of what was recorded just now.
#[derive(Clone)]
pub(crate) struct RecentSound {
    pub id: i64,
    pub stream: Arc<str>,
    pub video: PathBuf,
    pub path: PathBuf,
    pub format: Arc<SoundFormat>,
    pub wall: i64,
    pub end: i64,
    pub off: u64,
    pub packed: Vec<u8>,
}

/// Writes every stream's sound until the archive stops.
pub fn run(works: &SoundWorks, core: &std::sync::Mutex<Store>) {
    let mut access = Access(core);
    let mut lanes: Vec<(Arc<Lane>, Option<Writing>)> = vec![];
    let mut deleting = Deleting::default();
    let mut known = Arc::new(BTreeMap::new());
    loop {
        {
            let coming = works.lock();
            // While it stops it waits for the streams to end, each of which says so.
            let none = lanes.is_empty();
            let idle = |c: &mut Coming| !c.look && !(c.stop && none && c.lanes.is_empty());
            let (mut coming, _) = works
                .ready
                .wait_timeout_while(coming, LOOK, idle)
                .unwrap_or_else(|e| e.into_inner());
            coming.look = false;
            lanes.extend(coming.lanes.drain(..).map(|lane| (lane, None)));
            if coming.stop && lanes.is_empty() {
                return;
            }
        }
        let Ok((gone, due)) =
            access.with(|c| Ok((c.sound_deleted.clone(), std::mem::take(&mut c.sound_due))))
        else {
            return;
        };
        for (lane, _) in &lanes {
            // Deleted just now: what was heard before that and isn't written yet goes as well.
            if let Some(before) = gone.get(lane.camera())
                && known.get(lane.camera()) != Some(before)
            {
                lane.sound.delete(*before);
            }
        }
        known = gone.clone();
        lanes.retain_mut(|(lane, writing)| {
            access.write_sound(lane, writing, gone.get(lane.camera()).copied())
        });
        // After every stream's own sound, and a little at a time.
        deleting.step(&mut access, &gone, due);
    }
}

/// Where deleting a camera's sound stands.
#[derive(Default)]
struct Deleting {
    more: bool,
    /// Files that were set aside as damaged haven't all been gone through since there was a reason to.
    aside: bool,
    again: Option<Instant>,
}
impl Deleting {
    fn step(&mut self, access: &mut Access<'_>, gone: &BTreeMap<String, i64>, due: bool) {
        self.aside |= due;
        let again = self.again.is_none_or(|t| t <= Instant::now());
        if !(due || self.more || again) {
            return;
        }
        if !access
            .with(|c| Ok(c.config.clone()))
            .is_ok_and(|c| c.online())
        {
            // Everything stays to be done until the drive is back.
            self.more = false;
            self.again = Some(Instant::now() + DELETE_AGAIN);
            return;
        }
        if self.aside && (due || again) {
            self.aside = access.delete_quarantined(gone).is_err();
        }
        self.more = access.delete_sounds(gone).unwrap_or_else(|e| {
            eprintln!("deleting recorded sound will be tried again: {e}");
            false
        });
        self.again = Some(Instant::now() + DELETE_AGAIN);
    }
}

impl Access<'_> {
    /// Writes what one stream's sound has ready. Whether more may come.
    fn write_sound(
        &mut self,
        lane: &Lane,
        writing: &mut Option<Writing>,
        gone: Option<i64>,
    ) -> bool {
        if let (Some(before), Some(w)) = (gone, &mut *writing) {
            w.pending.retain(|(b, _)| b.wall >= before);
            if w.file.as_ref().is_some_and(|f| f.first < before) {
                // What comes now goes into another file, and this one can be deleted whole.
                self.end_file(w);
                w.part += 1;
            }
        }
        let taken = lane.sound.take();
        let mut dropped = taken.dropped;
        for (place, unit) in taken.blocks {
            let part = match writing {
                Some(w) if w.place.id != place.id => 1,
                Some(w) if w.format != unit.format => w.part + 1,
                Some(_) => 0,
                None => 1,
            };
            if part > 0 {
                let last = (writing.as_ref())
                    .filter(|w| w.place.id == place.id)
                    .and_then(|w| w.last);
                dropped += self.end_sound(lane, writing);
                let mut w = Writing::new(place.clone(), unit.format.clone(), part);
                w.last = last;
                *writing = Some(w);
            }
            let Some(w) = writing else { continue };
            let wall = unit.wall_us.saturating_add(place.offset);
            if gone.is_some_and(|before| wall < before) {
                continue;
            }
            // A clock that was put back: what was heard is there already up to where the last block began.
            if w.last.is_some_and(|(start, _)| wall <= start) || unit.data.is_empty() {
                dropped += 1;
                continue;
            }
            if w.last.is_some_and(|(_, end)| wall - end >= BREAK_US) {
                dropped += self.flush_sound(lane, w);
            }
            let Ok(size) = u32::try_from(unit.data.len()) else {
                continue;
            };
            let length = sound_mp4::samples(unit.duration_us, unit.format.rate);
            let end = wall + i64::from(sound_mp4::micros(length, unit.format.rate));
            if w.pending.is_empty() {
                w.since = Instant::now();
            }
            w.pending.push((Block { wall, length, size }, unit.data));
            w.last = Some((wall, end));
            if end - w.pending[0].0.wall >= FRAGMENT_US {
                dropped += self.flush_sound(lane, w);
            }
        }
        if let Some(w) = writing
            && w.since.elapsed() >= FRAGMENT_WAIT
        {
            dropped += self.flush_sound(lane, w);
        }
        if taken.over || taken.closed {
            dropped += self.end_sound(lane, writing);
        }
        if dropped > 0 {
            let _ = self.with(|c| {
                c.stats.sound_dropped += dropped;
                Ok(())
            });
        }
        !taken.closed
    }

    /// Ends the file being written, if there is one. How many blocks were lost over it.
    fn end_sound(&mut self, lane: &Lane, writing: &mut Option<Writing>) -> u64 {
        let Some(mut w) = writing.take() else {
            return 0;
        };
        let dropped = self.flush_sound(lane, &mut w);
        self.end_file(&mut w);
        dropped
    }
    fn end_file(&mut self, w: &mut Writing) {
        let Some(open) = w.file.take() else { return };
        let ended = self.with(|c| {
            if c.sounding.remove(&open.rel) && c.gate.generation() == open.generation {
                c.batch()?;
                c.db.prepare_cached("UPDATE sounds SET clean=1 WHERE id=?")?
                    .execute([open.id])?;
            }
            Ok(())
        });
        if let Err(e) = ended {
            eprintln!("ending {}: {e}", open.rel.display());
        }
    }

    /// Writes what is pending. How many blocks were left out.
    fn flush_sound(&mut self, lane: &Lane, w: &mut Writing) -> u64 {
        let pending = std::mem::take(&mut w.pending);
        if pending.is_empty() {
            return 0;
        }
        if lane.behind(BEHIND) {
            return pending.len() as u64;
        }
        let Err(error) = self.append_sound(&lane.name, w, &pending) else {
            return 0;
        };
        if !std::mem::replace(&mut w.complained, true) {
            eprintln!("{}: a second of sound isn't recorded: {error}", lane.name);
        }
        pending.len() as u64
    }

    fn append_sound(
        &mut self,
        stream: &Arc<str>,
        w: &mut Writing,
        pending: &[(Block, Bytes)],
    ) -> Result<()> {
        let (cfg, deleted, gate) =
            self.with(|c| Ok((c.config.clone(), c.deleted.clone(), c.gate.clone())))?;
        if let Some(open) = &w.file
            && gate.generation() != open.generation
        {
            // The index lost what it knew of this file: recovery looks at it again.
            w.file = None;
            w.part += 1;
        }
        if w.file.is_none() {
            w.file = Some(self.create_sound(&cfg, &deleted, &gate, w, pending)?);
        }
        let Some(open) = &mut w.file else {
            return Ok(());
        };
        let result = self.append_fragment(
            &cfg, &deleted, &gate, stream, &w.place, &w.format, open, pending,
        );
        if let Err(error) = &result
            && (open.id == 0 || matches!(error, Error::Pruned))
        {
            // Nothing knows of it, or its segment is gone.
            let rel = open.rel.clone();
            w.file = None;
            w.part += 1;
            let _ = cfg.remove_segment(&rel, &deleted);
            self.with(|c| {
                c.sounding.remove(&rel);
                Ok(())
            })?;
        }
        result
    }

    fn create_sound(
        &mut self,
        cfg: &Config,
        deleted: &std::sync::atomic::AtomicBool,
        gate: &Gate,
        w: &mut Writing,
        pending: &[(Block, Bytes)],
    ) -> Result<Open> {
        let header = sound_mp4::init(&w.format).ok_or(Error::State("no header for this sound"))?;
        let first = pending.first().map_or(0, |(b, _)| b.wall);
        loop {
            let rel = name(&w.place.video, w.part);
            let generation = gate.generation();
            self.with(|c| {
                let video = w.place.video.to_str().ok_or(Error::State("invalid path"))?;
                let there = index::segment_state(&c.db, video)?;
                ensure!(there.is_some(), "its segment is gone");
                c.sounding.insert(rel.clone());
                Ok(())
            })?;
            let error = match cfg.create_segment(&rel, &header, deleted) {
                Ok(file) => {
                    return Ok(Open {
                        rel,
                        file,
                        id: 0,
                        bytes: header.len() as u64,
                        seq: 1,
                        first,
                        end: first,
                        gap: 0,
                        next: 0,
                        generation,
                    });
                }
                Err(error) => error,
            };
            self.with(|c| {
                c.sounding.remove(&rel);
                Ok(())
            })?;
            if error.kind() != io::ErrorKind::AlreadyExists || w.part >= 1000 {
                return Err(error.into());
            }
            w.part += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn append_fragment(
        &mut self,
        cfg: &Config,
        deleted: &std::sync::atomic::AtomicBool,
        gate: &Gate,
        stream: &Arc<str>,
        place: &Place,
        format: &Arc<SoundFormat>,
        open: &mut Open,
        pending: &[(Block, Bytes)],
    ) -> Result<()> {
        let blocks: Vec<Block> = pending.iter().map(|(b, _)| *b).collect();
        let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
            return Ok(());
        };
        // Sound runs on by its own count of samples, and is put right once that is 40 ms off.
        let rate = i64::from(format.rate);
        let want = u64::try_from((first.wall - open.first) * rate / 1_000_000).unwrap_or(0);
        let start = if open.next.abs_diff(want) * 25 <= rate as u64 {
            open.next
        } else {
            open.next.max(want)
        };
        let mut bytes = ((12 + 8 * blocks.len()) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"freeswwc");
        for b in &blocks {
            bytes.extend_from_slice(&b.wall.to_be_bytes());
        }
        let samples: Vec<Sample> = blocks.iter().map(Block::sample).collect();
        bytes.extend(mp4::fragment(open.seq, start, &samples)?);
        let off = open.bytes + bytes.len() as u64;
        for (_, data) in pending {
            bytes.extend_from_slice(data);
        }
        let n = bytes.len() as u64;
        {
            #[cfg(any(test, feature = "test-fixtures"))]
            crate::volume::stall(&cfg.root.join("sound-writes"));
            let _appending = gate
                .sounds
                .read()
                .map_err(|_| Error::State("sound gate poisoned"))?;
            ensure!(gate.generation() == open.generation, "sound reconciled");
            crate::volume::refuse_if_deleted(deleted)?;
            let actual = open.file.metadata()?.len();
            if actual < open.bytes {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            if actual > open.bytes {
                open.file.set_len(open.bytes)?;
            }
            let mut file = &open.file;
            if let Err(e) = file.write_all(&bytes) {
                if crate::volume::refuse_if_deleted(deleted).is_ok() {
                    let _ = open.file.set_len(open.bytes);
                }
                return Err(e.into());
            }
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        let _ = cfg;
        let end = last.wall + i64::from(sound_mp4::micros(last.length, format.rate));
        let gap = if open.id == 0 {
            0
        } else {
            open.gap.max(first.wall - open.end)
        };
        let header = (open.id == 0)
            .then(|| sound_mp4::init(format).ok_or(Error::State("no header for this sound")))
            .transpose()?;
        let recent = RecentSound {
            id: 0,
            stream: stream.clone(),
            video: place.video.clone(),
            path: open.rel.clone(),
            format: format.clone(),
            wall: first.wall,
            end,
            off,
            packed: sound_mp4::pack(&blocks, format.rate),
        };
        let size = open.bytes + n;
        open.id = match self.with(|c| c.index_sound(open, header, recent, size, n, gap)) {
            Ok(id) => id,
            Err(error) => {
                crate::volume::refuse_if_deleted(deleted)?;
                open.file.set_len(open.bytes)?;
                return Err(error);
            }
        };
        open.gap = gap;
        open.end = end;
        open.bytes = size;
        open.seq += 1;
        open.next = start + blocks.iter().map(|b| u64::from(b.length)).sum::<u64>();
        Ok(())
    }

    /// Deletes some of the sound recorded before the times in `gone`. Whether there is more.
    fn delete_sounds(&mut self, gone: &BTreeMap<String, i64>) -> Result<bool> {
        let (cfg, deleted) = self.with(|c| Ok((c.config.clone(), c.deleted.clone())))?;
        let found = self.with(|c| {
            let mut found = vec![];
            let mut q = c.db.prepare_cached(
                "SELECT id,path FROM sounds WHERE stream=? AND wall<? ORDER BY wall LIMIT ?",
            )?;
            for (camera, before) in gone {
                for kind in ["main", "sub"] {
                    let args = params![format!("{camera}/{kind}"), before, (BATCH + 1) as i64];
                    let rows =
                        q.query_map(args, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                    for row in rows {
                        let row = row?;
                        if !c.sounding.contains(Path::new(&row.1)) {
                            found.push(row);
                        }
                    }
                    if found.len() > BATCH {
                        return Ok(found);
                    }
                }
            }
            Ok(found)
        })?;
        if found.is_empty() {
            return Ok(false);
        }
        let more = found.len() > BATCH;
        let found = &found[..found.len().min(BATCH)];
        // One whose deletion is cut short is still in the index, and found again by its time.
        for (_, path) in found {
            match cfg.remove_segment(Path::new(path), &deleted) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && cfg.online() => {}
                result => result?,
            }
        }
        self.erase_sounds(found)?;
        if !more {
            // Once for all of it, so that whoever asks hears right away that it is gone.
            self.with(Store::commit)?;
        }
        Ok(more)
    }

    /// Takes files of sound that are gone out of the index, with its next commit.
    pub(super) fn erase_sounds(&mut self, sounds: &[(i64, String)]) -> Result<()> {
        self.with(|c| {
            c.batch()?;
            for (id, path) in sounds {
                let bytes: Option<i64> =
                    c.db.prepare_cached("DELETE FROM sounds WHERE id=? RETURNING bytes")?
                        .query_row([id], |r| r.get(0))
                        .optional()?;
                let bytes = u64::try_from(bytes.unwrap_or(0)).unwrap_or(0);
                c.total = c.total.saturating_sub(bytes);
                let path = Path::new(path);
                c.recent_sounds.retain(|s| s.path != path);
            }
            Ok(())
        })
    }

    /// Damaged files of sound that were set aside go too, when their camera's sound is deleted or the camera is removed.
    fn delete_quarantined(&mut self, gone: &BTreeMap<String, i64>) -> Result<()> {
        let (cfg, deleted, removed) =
            self.with(|c| Ok((c.config.clone(), c.deleted.clone(), c.sound_removed.clone())))?;
        let all = removed.iter().map(|camera| (camera, i64::MAX));
        let mut result = Ok(());
        for (camera, before) in gone.iter().map(|(c, b)| (c, *b)).chain(all) {
            if let Err(e) = cfg.delete_quarantined_sound(camera, before, &deleted) {
                eprintln!("damaged sound of {camera} is still there: {e}");
                result = Err(e.into());
            }
        }
        result
    }

    /// Deletes the sound of a segment that is being pruned. An error while some of it is still there.
    pub(super) fn prune_sounds(
        &mut self,
        cfg: &Config,
        deleted: &std::sync::atomic::AtomicBool,
        sounds: &[(i64, String)],
    ) -> Result<()> {
        for (_, path) in sounds {
            match cfg.remove_segment(Path::new(path), deleted) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && cfg.online() => {}
                result => result?,
            }
        }
        if sounds.is_empty() {
            return Ok(());
        }
        self.erase_sounds(sounds)
    }

    /// The files of sound the index has for these segments.
    pub(super) fn sounds_beside(&mut self, videos: &[PathBuf]) -> Result<Vec<PathBuf>> {
        self.with(|c| {
            let root = &c.config.root;
            let mut q =
                c.db.prepare_cached("SELECT path FROM sounds WHERE video=?")?;
            let mut found = vec![];
            for video in videos {
                let rows = q.query_map([video.strip_prefix(root)?.to_str()], |r| {
                    r.get::<_, String>(0)
                })?;
                for row in rows {
                    found.push(root.join(row?));
                }
            }
            Ok(found)
        })
    }

    /// Keeps a damaged file of sound in the quarantine, and has the worker see whether it was to be deleted.
    fn set_aside(
        &mut self,
        cfg: &Config,
        rel: &Path,
        deleted: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        cfg.quarantine_segment(rel, deleted)?;
        self.with(|c| {
            c.sound_due = true;
            Ok(())
        })
    }

    /// Looks at one file of sound after a crash or a remount: it is cut back to its last whole fragment and indexed, or
    /// goes where its segment went.
    pub(super) fn recover_sound(&mut self, path: &Path, force: bool) -> Result<()> {
        let (cfg, stop, deleted, gate) = self.with(|s| {
            Ok((
                s.config.clone(),
                s.recovery_stop.clone(),
                s.deleted.clone(),
                s.gate.clone(),
            ))
        })?;
        let rel = (path.strip_prefix(&cfg.root)?.to_str()).ok_or(Error::State("invalid path"))?;
        let Some(video) = video(rel) else {
            return Ok(());
        };
        let known = |s: &mut Store| {
            let owned = s.sounding.contains(Path::new(rel)) || s.owns_path(&cfg.root.join(&video));
            let old =
                s.db.query_row("SELECT bytes,clean FROM sounds WHERE path=?", [rel], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?))
                })
                .optional()?;
            Ok((s.sounding.contains(Path::new(rel)), owned, old, {
                index::segment_state(&s.db, &video)?.is_some()
            }))
        };
        let (writing, owned, old, segment) = self.with(known)?;
        if writing {
            return Ok(());
        }
        // A write from before a failed commit may still be under way.
        drop(
            gate.sounds
                .write()
                .map_err(|_| Error::State("sound gate poisoned"))?,
        );
        ensure!(cfg.online(), "recording volume is offline");
        let rel_path = Path::new(rel);
        let length = match path.symlink_metadata() {
            Ok(m) => {
                ensure!(m.is_file(), "expected a regular file of sound");
                Some(m.len())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let mut found = None;
        if let Some(length) = length {
            if !segment {
                if owned || cfg.root.join(&video).try_exists()? {
                    return Ok(());
                }
                // Its pictures were pruned without it, or set aside as damaged.
                if cfg.is_quarantined(Path::new(&video))? {
                    self.set_aside(&cfg, rel_path, &deleted)?;
                } else {
                    cfg.remove_segment(rel_path, &deleted)?;
                }
            } else {
                let trusted = old == Some((i64::try_from(length)?, true));
                if trusted && !force {
                    return Ok(());
                }
                found = index::scan_sound(&cfg, rel_path, &stop)?;
                match &found {
                    Some(f) if f.valid == length && trusted => return Ok(()),
                    Some(f) if f.valid != length => {
                        crate::volume::refuse_if_deleted(&deleted)?;
                        cfg.open_segment(rel_path, true)?.set_len(f.valid)?;
                    }
                    Some(_) => {}
                    // Not one whole fragment after the header, or not even that: there is nothing in it.
                    None if length <= 4096 => cfg.remove_segment(rel_path, &deleted)?,
                    None => self.set_aside(&cfg, rel_path, &deleted)?,
                }
            }
        }
        self.with(|s| {
            let now = known(s)?;
            if now.0 || now.2 != old || (found.is_some() && !now.3) {
                return Ok(());
            }
            s.batch()?;
            s.dirty.insert(path.to_owned());
            let bytes = s.reindex_sound(rel, &video, found.as_ref())?;
            let was = old.map_or(0, |(bytes, _)| bytes.max(0) as u64);
            s.total = s.total.saturating_sub(was).saturating_add(bytes);
            Ok(())
        })
    }
}

impl Store {
    /// Puts a fragment just written into the index. The file's row.
    fn index_sound(
        &mut self,
        open: &Open,
        header: Option<Vec<u8>>,
        mut recent: RecentSound,
        size: u64,
        written: u64,
        gap: i64,
    ) -> Result<i64> {
        ensure!(
            self.gate.generation() == open.generation,
            "sound reconciled"
        );
        if !self.sounding.contains(&open.rel) {
            return Err(Error::Pruned);
        }
        self.batch()?;
        self.dirty.insert(self.config.root.join(&open.rel));
        recent.id = self.next_sound;
        let tx = self.db.savepoint()?;
        let size = i64::try_from(size)?;
        let (path, video) = (recent.path.to_str(), recent.video.to_str());
        let id = if let Some(header) = header {
            // Its segment may have been pruned since the file was made.
            let there = index::segment_state(&tx, video.unwrap_or_default())?;
            if there.is_none() {
                return Err(Error::Pruned);
            }
            let format = index::intern_format(&tx, &header)?;
            tx.prepare_cached("INSERT INTO sounds(stream,video,path,format_id,wall,end_us,gap_us,bytes) VALUES(?,?,?,?,?,?,0,?)")?
                .execute(params![recent.stream, video, path, format, recent.wall, recent.end, size])?;
            tx.last_insert_rowid()
        } else {
            let known = tx
                .prepare_cached("UPDATE sounds SET bytes=?,end_us=?,gap_us=? WHERE id=?")?
                .execute(params![size, recent.end, gap, open.id])?;
            if known == 0 {
                return Err(Error::Pruned);
            }
            open.id
        };
        tx.prepare_cached(
            "INSERT INTO sound_blocks(id,sound,wall,end_us,off,blocks) VALUES(?,?,?,?,?,?)",
        )?
        .execute(params![
            recent.id,
            id,
            recent.wall,
            recent.end,
            i64::try_from(recent.off)?,
            recent.packed
        ])?;
        tx.commit()?;
        self.next_sound += 1;
        self.recent_sounds.push(recent);
        let added = if open.id == 0 { size as u64 } else { written };
        self.total += added;
        self.stats.bytes += added;
        self.saved_rate.add(self.started.elapsed().as_secs(), added);
        self.update_rate(added);
        Ok(id)
    }

    /// Replaces what the index has of a file of sound by what was found in it. Its bytes.
    fn reindex_sound(
        &mut self,
        rel: &str,
        video: &str,
        found: Option<&index::ScannedSound>,
    ) -> Result<u64> {
        let mut next = self.next_sound;
        let tx = self.db.savepoint()?;
        tx.execute("DELETE FROM sounds WHERE path=?", [rel])?;
        if let Some(f) = found {
            let stream: String =
                tx.query_row("SELECT stream FROM segments WHERE path=?", [video], |r| {
                    r.get(0)
                })?;
            let format = index::intern_format(&tx, &f.header)?;
            tx.execute(
                "INSERT INTO sounds(stream,video,path,format_id,wall,end_us,gap_us,bytes,clean) VALUES(?,?,?,?,?,?,?,?,1)",
                params![stream, video, rel, format, f.wall, f.end, f.gap, i64::try_from(f.valid)?],
            )?;
            let id = tx.last_insert_rowid();
            let mut insert = tx.prepare_cached(
                "INSERT INTO sound_blocks(id,sound,wall,end_us,off,blocks) VALUES(?,?,?,?,?,?)",
            )?;
            for (wall, end, off, packed) in &f.fragments {
                insert.execute(params![next, id, wall, end, i64::try_from(*off)?, packed])?;
                next += 1;
            }
        }
        tx.commit()?;
        self.next_sound = next;
        Ok(found.map_or(0, |f| f.valid))
    }
    /// The files of sound of a segment that is going, which count for nothing from here on.
    pub(super) fn release_sounds(&mut self, video: &str) -> Result<Vec<(i64, String)>> {
        let rows = self
            .db
            .prepare_cached("SELECT id,path,bytes FROM sounds WHERE video=?")?
            .query_map([video], |r| {
                Ok((
                    (r.get::<_, i64>(0)?, r.get::<_, String>(1)?),
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            return Ok(vec![]);
        }
        self.db
            .prepare_cached("UPDATE sounds SET bytes=0,clean=0 WHERE video=?")?
            .execute([video])?;
        for ((_, path), bytes) in &rows {
            self.sounding.remove(Path::new(path));
            self.total = self
                .total
                .saturating_sub(u64::try_from(*bytes).unwrap_or(0));
        }
        Ok(rows.into_iter().map(|(row, _)| row).collect())
    }
}

impl crate::Archive {
    /// Delete the sound recorded before a time, by camera (its archive name), on this location: in the background, and
    /// again for whatever turns up later. The pictures stay. Calling it with the same times again changes nothing.
    pub fn delete_sound(&self, before: &BTreeMap<String, i64>) -> Result<()> {
        let mut core = self
            .core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?;
        if *core.sound_deleted != *before {
            core.sound_deleted = Arc::new(before.clone());
            core.sound_due = true;
        }
        Ok(())
    }
}
