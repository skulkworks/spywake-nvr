//! Exact-size MP4 export with no staged file, long SQLite transaction or retained media handle.
use super::*;
use bytes::Bytes;
use std::collections::VecDeque;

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
    remaining: u64,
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
        })
    }
}
impl ExportStream {
    /// Initialization first, then one bounded moof/mdat fragment per call. Errors
    /// after headers mean the transport must abort the response.
    pub fn next_chunk(&mut self) -> Result<Option<Bytes>> {
        if let Some(init) = self.init.take() {
            self.remaining -= init.len() as u64;
            return Ok(Some(init.into()));
        }
        let Some(run) = self.runs.front() else {
            return if self.remaining == 0 {
                Ok(None)
            } else {
                Err(Error::Pruned)
            };
        };
        let f = self.next.take().unwrap_or_else(|| run.first.clone());
        let data = self.range.payload(&Located {
            segment: run.segment,
            frame: f.clone(),
        })?;
        let mut out = header(self.seq, self.tick, f.sample)?;
        out.extend_from_slice(&data);
        self.remaining = self
            .remaining
            .checked_sub(out.len() as u64)
            .ok_or(Error::Pruned)?;
        self.tick = self
            .tick
            .checked_add(u64::from(f.sample.duration))
            .ok_or(Error::LimitExceeded)?;
        self.seq = self.seq.checked_add(1).ok_or(Error::LimitExceeded)?;
        if f.pos == run.last.pos {
            self.runs.pop_front();
        } else {
            let next = self
                .range
                .find_in(run.segment, f.pos, true, false, false)?
                .ok_or(Error::Pruned)?;
            if next.pos.sequence != f.pos.sequence.saturating_add(1) {
                return Err(Error::Pruned);
            }
            self.next = Some(next);
        }
        Ok(Some(out.into()))
    }
}
