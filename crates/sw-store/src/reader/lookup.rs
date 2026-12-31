//! Indexed picture and key lookups, including the uncommitted tail.
use super::*;
use rusqlite::OptionalExtension;

/// A navigated picture and the missing time intervals crossed to reach it.
pub struct Travel {
    /// Selected indexed picture.
    pub position: Position,
    /// Chronological half-open holes, in traversal order.
    pub gaps: Vec<(i64, i64)>,
}
impl RecordingRange {
    pub(super) fn in_range(&self, pos: Position) -> Result<()> {
        if (self.start..self.end).contains(&pos.wall_us) {
            Ok(())
        } else {
            Err(Error::RangeEnd)
        }
    }
    pub(super) fn find_in(
        &self,
        i: usize,
        at: Position,
        forward: bool,
        inclusive: bool,
        key: bool,
    ) -> Result<Option<Frame>> {
        let s = &self.segments[i];
        let accept = |p: Position| {
            if forward {
                p > at || inclusive && p == at
            } else {
                p < at || inclusive && p == at
            }
        };
        let mut best = None;
        if let Some((id, bytes)) = s.committed {
            let order = if forward { "ASC" } else { "DESC" };
            let cmp = if forward { ">" } else { "<" };
            let eq = if inclusive { "=" } else { "" };
            let keys = if key { "AND f.key=1" } else { "" };
            // Pre-round-two files had no saved sequence or cumulative byte count.
            // The fallback uses index metadata only and is evaluated only for legacy rows.
            let sequence = "coalesce(f.seq,?5+(SELECT count(*) FROM frames z WHERE z.segment=f.segment AND (z.wall,z.off)<(f.wall,f.off)))";
            let sql=format!("SELECT f.wall,{sequence},f.tick,f.off,f.size,f.duration,f.key,
                coalesce(f.byte_end,(SELECT sum(z.size) FROM frames z WHERE z.segment=f.segment AND (z.wall,z.off)<=(f.wall,f.off)))
                FROM frames f WHERE f.segment=?1 AND f.wall{cmp}=?2 AND f.off<?4 {keys}
                AND (f.wall{cmp}?2 OR {sequence}{cmp}{eq}?3) ORDER BY f.wall {order},f.off {order} LIMIT 1");
            let mut stmt = self.db.prepare_cached(&sql)?;
            best = stmt
                .query_row(
                    params![
                        id,
                        at.wall_us,
                        i64::try_from(at.sequence).unwrap_or(i64::MAX),
                        bytes,
                        i64::try_from(index::base_sequence(&s.path, s.wall))?
                    ],
                    |r| {
                        Ok(Frame {
                            pos: Position {
                                wall_us: r.get(0)?,
                                sequence: r.get::<_, i64>(1)? as u64,
                            },
                            tick: r.get(2)?,
                            off: Some(r.get::<_, i64>(3)? as u64),
                            sample: mp4::Sample {
                                size: r.get(4)?,
                                duration: r.get(5)?,
                                key: r.get(6)?,
                            },
                            byte_end: r.get::<_, i64>(7)? as u64,
                        })
                    },
                )
                .optional()?;
        }
        let at_index = s
            .tail
            .partition_point(|f| f.pos < at || (f.pos == at && forward != inclusive));
        let tail = if forward {
            s.tail[at_index..].iter().find(|f| !key || f.sample.key)
        } else {
            s.tail[..at_index]
                .iter()
                .rev()
                .find(|f| !key || f.sample.key)
        };
        if let Some(f) = tail.filter(|f| accept(f.pos))
            && best.as_ref().is_none_or(|old| {
                if forward {
                    f.pos < old.pos
                } else {
                    f.pos > old.pos
                }
            })
        {
            best = Some(f.clone());
        }
        Ok(best)
    }
    pub(super) fn find(
        &self,
        at: Position,
        forward: bool,
        inclusive: bool,
        key: bool,
    ) -> Result<Option<Located>> {
        let split = self.segments.partition_point(|s| s.wall <= at.wall_us);
        let indices: Box<dyn Iterator<Item = usize>> = if forward {
            Box::new(
                self.segments
                    .partition_point(|s| s.wall < at.wall_us)
                    .saturating_sub(1)..self.segments.len(),
            )
        } else {
            Box::new((0..split).rev())
        };
        for i in indices {
            if let Some(frame) = self.find_in(i, at, forward, inclusive, key)? {
                return Ok(Some(Located { segment: i, frame }));
            }
        }
        Ok(None)
    }
    pub(super) fn exact(&self, pos: Position) -> Result<Located> {
        self.find(pos, true, true, false)?
            .filter(|p| p.frame.pos == pos)
            .ok_or(Error::Pruned)
    }
    fn bound(&self, p: Option<Located>) -> Option<Position> {
        p.map(|p| p.frame.pos)
            .filter(|p| (self.start..self.end).contains(&p.wall_us))
    }
    /// The first presentation sample at or after a play position in the binding.
    pub fn at_or_after(&self, wall: i64) -> Result<Option<Position>> {
        if !(self.start..self.end).contains(&wall) {
            return Ok(None);
        }
        Ok(self.bound(self.find(
            Position {
                wall_us: wall,
                sequence: 0,
            },
            true,
            true,
            false,
        )?))
    }
    /// The picture containing this time, choosing the first sequence on a timestamp tie.
    pub fn at_time(&self, wall: i64) -> Result<Option<Position>> {
        if !(self.start..self.end).contains(&wall) {
            return Ok(None);
        }
        Ok(self.bound(self.covering(wall)?))
    }
    pub(super) fn covering(&self, wall: i64) -> Result<Option<Located>> {
        let next = self.find(
            Position {
                wall_us: wall,
                sequence: 0,
            },
            true,
            true,
            false,
        )?;
        if next.as_ref().is_some_and(|p| p.frame.pos.wall_us == wall) {
            return Ok(next);
        }
        let Some(prev) = self.find(
            Position {
                wall_us: wall,
                sequence: u64::MAX,
            },
            false,
            true,
            false,
        )?
        else {
            return Ok(None);
        };
        if prev.frame.end() > wall {
            return Ok(Some(prev));
        }
        // The host timeline slews relative to the nominal camera duration. If the
        // next compatible sample starts just after that duration, the held picture
        // covers the intervening microseconds, as in the coverage view.
        if let Some(next) = next
            && next.frame.pos.wall_us <= prev.frame.end().saturating_add(playback::CONTIGUITY_US)
            && (prev.segment == next.segment
                || (!self.reset(next.segment) && self.same_format(prev.segment, next.segment)?))
        {
            return Ok(Some(prev));
        }
        Ok(None)
    }
    /// Nearest playable picture for a seek. The flag is true when the target falls in
    /// a gap; ties between edge timestamps prefer the earlier timestamp.
    pub fn seek(&self, wall: i64) -> Result<Option<(Position, bool)>> {
        if !(self.start..self.end).contains(&wall) {
            return Ok(None);
        }
        if let Some(p) = self.covering(wall)? {
            let pos = if p.frame.pos.wall_us < self.start {
                self.at_or_after(self.start)?
            } else {
                Some(p.frame.pos)
            };
            return Ok(pos.map(|pos| (pos, false)));
        }
        let previous = self.bound(self.find(
            Position {
                wall_us: wall,
                sequence: u64::MAX,
            },
            false,
            true,
            false,
        )?);
        let next = self.at_or_after(wall)?;
        Ok([previous, next]
            .into_iter()
            .flatten()
            .min_by_key(|p| (p.wall_us.abs_diff(wall), *p))
            .map(|p| (p, true)))
    }
    /// Adjacent picture in presentation order. This can cross a coverage gap.
    pub fn step(&self, from: Position, forward: bool) -> Result<Option<Position>> {
        self.in_range(from)?;
        self.exact(from)?;
        Ok(self.bound(self.find(from, forward, false, false)?))
    }
    /// The nearest picture strictly before or after a position, which need not be in this binding: for stepping
    /// across bindings of the same stream held at different locations. Unlike `step` it can cross a coverage gap
    /// from a position this binding does not hold.
    pub fn directional(&self, from: Position, forward: bool) -> Result<Option<Position>> {
        self.in_range(from)?;
        Ok(self.bound(self.find(from, forward, false, false)?))
    }
    /// A key in the requested direction, optionally including the supplied position.
    pub fn directional_key(
        &self,
        from: Position,
        forward: bool,
        inclusive: bool,
    ) -> Result<Option<Position>> {
        self.in_range(from)?;
        Ok(self.bound(self.find(from, forward, inclusive, true)?))
    }
    /// Distance to the independent key. Reads SQLite metadata without reading a picture.
    pub fn dependencies(&self, pos: Position) -> Result<DecodeCost> {
        if !(self.start..self.end).contains(&pos.wall_us) {
            return Err(Error::RangeEnd);
        }
        let target = self.exact(pos)?;
        let key = self
            .find_in(target.segment, pos, false, true, true)?
            .ok_or(Error::RangeGap)?;
        let before = key
            .byte_end
            .checked_sub(u64::from(key.sample.size))
            .ok_or(Error::State("invalid key byte count"))?;
        Ok(DecodeCost {
            key: key.pos,
            pictures: pos
                .sequence
                .checked_sub(key.pos.sequence)
                .and_then(|n| n.checked_add(1))
                .ok_or(Error::State("invalid recording sequence"))?,
            bytes: target
                .frame
                .byte_end
                .checked_sub(before)
                .ok_or(Error::State("invalid byte count"))?,
            span_us: pos.wall_us.abs_diff(key.pos.wall_us),
        })
    }
    /// Step and include every crossed coverage hole, in traversal order.
    pub fn step_with_gaps(&self, from: Position, forward: bool) -> Result<Option<Travel>> {
        self.travel(from, self.step(from, forward)?)
    }
    /// Navigate to a directional key and include the holes it crosses.
    pub fn directional_key_with_gaps(
        &self,
        from: Position,
        forward: bool,
        inclusive: bool,
    ) -> Result<Option<Travel>> {
        self.travel(from, self.directional_key(from, forward, inclusive)?)
    }
    fn travel(&self, from: Position, target: Option<Position>) -> Result<Option<Travel>> {
        target
            .map(|position| {
                Ok(Travel {
                    position,
                    gaps: self.gaps_between(from.wall_us, position.wall_us)?,
                })
            })
            .transpose()
    }
    fn retained(&self, i: usize) -> Result<bool> {
        match self
            .reader
            .cfg
            .open_segment(&self.segments[i].path, false)
            .map_err(media_error)
        {
            Ok(_) => Ok(true),
            Err(Error::Pruned) => Ok(false),
            Err(error) => Err(error),
        }
    }
    fn retained_neighbor(
        &self,
        pos: Position,
        forward: bool,
        key: bool,
    ) -> Result<Option<Located>> {
        let Some(mut loc) = self.find(pos, forward, true, key)? else {
            return Ok(None);
        };
        let mut i = loc.segment;
        loop {
            if self.retained(loc.segment)? {
                return Ok(Some(loc));
            }
            loop {
                let next = if forward {
                    i.checked_add(1)
                } else {
                    i.checked_sub(1)
                };
                let Some(j) = next.filter(|n| *n < self.segments.len()) else {
                    return Ok(None);
                };
                i = j;
                if let Some(frame) = self.find_in(i, pos, forward, true, key)? {
                    loc = Located { segment: i, frame };
                    break;
                }
            }
        }
    }
    /// Closest independent key in the selected playable run and bound, earlier key on ties.
    pub fn nearest_key(&self, wall: i64) -> Result<Option<Position>> {
        if !(self.start..self.end).contains(&wall) {
            return Ok(None);
        }
        let lo = Position {
            wall_us: wall,
            sequence: 0,
        };
        let hi = Position {
            wall_us: wall,
            sequence: u64::MAX,
        };
        let left = self.retained_neighbor(hi, false, false)?;
        let right = self.retained_neighbor(lo, true, false)?;
        let Some(target) = [left, right]
            .into_iter()
            .flatten()
            .filter(|p| p.frame.pos.wall_us >= self.start && p.frame.pos.wall_us < self.end)
            .min_by_key(|p| {
                (
                    if p.frame.pos.wall_us <= wall && p.frame.end() > wall {
                        0
                    } else {
                        p.frame.pos.wall_us.abs_diff(wall)
                    },
                    p.frame.pos,
                )
            })
        else {
            return Ok(None);
        };
        let left = self.retained_neighbor(hi, false, true)?;
        let right = self.retained_neighbor(lo, true, true)?;
        let mut best = None;

        for candidate in [left, right].into_iter().flatten() {
            let pos = candidate.frame.pos;
            if !(self.start..self.end).contains(&pos.wall_us) {
                continue;
            }
            let (a, b) = (
                target.segment.min(candidate.segment),
                target.segment.max(candidate.segment),
            );
            // Segments begin on keys, so normally only one adjacent boundary is involved.
            let mut compatible = true;
            for i in a + 1..=b {
                if self.reset(i)
                    || self.segments[i].wall
                        > self.segments[i - 1]
                            .end
                            .saturating_add(playback::CONTIGUITY_US)
                    || !self.retained(i)?
                    || !self.retained(i - 1)?
                    || !self.same_format(i, i - 1)?
                {
                    compatible = false;
                    break;
                }
            }
            if compatible
                && best.is_none_or(|old: Position| {
                    (pos.wall_us.abs_diff(wall), pos) < (old.wall_us.abs_diff(wall), old)
                })
            {
                best = Some(pos);
            }
        }
        Ok(best)
    }
}
