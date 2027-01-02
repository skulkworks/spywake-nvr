//! The sound of an exported file: which blocks go into it, how many bytes that takes, and each fragment in its turn.
//!
//! **Laid out by samples.** Each block's place in the file is the number of samples before it. Where the next one belongs
//! follows from when it was heard, and silence fills what is missing until there. What a camera's clock is off by stays
//! below half a block: then a block is left out, or a silent one put in.
//!
//! **The pictures' times** go by when they were taken, as the sound's do, while a file without sound has them by the camera's
//! own count, which may run apart from it. AAC comes only in whole blocks. So that its sound meets its pictures at the
//! beginning and after every gap, the picture before is shown longer by what is missing to a whole one, less than 64 ms at
//! 16 kHz.
//!
//! **A part of a longer file** that is put together later ([`SoundPart`]) leaves the pictures' times alone. Its sound lies in
//! places of one length, counted from where the longer file begins, and a place belongs to the part in which it ends. So the
//! parts' sound fits together without a hole or an overlap, whenever each of them was made. AAC and Opus are off by half a
//! block at most, the same through all of it. As the next part may begin at any whole picture of the one before it, a
//! fragment ends at each.
//!
//! **Gone through twice:** once before the file to add up its size, and once while it is sent. Of the first time only where the
//! stretches begin is kept, so a day takes no more memory than a minute. What is gone or can't be read the second time is
//! made up for with silence, and the size stays what was promised.
use super::super::{ArchiveReader, RecordingRange};
use crate::{
    Error, Result, index,
    mp4::{RATE, Sample},
    sound::{SoundPiece, Sounds},
    soundtrack::{self, Coding},
};
use bytes::Bytes;
use std::{collections::VecDeque, sync::Arc};
use sw_media::{SoundFormat, SoundRun, SoundSample, SoundTrack, StreamKey, StreamKind};

/// The most blocks in one fragment. It ends sooner once it has a quarter of a second.
const GROUP_BLOCKS: usize = 64;
/// What an entry in a fragment's list of blocks takes.
const ENTRY: usize = 12;
/// A box that is skipped takes this much without anything in it.
const FREE: u64 = 8;
/// The most bytes handed out at once where nothing is left to send.
const FILLER: u64 = 65_536;
/// How long before a part's first picture its sound is looked for: longer than any block.
const EARLY_US: i64 = 1_000_000;

/// Where blocks come from: the archive, or a test.
pub(crate) trait Blocks: Send {
    fn next_piece(&mut self) -> Result<Option<SoundPiece>>;
    fn read(&mut self, piece: &SoundPiece) -> Result<Option<Bytes>>;
}
impl Blocks for Sounds {
    fn next_piece(&mut self) -> Result<Option<SoundPiece>> {
        Sounds::next_piece(self)
    }
    fn read(&mut self, piece: &SoundPiece) -> Result<Option<Bytes>> {
        Sounds::read(self, piece)
    }
}

fn open(range: &RecordingRange, from: i64, to: i64) -> Result<Box<dyn Blocks>> {
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Some(fake) = super::fake::open(range, from, to) {
        return Ok(Box::new(fake));
    }
    Ok(Box::new(range.sounds(from, to)?))
}

/// What to do with the sound of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundFit {
    /// The file is whole by itself.
    Whole,
    /// Files of the stretches before and after it are joined to it later.
    Part(SoundPart),
}

/// Which part of a longer file a file is. Its pictures' times begin at 0 as ever, and its sound has the times of the longer
/// one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoundPart {
    /// When the longer file begins.
    pub zero_us: i64,
    /// Where the part before it ended, or its own pictures begin if that is earlier.
    pub from_us: i64,
    /// Where the next one begins, or the longer file ends.
    pub until_us: i64,
}

/// Pictures without a gap between them.
#[derive(Clone, Copy)]
struct Stretch {
    from: i64,
    to: i64,
    /// Where it begins in the file, in microseconds. Found out when the sound is gone through the first time.
    at_us: i64,
}

/// A piece of sound in the file, without a break between it and the next.
enum Span {
    Heard(Part),
    /// So many samples of silence.
    Silent(u32),
}
/// A camera's block, or what goes into the file of it.
#[derive(Clone)]
struct Part {
    piece: SoundPiece,
    /// The stretch it is from.
    stretch: usize,
    /// Samples left out at its beginning, and those after them that are taken.
    skip: u32,
    samples: u32,
    /// How many samples into the block of the file it begins.
    into: u32,
}

/// One block of a fragment.
struct Block {
    /// The camera's sound in it: one whole block, any number where the blocks are ours to cut, or none.
    parts: Vec<Part>,
    samples: u32,
    /// What it takes in the file, and never less than silence would.
    bytes: usize,
}

/// One fragment.
struct Group {
    /// The samples before it in the file.
    at: u64,
    blocks: Vec<Block>,
}
impl Group {
    /// What it takes in the file, or at least what silence of its length does, should its sound be gone later.
    fn bytes(&self, coding: &Coding, overhead: usize) -> usize {
        let blocks = self.blocks.iter().map(|b| b.bytes + ENTRY);
        let least = coding.least(self.end() - self.at, overhead);
        least.max(overhead + blocks.sum::<usize>())
    }
}

/// Goes through the sound of a file's stretches and puts it into fragments.
struct Plan {
    format: Arc<SoundFormat>,
    coding: Coding,
    fit: SoundFit,
    /// For a part of a longer file.
    grid: Option<Grid>,
    stretches: Vec<Stretch>,
    /// Whether `at_us` of the stretches is known.
    laid_out: bool,
    /// The stretch that is gone through, whether it was begun, whether its first block is still to come, and its next block.
    now: usize,
    begun: bool,
    fresh: bool,
    ahead: Option<(SoundPiece, u32)>,
    /// The stretches' blocks, by the number of the stretch. Those before the last are kept for what was planned and not read.
    open: VecDeque<(usize, Box<dyn Blocks>)>,
    /// Samples planned so far.
    count: u64,
    /// What didn't fit into the last fragment.
    rest: Option<Span>,
    /// How long there is sound in this format, and in others.
    heard_us: i64,
    others: Vec<(Arc<SoundFormat>, i64)>,
}

/// The places of a part's sound.
#[derive(Clone)]
struct Grid {
    /// The samples before this part's first, and before the next part's.
    from: u64,
    until: u64,
    /// Where a fragment has to end, as the next part may begin there, in order.
    cuts: Vec<u64>,
}
impl Grid {
    fn new(coding: &Coding, part: SoundPart, keys: &[i64]) -> Self {
        // The samples before the place that has a moment of the longer file.
        let at = |wall: i64| {
            let length = u64::from(coding.place().max(1));
            u64::try_from(coding.samples(wall - part.zero_us)).unwrap_or(0) / length * length
        };
        Self {
            from: at(part.from_us),
            until: at(part.until_us),
            cuts: keys.iter().map(|key| at(*key)).collect(),
        }
    }
    /// The next such end.
    fn cut(&self, after: u64) -> u64 {
        let next = self.cuts.partition_point(|at| *at <= after);
        let cut = self.cuts.get(next).copied();
        cut.unwrap_or(self.until).min(self.until)
    }
}

impl Plan {
    fn new(
        format: Arc<SoundFormat>,
        coding: Coding,
        fit: SoundFit,
        grid: Option<Grid>,
        stretches: Vec<Stretch>,
    ) -> Self {
        let count = grid.as_ref().map_or(0, |grid| grid.from);
        Self {
            format,
            coding,
            fit,
            grid,
            stretches,
            laid_out: false,
            now: 0,
            begun: false,
            fresh: true,
            ahead: None,
            open: VecDeque::new(),
            count,
            rest: None,
            heard_us: 0,
            others: vec![],
        }
    }

    /// How many samples off is nothing to put right.
    fn off(&self, samples: u32) -> i64 {
        i64::from((samples / 2).max(self.coding.rate / 50))
    }

    /// Silence before a block of so many samples comes in so many, or a multiple of it. In a part, where its blocks have to
    /// fill the places, that is a whole block.
    fn unit(&self, samples: u32) -> u32 {
        let fills = self.coding.place().is_multiple_of(samples);
        match (&self.grid, self.coding.cut()) {
            (Some(_), None) if fills => samples,
            _ => self.coding.unit(),
        }
    }

    /// The samples that are left up to where a part has to end a block.
    fn room(&self) -> u64 {
        let end = match (&self.grid, self.coding.cut()) {
            (None, _) => return u64::MAX,
            (Some(grid), None) => grid.cut(self.count),
            // Its blocks are made to end there.
            (Some(grid), Some(_)) => grid.until,
        };
        end.saturating_sub(self.count)
    }

    /// The samples before a moment of the stretch `n`.
    fn samples_at(&self, n: usize, wall: i64) -> i64 {
        let stretch = self.stretches[n];
        self.coding.samples(stretch.at_us + wall - stretch.from)
    }

    /// The next block that belongs into the file, of the stretch that is gone through.
    fn advance(&mut self) {
        self.ahead = None;
        let (to, last) = (
            self.stretches[self.now].to,
            self.now + 1 == self.stretches.len(),
        );
        while let Some((n, blocks)) = self.open.back_mut()
            && *n == self.now
        {
            let piece = match blocks.next_piece() {
                Ok(Some(piece)) => piece,
                Ok(None) => return,
                Err(error) => return say(&error),
            };
            let long = i64::from(piece.duration_us);
            if !Arc::ptr_eq(&piece.format, &self.format) && piece.format != self.format {
                match self.others.iter().position(|(f, _)| *f == piece.format) {
                    Some(at) => self.others[at].1 += long,
                    // Nobody changes a camera's format more often than that.
                    None if self.others.len() < 8 => self.others.push((piece.format, long)),
                    None => {}
                }
                continue;
            }
            let Some(samples) = self.coding.length(piece.bytes, piece.duration_us) else {
                continue;
            };
            // One that goes on where the pictures don't is left out, but for a hair.
            let end = piece.wall_us.saturating_add(self.coding.us(samples.into()));
            if piece.wall_us >= to || !last && end > to + 20_000 {
                continue;
            }
            self.heard_us += long;
            self.ahead = Some((piece, samples));
            return;
        }
    }

    /// Goes on to the stretch `self.now`, and says where it begins in the file.
    fn turn(&mut self, range: &RecordingRange) {
        let Stretch { from, to, .. } = self.stretches[self.now];
        // A part's first place may begin before its first picture.
        let early = match &self.grid {
            Some(_) if self.now == 0 => EARLY_US,
            _ => 0,
        };
        match open(range, from - early, to) {
            Ok(blocks) => self.open.push_back((self.now, blocks)),
            Err(error) => say(&error),
        }
        self.fresh = true;
        self.advance();
        if self.laid_out {
            return;
        }
        let before = match self.now.checked_sub(1).map(|n| self.stretches[n]) {
            Some(s) => s.at_us + s.to - s.from,
            None => match self.fit {
                SoundFit::Part(part) => from - part.zero_us,
                SoundFit::Whole => 0,
            },
        };
        self.stretches[self.now].at_us = before;
        if self.grid.is_some() {
            return;
        }
        // What is missing to whole blocks between the sound so far and the first of this stretch.
        let first = self.ahead.as_ref().map(|(piece, _)| piece.wall_us);
        let wanted = self.samples_at(self.now, first.unwrap_or(from)) - self.count as i64;
        let unit = i64::from(self.coding.unit());
        let missing = match first {
            _ if wanted < 0 => -wanted,
            Some(_) => (unit - wanted % unit) % unit,
            None => 0,
        };
        self.stretches[self.now].at_us = before + self.coding.us(missing);
    }

    /// What comes next, and the samples of it count as planned.
    fn span(&mut self, range: &RecordingRange) -> Option<Span> {
        if let Some(rest) = self.rest.take() {
            return Some(rest);
        }
        loop {
            let room = self.room();
            if room == 0 {
                return None;
            }
            if self.now >= self.stretches.len() {
                // The next part may begin later than these pictures end.
                let left = self.grid.as_ref()?.until - self.count;
                return Some(self.silent(i64::try_from(left).unwrap_or(i64::MAX)));
            }
            if !std::mem::replace(&mut self.begun, true) {
                self.turn(range);
            }
            let Some((piece, samples)) = &self.ahead else {
                // No more in this stretch. Silence goes to the end of the last one, so that nobody waits for more.
                let to = self.stretches[self.now].to;
                let left = self.samples_at(self.now, to) - self.count as i64;
                let last = self.now + 1 == self.stretches.len();
                let unit = i64::from(self.coding.unit());
                if last && self.grid.is_none() && left >= unit {
                    return Some(self.silent(left / unit * unit));
                }
                self.now += 1;
                self.begun = false;
                continue;
            };
            let (samples, wall) = (*samples, piece.wall_us);
            let unit = i64::from(self.unit(samples));
            let wanted = self.samples_at(self.now, wall) - self.count as i64;
            let (late, early) = match (self.fresh, &self.grid) {
                (false, _) => (self.off(samples), self.off(samples)),
                (true, None) => (0, self.off(samples)),
                // What lies more in the place before belongs to the part before.
                (true, Some(_)) => (0, unit / 2),
            };
            let silent = (wanted + unit / 2).div_euclid(unit) * unit;
            if wanted > late && silent > 0 {
                return Some(self.silent(silent));
            }
            let mut skip = 0;
            if wanted < -early {
                // It begins inside what is there already.
                skip = match self.coding.cut() {
                    Some(_) => u32::try_from(-wanted).unwrap_or(u32::MAX).min(samples),
                    None => samples,
                };
            }
            let taken = u64::from(samples - skip).min(room) as u32;
            if taken < samples - skip && self.coding.cut().is_none() {
                return Some(self.silent(room as i64));
            }
            let (piece, _) = self.ahead.take()?;
            let stretch = self.now;
            self.advance();
            if taken > 0 {
                self.fresh = false;
                self.count += u64::from(taken);
                return Some(Span::Heard(Part {
                    piece,
                    stretch,
                    skip,
                    samples: taken,
                    into: 0,
                }));
            }
        }
    }

    /// Silence of so many samples, as far as it goes into one fragment.
    fn silent(&mut self, samples: i64) -> Span {
        let unit = self.coding.unit();
        let most = (self.coding.rate / 4 / unit).max(1) * unit;
        let most = self.room().min(most.into()) as u32;
        let samples = u32::try_from(samples).unwrap_or(u32::MAX).min(most);
        self.count += u64::from(samples);
        Span::Silent(samples)
    }

    /// The next fragment. `begins` is where the last one ended.
    fn next(&mut self, range: &RecordingRange, begins: u64) -> Option<Group> {
        let quarter = u64::from(self.coding.rate / 4);
        let (mut blocks, mut at) = (vec![], begins);
        let cut = self.grid.as_ref().map_or(u64::MAX, |g| g.cut(begins));
        while at - begins < quarter && at < cut && blocks.len() < GROUP_BLOCKS {
            let made = match self.coding.cut() {
                Some(length) => self.cut(range, at, length).into_iter().collect(),
                None => self.blocks(range),
            };
            if made.is_empty() {
                break;
            }
            at += made.iter().map(|b| u64::from(b.samples)).sum::<u64>();
            blocks.extend(made);
        }
        // What comes before this fragment was read.
        let first = blocks
            .iter()
            .flat_map(|b| &b.parts)
            .map(|p| p.stretch)
            .min();
        let first = first.unwrap_or(self.now);
        while self.open.front().is_some_and(|(n, _)| *n < first) && self.open.len() > 1 {
            self.open.pop_front();
        }
        (!blocks.is_empty()).then_some(Group { at: begins, blocks })
    }

    /// The camera's next block as it is, or silence in blocks.
    fn blocks(&mut self, range: &RecordingRange) -> Vec<Block> {
        match self.span(range) {
            None => vec![],
            Some(Span::Heard(part)) => vec![Block {
                samples: part.samples,
                bytes: (part.piece.bytes as usize).max(self.coding.silence(part.samples).len()),
                parts: vec![part],
            }],
            Some(Span::Silent(samples)) => {
                let block = |samples| Block {
                    parts: vec![],
                    samples,
                    bytes: self.coding.silence(samples).len(),
                };
                let lengths = self.coding.silent_blocks(samples);
                lengths.into_iter().map(block).collect()
            }
        }
    }

    /// The next block of `length` samples, whatever the camera's are. The last one is filled up with silence.
    fn cut(&mut self, range: &RecordingRange, at: u64, length: u32) -> Option<Block> {
        let (mut parts, mut filled) = (vec![], 0);
        while filled < length {
            let room = length - filled;
            match self.span(range) {
                None if filled == 0 => return None,
                None => break,
                Some(Span::Silent(samples)) => {
                    if samples > room {
                        self.rest = Some(Span::Silent(samples - room));
                    }
                    filled += samples.min(room);
                }
                Some(Span::Heard(mut part)) => {
                    if part.samples > room {
                        let mut rest = part.clone();
                        rest.skip += room;
                        rest.samples -= room;
                        self.rest = Some(Span::Heard(rest));
                        part.samples = room;
                    }
                    part.into = filled;
                    filled += part.samples;
                    parts.push(part);
                }
            }
        }
        let bytes = match parts.is_empty() {
            true => self.coding.flac(at, length, None).len(),
            false => self.coding.flac_size(at, length),
        };
        Some(Block {
            parts,
            samples: length,
            bytes,
        })
    }

    /// A block's bytes for the file, with silence for what is gone.
    fn read(&mut self, at: u64, block: &Block) -> Bytes {
        let mut sound = |part: &Part| {
            let of = |(n, _): &&mut (usize, Box<dyn Blocks>)| *n == part.stretch;
            let (_, blocks) = self.open.iter_mut().find(of)?;
            let read = blocks.read(&part.piece).ok()??;
            (read.len() == part.piece.bytes as usize).then_some(read)
        };
        let (Some(law), Some(length)) = (self.coding.law(), self.coding.cut()) else {
            let read = block.parts.first().and_then(&mut sound);
            return read.unwrap_or_else(|| self.coding.silence(block.samples));
        };
        if block.parts.is_empty() {
            return self.coding.flac(at, length, None);
        }
        let channels = usize::from(self.coding.channels);
        let mut samples = vec![0; length as usize * channels];
        for part in &block.parts {
            let Some(read) = sound(part) else { continue };
            let from = read.iter().skip(part.skip as usize * channels);
            let to = samples.iter_mut().skip(part.into as usize * channels);
            let both = to.zip(from).take(part.samples as usize * channels);
            both.for_each(|(to, from)| *to = law.sample(*from));
        }
        self.coding.flac(at, length, Some(&samples))
    }
}

fn say(error: &crate::Error) {
    eprintln!("an export goes on without some of its sound: {error}");
}

/// The sound of a file that is being sent.
pub(super) struct ExportSound {
    pub track: SoundTrack,
    /// The recording the sound is read from: of a part, a little more than its pictures.
    range: Option<RecordingRange>,
    plan: Plan,
    next: Option<Group>,
    /// What a fragment takes without its blocks.
    overhead: usize,
    /// The bytes that were promised and are still to come.
    left: u64,
    /// Where the sound that was handed out ends, in samples, and whether all of it was without a hole.
    end: u64,
    whole: bool,
    /// The box that stands for what is missing at the end was begun.
    filling: bool,
}

impl ExportSound {
    /// Lays out the sound of `stretches`, which lie between gaps, and adds up what it takes. None without any. Where the
    /// camera's format changed, the one that lasted longer is taken, as a track has but one. `keys` are the whole pictures
    /// of a part. A part without sound of its own is silent where the longer file had some before.
    pub fn plan(
        range: &RecordingRange,
        stretches: &[(i64, i64)],
        fit: SoundFit,
        keys: &[i64],
    ) -> Result<Option<Self>> {
        let (Some((from, _)), Some((_, to))) = (stretches.first(), stretches.last()) else {
            return Ok(None);
        };
        // Most cameras have none at all, and this is all it costs them.
        let since = match fit {
            SoundFit::Whole => *from,
            SoundFit::Part(part) => part.zero_us.min(part.from_us),
        };
        let Some(heard) = newest(range, since, *to)? else {
            return Ok(None);
        };
        let own = match fit {
            SoundFit::Whole => None,
            SoundFit::Part(part) => Some(bind(range, part.from_us - EARLY_US, part.until_us)?),
        };
        let pictures = range;
        let range = own.as_ref().unwrap_or(range);
        let mut found = first(range, stretches)?;
        if found.is_none() && own.is_some() {
            found = first(&bind(pictures, heard.0, heard.1)?, &[heard])?;
        }
        let Some(mut format) = found else {
            return Ok(None);
        };
        let one = Sample {
            size: 0,
            duration: 0,
            key: true,
        };
        let overhead = soundtrack::header(1, 0, &[one])?.len() - ENTRY;
        let stretch = |(from, to): &(i64, i64)| Stretch {
            from: *from,
            to: *to,
            at_us: 0,
        };
        let mut settled = false;
        loop {
            let (coding, track) = Coding::of(&format)?;
            let all: Vec<_> = stretches.iter().map(stretch).collect();
            let grid = match fit {
                SoundFit::Whole => None,
                SoundFit::Part(part) => Some(Grid::new(&coding, part, keys)),
            };
            let begins = grid.as_ref().map_or(0, |grid| grid.from);
            let mut plan = Plan::new(format.clone(), coding.clone(), fit, grid.clone(), all);
            let (mut left, mut at) = (0, begins);
            while let Some(group) = plan.next(range, at) {
                left += group.bytes(&coding, overhead) as u64;
                at = group.end();
            }
            let usable = |(f, _): &(Arc<SoundFormat>, i64)| Coding::of(f).is_ok();
            let others = plan.others.drain(..).filter(usable);
            if let Some((other, us)) = others.max_by_key(|(_, us)| *us)
                && us > plan.heard_us
                && !settled
            {
                (format, settled) = (other, true);
                continue;
            }
            if plan.heard_us == 0 && grid.is_none() {
                return Ok(None);
            }
            let mut again = Plan::new(format, coding, fit, grid, plan.stretches);
            again.laid_out = true;
            return Ok(Some(Self {
                track,
                next: again.next(range, begins),
                plan: again,
                range: own,
                overhead,
                left,
                end: begins,
                whole: true,
                filling: false,
            }));
        }
    }

    /// Bytes still to come.
    pub fn left(&self) -> u64 {
        self.left
    }

    /// Whether the sound that was handed out has no hole, and that of a part ends where the next one's begins.
    pub fn fits(&self) -> bool {
        let grid = self.plan.grid.as_ref();
        self.whole && grid.is_none_or(|grid| grid.until <= self.end)
    }

    /// Whether a stretch begins with the picture taken at `wall`.
    pub fn begins(&self, wall: i64) -> bool {
        self.plan.stretches.iter().any(|s| s.from == wall)
    }

    /// The time of a picture in the file, in ticks of 90 kHz. None in a part, whose pictures have the times they always had.
    pub fn tick(&self, wall: i64) -> Option<u64> {
        if self.plan.grid.is_some() {
            return None;
        }
        let all = &self.plan.stretches;
        let n = all.partition_point(|s| s.from <= wall).saturating_sub(1);
        let at = match all.get(n) {
            // The file begins with it, whatever the others wait for.
            Some(s) if n == 0 && wall <= s.from => 0,
            Some(s) => s.at_us + wall - s.from,
            None => 0,
        };
        let ticks = i128::from(at.max(0)) * i128::from(RATE) / 1_000_000;
        Some(ticks as u64)
    }

    /// The next fragment, if it begins before the file's tick `before`, or any without one.
    pub fn fragment(
        &mut self,
        range: &RecordingRange,
        before: Option<u64>,
        seq: u32,
    ) -> Result<Option<(Bytes, SoundRun)>> {
        let range = self.range.as_ref().unwrap_or(range);
        let rate = u64::from(self.plan.coding.rate);
        // Where this part begins in the longer file.
        let later = match (&self.plan.grid, self.plan.stretches.first()) {
            (Some(_), Some(first)) => first.at_us.max(0).unsigned_abs() * 9 / 100,
            _ => 0,
        };
        let begins = |g: &mut Group| {
            before.is_none_or(|tick| {
                u128::from(g.at) * u128::from(RATE) < u128::from(tick + later) * u128::from(rate)
            })
        };
        while let Some(group) = self.next.take_if(begins) {
            let size = group.bytes(&self.plan.coding, self.overhead) as u64;
            let left = self.left;
            let size = match left.checked_sub(size) {
                // More than was there before. It has no room.
                None => None,
                // A box needs this much, so a smaller rest goes with this fragment.
                Some(rest) if rest < FREE => Some(left),
                Some(_) => Some(size),
            };
            let made = size.map(|size| {
                let samples = read(&mut self.plan, &group);
                let bytes = soundtrack::fragment(seq, group.at, &samples, Some(size as usize));
                (size, samples, bytes)
            });
            self.next = self.plan.next(range, group.end());
            let Some((size, samples, Ok(bytes))) = made else {
                // The pictures go on all the same.
                self.whole = false;
                continue;
            };
            self.left -= size;
            self.end = group.end();
            let run = SoundRun {
                at: group.at,
                at_us: self.plan.coding.us(group.at as i64),
                rate: self.plan.coding.rate,
                samples,
            };
            return Ok(Some((bytes.into(), run)));
        }
        Ok(None)
    }

    /// What stands at the end of the file for sound that was there when its size was worked out and isn't any more.
    pub fn filler(&mut self) -> Option<Bytes> {
        if self.left == 0 {
            return None;
        }
        let mut out = vec![];
        if !std::mem::replace(&mut self.filling, true) {
            match u32::try_from(self.left) {
                Ok(size) => {
                    out.extend(size.to_be_bytes());
                    out.extend(b"free");
                }
                Err(_) => {
                    out.extend(1u32.to_be_bytes());
                    out.extend(b"free");
                    out.extend(self.left.to_be_bytes());
                }
            }
        }
        let size = self.left.min(FILLER).max(out.len() as u64);
        out.resize(size as usize, 0);
        self.left -= size;
        Some(out.into())
    }
}

impl Group {
    fn end(&self) -> u64 {
        self.at
            + self
                .blocks
                .iter()
                .map(|b| u64::from(b.samples))
                .sum::<u64>()
    }
}

/// What goes into the file for a fragment.
fn read(plan: &mut Plan, group: &Group) -> Vec<SoundSample> {
    let (mut at, mut samples) = (group.at, vec![]);
    for block in &group.blocks {
        let data = plan.read(at, block);
        at += u64::from(block.samples);
        samples.push(SoundSample {
            data,
            ticks: block.samples,
        });
    }
    samples
}

impl ArchiveReader {
    /// Whether any sound of a stream from before a moment is there. It looks at one row.
    pub fn sound_before(&self, key: &StreamKey, at: i64) -> Result<bool> {
        let name = key.to_string();
        // What was recorded just now isn't in the index yet.
        if let Some(core) = self.lock_core()?
            && (core.recent_sounds.iter()).any(|r| *r.stream == *name && r.wall < at)
        {
            return Ok(true);
        }
        let db = index::reader(&self.cfg.index)?;
        if !index::has_sounds(&db)? {
            return Ok(false);
        }
        let sql = "SELECT EXISTS(SELECT 1 FROM sounds WHERE stream=? AND wall<?)";
        Ok(db.query_row(sql, (name, at), |r| r.get(0))?)
    }
}

/// The same stream between two other moments.
fn bind(range: &RecordingRange, from: i64, to: i64) -> Result<RecordingRange> {
    let kinds = [StreamKind::Main, StreamKind::Sub];
    let (camera, kind) = range.stream.rsplit_once('/').unwrap_or_default();
    let kind = kinds.into_iter().find(|k| k.to_string() == kind);
    let key = kind.and_then(|kind| StreamKey::new(camera, kind).ok());
    let key = key.ok_or(Error::State("a stream without a name"))?;
    range.reader.bind(&key, from, to.max(from + 1))
}

/// The newest file of sound that reaches into `[from, to)`, as when it begins and ends. It looks at a few rows and no more.
fn newest(range: &RecordingRange, from: i64, to: i64) -> Result<Option<(i64, i64)>> {
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Some(mut fake) = super::fake::open(range, from, to) {
        let first = fake.next_piece()?;
        return Ok(first.map(|piece| (piece.wall_us, to)));
    }
    let inside = |(begins, ends): &(i64, i64)| *begins < to && *ends > from;
    if let Some(core) = range.reader.lock_core()? {
        let ours = core.recent_sounds.iter().rev();
        let ours = ours.filter(|r| *r.stream == *range.stream);
        if let Some(found) = ours.map(|r| (r.wall, r.end)).find(inside) {
            return Ok(Some(found));
        }
    }
    if !index::has_sounds(&range.db)? {
        return Ok(None);
    }
    let mut files = range.db.prepare_cached(
        "SELECT wall,end_us FROM sounds WHERE stream=? AND wall<? ORDER BY wall DESC LIMIT 4",
    )?;
    let files = files.query_map((&range.stream, to), |r| Ok((r.get(0)?, r.get(1)?)))?;
    let files = files.collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
    Ok(files.into_iter().find(inside))
}

/// The format of the first block that can be used.
fn first(range: &RecordingRange, stretches: &[(i64, i64)]) -> Result<Option<Arc<SoundFormat>>> {
    for (from, to) in stretches {
        let mut blocks = open(range, *from, *to)?;
        while let Some(piece) = blocks.next_piece()? {
            if let Ok((coding, _)) = Coding::of(&piece.format)
                && coding.length(piece.bytes, piece.duration_us).is_some()
            {
                return Ok(Some(piece.format));
            }
        }
    }
    Ok(None)
}
