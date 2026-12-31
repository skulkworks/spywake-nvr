//! Decode-ordered, credit-driven recorded access-unit delivery.
use super::*;
use bytes::Bytes;
use std::io::{Read, Seek, SeekFrom};
use sw_media::AccessUnit;

/// Recorded playback items, in decoder order.
pub enum PlaybackItem {
    /// Install these parameters and reset the decoder before the following key.
    Parameters(Arc<Parameters>),
    /// A chronological half-open interval without playable samples.
    Gap {
        /// First missing microsecond.
        start_us: i64,
        /// First available microsecond or binding end.
        end_us: i64,
    },
    /// One picture, with the original wall time, camera time and decode sequence.
    Picture(AccessUnit),
}

/// A finite forward cursor. Each call retrieves at most one picture payload.
pub struct Playback {
    binding: RecordingRange,
    next: Option<Located>,
    last: Option<(usize, Position, i64)>,
    config: Option<Arc<Parameters>>,
    announced: Option<usize>,
    required: Option<Position>,
    start: i64,
}
impl RecordingRange {
    /// Inspect decoder parameters without consuming or repositioning this binding.
    pub fn parameters(&self, pos: Position) -> Result<Arc<Parameters>> {
        self.in_range(pos)?;
        let loc = self.exact(pos)?;
        Ok(Arc::new(mp4::parameters(&self.format_init(loc.segment)?)?))
    }
    /// Fetch exactly one independent picture and its decoder parameters.
    pub fn read_key(&self, pos: Position) -> Result<AccessUnit> {
        self.in_range(pos)?;
        let loc = self.exact(pos)?;
        ensure!(loc.frame.sample.key, "position is not a keyframe");
        let parameters = Arc::new(mp4::parameters(&self.format_init(loc.segment)?)?);
        Ok(AccessUnit {
            parameters,
            key: true,
            wall_us: pos.wall_us,
            arrival_us: pos.wall_us,
            sequence: pos.sequence,
            camera_tick: loc.frame.tick,
            nominal_ticks: loc.frame.sample.duration,
            data: self.payload(&loc)?,
        })
    }
    /// Start at the preceding independent key. Call dependencies first for an interactive budget.
    pub fn playback(self, target: Position) -> Result<Playback> {
        let first = self.dependencies(target)?.key;
        let next = self.exact(first)?;
        Ok(Playback {
            start: first.wall_us,
            binding: self,
            next: Some(next),
            last: None,
            config: None,
            announced: None,
            required: Some(target),
        })
    }

    pub(super) fn payload(&self, loc: &Located) -> Result<Bytes> {
        let s = &self.segments[loc.segment];
        let f = &loc.frame;
        let mut off = f.off;
        if off.is_none() {
            // The captured pending picture may have flushed or committed while the client paused.
            let full_path = self.reader.cfg.root.join(&s.path);
            if let Some(core) = self.reader.lock_core()?
                && let Some(tail) = core
                    .recent
                    .get(&self.stream)
                    .and_then(|segments| segments.get(&(s.wall, full_path)))
                && let Some(p) = tail
                    .pending
                    .iter()
                    .chain(&tail.written)
                    .find(|p| p.wall == f.pos.wall_us && p.sequence == f.pos.sequence)
            {
                match &p.payload {
                    Payload::Buffered { bytes, .. } => return Ok(bytes.clone()),
                    Payload::Disk(v) => off = Some(*v),
                }
            }
            if off.is_none() {
                use rusqlite::OptionalExtension;
                off=self.db.query_row("SELECT off FROM frames WHERE segment=(SELECT id FROM segments WHERE path=?1) AND wall=?2 AND seq=?3",
                    params![s.path.to_str(),f.pos.wall_us,i64::try_from(f.pos.sequence)?],|r|r.get::<_,i64>(0)).optional()?.map(|n|n as u64);
            }
        }
        let mut file = self
            .reader
            .cfg
            .open_segment(&s.path, false)
            .map_err(media_error)?;
        file.seek(SeekFrom::Start(off.ok_or(Error::Pruned)?))?;
        let mut data = vec![0; f.sample.size as usize];
        file.read_exact(&mut data)?;
        Ok(data.into())
    }
}
impl Playback {
    /// For a reader that reads every picture in order rather than seeking to one (the analysis replay): a segment
    /// removed by retention, the first one included, is skipped and read as a gap, never [`Error::Pruned`]; and a
    /// broken decode chain to the target is played as it is. Interactive playback keeps the default, which refuses a
    /// target whose decode chain is gone.
    pub fn skip_pruned(mut self) -> Playback {
        self.required = None;
        self
    }

    /// End this cursor and reuse its original snapshot for another command.
    pub fn into_binding(self) -> RecordingRange {
        self.binding
    }
    /// The binding's index operations remain available while paused.
    pub fn binding(&self) -> &RecordingRange {
        &self.binding
    }

    /// Add what was recorded since the binding was captured; a cursor that had reached the end continues from its
    /// last picture.
    pub fn extend(&mut self) -> Result<Extension> {
        let grew = self.binding.extend()?;
        if self.next.is_none()
            && let Some((_, pos, _)) = self.last
        {
            self.next = self
                .binding
                .find(pos, true, false, false)?
                .filter(|p| p.frame.pos.wall_us < self.binding.end);
        }
        Ok(grew)
    }
    /// Whether the cursor has delivered every picture of its binding.
    pub fn at_end(&self) -> bool {
        self.next.is_none()
    }

    /// Read the next gap, configuration or picture. A completed cursor returns None.
    pub fn next_item(&mut self) -> Result<Option<PlaybackItem>> {
        loop {
            let Some(loc) = self.next.clone() else {
                return Ok(None);
            };
            let wall = loc.frame.pos.wall_us;
            if self.announced != Some(loc.segment) {
                let init = match self.binding.init(loc.segment) {
                    Err(Error::Pruned) => {
                        self.skip_segment(loc.segment)?;
                        continue;
                    }
                    result => result?,
                };
                let params = Arc::new(mp4::parameters(&init)?);
                let from = self.last.map_or(self.start, |v| v.2).max(self.start);
                if wall > from.saturating_add(playback::CONTIGUITY_US) {
                    self.config = None;
                    self.start = wall;
                    return Ok(Some(PlaybackItem::Gap {
                        start_us: from,
                        end_us: wall,
                    }));
                }
                self.announced = Some(loc.segment);
                let reset = self.binding.reset(loc.segment)
                    || self.config.as_deref() != Some(&params)
                    || self.last.is_some_and(|(_, last, _)| {
                        last.sequence.checked_add(1) != Some(loc.frame.pos.sequence)
                    });
                self.config = Some(params.clone());
                if reset {
                    return Ok(Some(PlaybackItem::Parameters(params)));
                }
            }
            let data = match self.binding.payload(&loc) {
                Err(Error::Pruned) => {
                    self.skip_segment(loc.segment)?;
                    continue;
                }
                result => result?,
            };
            if self.required == Some(loc.frame.pos) {
                self.required = None;
            }
            self.last = Some((loc.segment, loc.frame.pos, loc.frame.end()));
            self.next = self
                .binding
                .find(loc.frame.pos, true, false, false)?
                .filter(|p| p.frame.pos.wall_us < self.binding.end);
            if self.required.is_some()
                && self.next.as_ref().is_none_or(|next| {
                    next.segment != loc.segment
                        || loc.frame.pos.sequence.checked_add(1) != Some(next.frame.pos.sequence)
                })
            {
                return Err(Error::Pruned);
            }
            return Ok(Some(PlaybackItem::Picture(AccessUnit {
                parameters: self
                    .config
                    .clone()
                    .ok_or(Error::State("missing decoder configuration"))?,
                key: loc.frame.sample.key,
                wall_us: wall,
                arrival_us: wall,
                camera_tick: loc.frame.tick,
                sequence: loc.frame.pos.sequence,
                nominal_ticks: loc.frame.sample.duration,
                data,
            })));
        }
    }
    fn skip_segment(&mut self, i: usize) -> Result<()> {
        if self.required.is_some() {
            return Err(Error::Pruned);
        }
        self.config = None;
        self.announced = None;
        self.next = None;
        for j in i + 1..self.binding.segments.len() {
            if let Some(frame) = self.binding.find_in(
                j,
                Position {
                    wall_us: i64::MIN,
                    sequence: 0,
                },
                true,
                true,
                true,
            )? && frame.pos.wall_us < self.binding.end
            {
                self.next = Some(Located { segment: j, frame });
                break;
            }
        }
        Ok(())
    }
}
