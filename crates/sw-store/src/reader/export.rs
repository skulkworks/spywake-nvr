//! Exact-size MP4 export with no staged file, long SQLite transaction or retained media handle.
#[cfg(any(test, feature = "test-fixtures"))]
mod fake;
mod sound;
#[cfg(test)]
mod tests;
use super::*;
use crate::soundtrack;
use bytes::Bytes;
#[cfg(any(test, feature = "test-fixtures"))]
pub use fake::fake_sound;
use sound::ExportSound;
pub use sound::{SoundFit, SoundPart};
use std::collections::VecDeque;
use sw_media::{AccessUnit, Recorded, SoundRun, SoundTrack};

/// Limits applied to the actual key-aligned interval and complete response.
#[derive(Clone, Copy)]
pub struct ExportLimits {
    /// Maximum key-aligned duration including the last picture.
    pub duration_us: u64,
    /// Maximum response size including initialization and fragment headers.
    pub bytes: u64,
    /// Most gaps an export skipping them may leave out; preflight stops as soon as there are more.
    pub gaps: usize,
}
struct Run {
    segment: usize,
    first: Frame,
    last: Frame,
}

/// Preflighted streaming MP4. Drop this value to cancel.
pub struct ExportStream {
    /// Actual first included key's presentation time.
    pub start_us: i64,
    /// Exclusive end of the final included picture.
    pub end_us: i64,
    /// Exact size of a completed export.
    pub content_length: u64,
    /// Requested time left out of the file, in order: only from `export_skipping_gaps`.
    pub gaps: Vec<(i64, i64)>,
    range: RecordingRange,
    runs: VecDeque<Run>,
    init: Option<Vec<u8>>,
    next: Option<Frame>,
    tick: u64,
    seq: u32,
    /// Bytes of the beginning and the pictures that are still to come.
    remaining: u64,
    sound: Option<ExportSound>,
}

enum Part {
    /// With the tick it begins at.
    Picture(Frame, Bytes, u64),
    Sound(SoundRun),
    Filler,
}

impl ExportPart {
    /// The same for whoever makes another file of it. Beside sound a picture's time is the one in the file, which is where the
    /// sound belongs to it; without sound it is when it was taken.
    pub fn recorded(self) -> impl Iterator<Item = Recorded> {
        let (first, second) = match self {
            Self::Picture {
                mut unit,
                at_us,
                begins,
            } => {
                if let Some(at_us) = at_us {
                    unit.wall_us = at_us;
                }
                let begins = begins.then_some(Recorded::Begins);
                (begins, Some(Recorded::Picture(unit)))
            }
            Self::Sound(run) => (None, Some(Recorded::Sound(run))),
            Self::Filler => (None, None),
        };
        first.into_iter().chain(second)
    }
}

/// What is in a fragment of the file.
pub enum ExportPart {
    /// One picture, as it was recorded.
    Picture {
        /// The picture.
        unit: AccessUnit,
        /// Its time in a file with sound, in microseconds.
        at_us: Option<i64>,
        /// Whether a stretch without a gap begins with it. Known only of a file with sound.
        begins: bool,
    },
    /// Sound that begins no earlier than the picture before it, and before the next one does.
    Sound(SoundRun),
    /// Nothing: bytes at the end that stand for sound which is gone since the file was begun.
    Filler,
}

// Keep the tfdt at version 1 for every picture. Header length then does not change
// across the 32-bit decode-time boundary, and preflight needs only index totals.
fn header(seq: u32, tick: u64, sample: mp4::Sample) -> Result<Vec<u8>> {
    let mut h = mp4::fragment(seq, u64::MAX, &[sample])?;
    let at = h
        .windows(4)
        .position(|v| v == b"tfdt")
        .ok_or(Error::State("missing decode-time box"))?;
    ensure!(
        h.get(at + 4) == Some(&1),
        "invalid generated decode-time box"
    );
    h.get_mut(at + 8..at + 16)
        .ok_or(Error::State("short decode-time box"))?
        .copy_from_slice(&tick.to_be_bytes());
    Ok(h)
}
impl RecordingRange {
    /// Preflight a single continuous, format-compatible export. Preparation reads init
    /// boxes and frame metadata; the caller drives media reads with next_chunk.
    pub fn export(self, limits: ExportLimits) -> Result<ExportStream> {
        self.preflight(limits, false)
    }
    /// Preflight one format-compatible export of every run in the range, with the time between runs left out: each
    /// later run starts at its key and follows the previous run's last picture directly in the file's timeline. The
    /// duration limit counts the exported pictures, not the span. Without any gap the result is the same as `export`.
    pub fn export_skipping_gaps(self, limits: ExportLimits) -> Result<ExportStream> {
        self.preflight(limits, true)
    }
    fn preflight(self, limits: ExportLimits, skip: bool) -> Result<ExportStream> {
        if !skip && self.end.abs_diff(self.start) > limits.duration_us {
            return Err(Error::LimitExceeded);
        }
        let mut gaps = vec![];
        let first = match self.covering(self.start)? {
            Some(at) => self
                .find_in(at.segment, at.frame.pos, false, true, true)?
                .map(|frame| Located {
                    segment: at.segment,
                    frame,
                }),
            // Skipping gaps, a range that starts in one begins at the first key after it.
            None if skip => self
                .find(
                    Position {
                        wall_us: self.start,
                        sequence: 0,
                    },
                    true,
                    true,
                    true,
                )?
                .filter(|p| p.frame.pos.wall_us < self.end),
            None => None,
        };
        let Located {
            segment: at,
            frame: first,
        } = first.ok_or(Error::RangeGap)?;
        let start_us = first.pos.wall_us;
        if start_us > self.start.saturating_add(playback::CONTIGUITY_US) {
            gaps.push((self.start, start_us));
            if gaps.len() > limits.gaps {
                return Err(Error::LimitExceeded);
            }
        }
        let mut format = None;
        // Media time of the runs before the current one, for the duration limit when skipping gaps.
        let mut media = 0i64;
        let mut run_start = start_us;
        let mut init = None;
        let mut end_us = start_us;
        let mut bytes = 0u64;
        let mut runs = VecDeque::new();
        let overhead = header(1, 0, first.sample)?.len() as u64;
        for i in at..self.segments.len() {
            let seg = &self.segments[i];
            if seg.wall >= self.end {
                break;
            }
            if seg.end <= start_us {
                continue;
            }
            let gap = seg.wall > end_us.saturating_add(playback::CONTIGUITY_US);
            let start = if i == at {
                first.clone()
            } else {
                if gap && !skip {
                    return Err(Error::RangeGap);
                }
                // Each run starts at a key; after a gap or a decoder reset the file needs one to continue.
                let start = self
                    .find_in(
                        i,
                        Position {
                            wall_us: i64::MIN,
                            sequence: 0,
                        },
                        true,
                        true,
                        false,
                    )?
                    .ok_or(Error::Pruned)?;
                if skip && (gap || self.reset(i)) && !start.sample.key {
                    return Err(Error::RangeGap);
                }
                if gap {
                    gaps.push((end_us, start.pos.wall_us));
                    if gaps.len() > limits.gaps {
                        return Err(Error::LimitExceeded);
                    }
                    media = media.saturating_add(end_us.saturating_sub(run_start));
                    run_start = start.pos.wall_us;
                }
                start
            };
            // Each segment file is opened at most once: the init box comes from the index where it has it, and the
            // one open serves both a missing init box and the size check.
            let mut file = None;
            let same = seg.format_id.is_some() && seg.format_id == format;
            if !same {
                let h = match self.indexed_init(i)? {
                    Some(h) => h,
                    None => {
                        let f = file.insert(
                            self.reader
                                .cfg
                                .open_segment(&seg.path, false)
                                .map_err(media_error)?,
                        );
                        let h = mp4::read_init(f)?;
                        self.remember_init(i, &h)?;
                        h
                    }
                };
                if let Some(old) = &init {
                    if *old != h {
                        return Err(Error::FormatChange {
                            at_us: start.pos.wall_us,
                        });
                    }
                } else {
                    bytes = h.len() as u64;
                    init = Some(h);
                }
                format = seg.format_id;
            }
            if i != at && self.reset(i) && !skip {
                return Err(Error::RangeGap);
            }
            let last = self
                .find_in(
                    i,
                    Position {
                        wall_us: self.end,
                        sequence: 0,
                    },
                    false,
                    false,
                    false,
                )?
                .ok_or(Error::Pruned)?;
            if let Some((_, watermark)) = seg.committed {
                let f = match file {
                    Some(f) => f,
                    None => self
                        .reader
                        .cfg
                        .open_segment(&seg.path, false)
                        .map_err(media_error)?,
                };
                if f.metadata()?.len() < watermark as u64 {
                    return Err(Error::Pruned);
                }
            }
            let count = last
                .pos
                .sequence
                .checked_sub(start.pos.sequence)
                .and_then(|v| v.checked_add(1))
                .ok_or(Error::RangeGap)?;
            let payload = last
                .byte_end
                .checked_sub(start.byte_end)
                .and_then(|v| v.checked_add(u64::from(start.sample.size)))
                .ok_or(Error::RangeGap)?;
            bytes = overhead
                .checked_mul(count)
                .and_then(|n| n.checked_add(payload))
                .and_then(|n| n.checked_add(bytes))
                .ok_or(Error::LimitExceeded)?;
            end_us = last.end();
            let duration = if skip {
                media
                    .saturating_add(end_us.saturating_sub(run_start))
                    .unsigned_abs()
            } else {
                end_us.abs_diff(start_us)
            };
            if bytes > limits.bytes || duration > limits.duration_us {
                return Err(Error::LimitExceeded);
            }
            runs.push_back(Run {
                segment: i,
                first: start,
                last,
            });
        }
        if runs.is_empty() {
            return Err(Error::RangeGap);
        }
        if end_us.saturating_add(playback::CONTIGUITY_US) < self.end {
            if !skip {
                return Err(Error::RangeGap);
            }
            gaps.push((end_us, self.end));
        }
        if gaps.len() > limits.gaps {
            return Err(Error::LimitExceeded);
        }
        Ok(ExportStream {
            range: self,
            runs,
            init,
            next: None,
            start_us,
            end_us,
            content_length: bytes,
            gaps,
            remaining: bytes,
            seq: 1,
            tick: 0,
            sound: None,
        })
    }
}
impl ExportStream {
    /// Puts the sound that was recorded with these pictures beside them, as a second track, and counts it in
    /// `content_length`. Called before anything of the file is taken. Where there is no sound at all the file stays what it
    /// was. What can't be read is silence. The pictures' times go by when they were taken then, as the sound's do.
    pub fn with_sound(mut self, limits: ExportLimits, fit: SoundFit) -> Result<ExportStream> {
        let mut stretches: Vec<(i64, i64)> = vec![];
        for run in &self.runs {
            let (from, to) = (run.first.pos.wall_us, run.last.end());
            match stretches.last_mut() {
                Some((_, end)) if from <= end.saturating_add(playback::CONTIGUITY_US) => {
                    *end = to.max(*end);
                }
                _ => stretches.push((from, to)),
            }
        }
        let keys = match fit {
            SoundFit::Whole => vec![],
            SoundFit::Part(_) => self.keys()?,
        };
        let planned = ExportSound::plan(&self.range, &stretches, fit, &keys);
        let planned = planned.unwrap_or_else(|error| {
            eprintln!("an export goes without its sound: {error}");
            None
        });
        let (Some(sound), Some(pictures)) = (planned, &self.init) else {
            return Ok(self);
        };
        let init = soundtrack::init(pictures, &sound.track)?;
        self.remaining = self.remaining - pictures.len() as u64 + init.len() as u64;
        self.content_length = self
            .remaining
            .checked_add(sound.left())
            .filter(|bytes| *bytes <= limits.bytes)
            .ok_or(Error::LimitExceeded)?;
        self.init = Some(init);
        self.sound = Some(sound);
        Ok(self)
    }
    /// When each whole picture was taken.
    fn keys(&self) -> Result<Vec<i64>> {
        let mut keys = vec![];
        for run in &self.runs {
            let mut next = run.first.sample.key.then(|| run.first.clone());
            let mut at = run.first.pos;
            loop {
                if let Some(key) = next {
                    keys.push(key.pos.wall_us);
                    at = key.pos;
                }
                next = self.range.find_in(run.segment, at, true, false, true)?;
                if next.as_ref().is_none_or(|key| key.pos > run.last.pos) {
                    break;
                }
            }
        }
        Ok(keys)
    }
    /// The file's sound track, if it has one.
    pub fn sound(&self) -> Option<&SoundTrack> {
        self.sound.as_ref().map(|sound| &sound.track)
    }
    /// Whether the sound handed out so far has no hole. Of a part whose file is complete: whether the next part's sound fits
    /// to it.
    pub fn sound_fits(&self) -> bool {
        self.sound.as_ref().is_none_or(ExportSound::fits)
    }
    /// How much of `content_length` is sound that is still to come.
    pub fn sound_bytes(&self) -> u64 {
        self.sound.as_ref().map_or(0, ExportSound::left)
    }
    /// Initialization first, then one bounded moof/mdat fragment per call. Errors
    /// after headers mean the transport must abort the response.
    pub fn next_chunk(&mut self) -> Result<Option<Bytes>> {
        if let Some(init) = self.take_init() {
            return Ok(Some(init));
        }
        Ok(self.advance()?.map(|(fragment, _)| fragment))
    }
    /// The file's beginning and the decoder parameters of every picture in it, for a caller that wants what is in it too
    /// (`next_part`). None once it was taken.
    pub fn begin(&mut self) -> Result<Option<(Bytes, Arc<Parameters>)>> {
        let Some(init) = self.take_init() else {
            return Ok(None);
        };
        let parameters = Arc::new(mp4::parameters(&init)?);
        Ok(Some((init, parameters)))
    }
    /// The next fragment of the file, as `next_chunk` gives it, with what is in it. `parameters` are those of `begin`.
    pub fn next_part(
        &mut self,
        parameters: &Arc<Parameters>,
    ) -> Result<Option<(Bytes, ExportPart)>> {
        let Some((fragment, part)) = self.advance()? else {
            return Ok(None);
        };
        let begins = |wall| self.sound.as_ref().is_some_and(|s| s.begins(wall));
        let part = match part {
            Part::Sound(run) => ExportPart::Sound(run),
            Part::Filler => ExportPart::Filler,
            Part::Picture(frame, data, tick) => ExportPart::Picture {
                unit: AccessUnit {
                    data,
                    parameters: parameters.clone(),
                    key: frame.sample.key,
                    wall_us: frame.pos.wall_us,
                    arrival_us: frame.pos.wall_us,
                    camera_tick: frame.tick,
                    sequence: frame.pos.sequence,
                    nominal_ticks: frame.sample.duration,
                },
                at_us: self
                    .sound
                    .as_ref()
                    .map(|_| (tick.saturating_mul(100) / 9) as i64),
                begins: begins(frame.pos.wall_us),
            },
        };
        Ok(Some((fragment, part)))
    }
    /// How long what was read so far plays, in microseconds.
    pub fn played_us(&self) -> u64 {
        self.tick.saturating_mul(100) / 9
    }
    fn take_init(&mut self) -> Option<Bytes> {
        let init = self.init.take()?;
        self.remaining -= init.len() as u64;
        Some(init.into())
    }
    fn advance(&mut self) -> Result<Option<(Bytes, Part)>> {
        if let Some((fragment, run)) = self.advance_sound()? {
            self.seq = self.seq.checked_add(1).ok_or(Error::LimitExceeded)?;
            return Ok(Some((fragment, Part::Sound(run))));
        }
        if !self.runs.is_empty() {
            return self.advance_pictures();
        }
        if self.remaining > 0 {
            return Err(Error::Pruned);
        }
        let filler = self.sound.as_mut().and_then(ExportSound::filler);
        Ok(filler.map(|filler| (filler, Part::Filler)))
    }
    /// The next sound, if it begins before the next picture. Sound that begins with a picture comes after it, so that
    /// whoever goes on from a key picture has both.
    fn advance_sound(&mut self) -> Result<Option<(Bytes, SoundRun)>> {
        let Some(sound) = &mut self.sound else {
            return Ok(None);
        };
        // The next picture begins where the one before it ended.
        let before = (!self.runs.is_empty()).then_some(self.tick);
        sound.fragment(&self.range, before, self.seq)
    }
    fn advance_pictures(&mut self) -> Result<Option<(Bytes, Part)>> {
        let Some(run) = self.runs.front() else {
            return Ok(None);
        };
        let mut f = self.next.take().unwrap_or_else(|| run.first.clone());
        let data = self.range.payload(&Located {
            segment: run.segment,
            frame: f.clone(),
        })?;
        let next = if f.pos == run.last.pos {
            None
        } else {
            let next = self
                .range
                .find_in(run.segment, f.pos, true, false, false)?
                .ok_or(Error::Pruned)?;
            if next.pos.sequence != f.pos.sequence.saturating_add(1) {
                return Err(Error::Pruned);
            }
            Some(next)
        };
        if let Some(sound) = &self.sound {
            let after = next.as_ref().or(self.runs.get(1).map(|run| &run.first));
            if let Some(ends) = sound.tick(after.map_or(f.end(), |next| next.pos.wall_us)) {
                let long = ends.saturating_sub(self.tick).max(1);
                f.sample.duration = u32::try_from(long).unwrap_or(u32::MAX);
            }
        }
        let mut out = header(self.seq, self.tick, f.sample)?;
        out.extend_from_slice(&data);
        self.remaining = self
            .remaining
            .checked_sub(out.len() as u64)
            .ok_or(Error::Pruned)?;
        let begins = self.tick;
        self.tick = self
            .tick
            .checked_add(u64::from(f.sample.duration))
            .ok_or(Error::LimitExceeded)?;
        self.seq = self.seq.checked_add(1).ok_or(Error::LimitExceeded)?;
        if next.is_none() {
            self.runs.pop_front();
        }
        self.next = next;
        Ok(Some((out.into(), Part::Picture(f, data, begins))))
    }
}
