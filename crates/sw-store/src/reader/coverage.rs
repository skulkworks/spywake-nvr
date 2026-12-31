//! Stream indexed segment metadata, merging the bounded writer tail before pagination.
use super::*;
use std::path::Path;

/// A page of maximal playable intervals in wall-clock microseconds.
pub struct CoveragePage {
    /// Disjoint half-open intervals, ordered by start.
    pub intervals: Vec<(i64, i64)>,
    /// Pass this inclusive start to the next page. None means the range was exhausted.
    pub resume_us: Option<i64>,
}

#[derive(Clone, Copy)]
struct Span {
    start: i64,
    end: i64,
    format: Option<i64>,
    reset: bool,
}
fn reset(path: &Path) -> bool {
    path.file_stem()
        .and_then(|p| p.to_str())
        .is_some_and(|s| s.split('~').any(|part| part == "r"))
}

struct Page {
    start: i64,
    end: i64,
    limit: usize,
    prior: Option<Span>,
    out: CoveragePage,
}
impl Page {
    fn new(start: i64, end: i64, limit: usize) -> Self {
        Self {
            start,
            end,
            limit,
            prior: None,
            out: CoveragePage {
                intervals: vec![],
                resume_us: None,
            },
        }
    }
    fn add(&mut self, mut s: Span) -> bool {
        s.start = s.start.max(self.start);
        s.end = s.end.min(self.end);
        if s.start >= s.end {
            return true;
        }
        if let Some(mut prev) = self.prior.take() {
            if !s.reset
                && s.format.is_some()
                && s.format == prev.format
                && s.start <= prev.end.saturating_add(playback::CONTIGUITY_US)
            {
                prev.end = prev.end.max(s.end);
                self.prior = Some(prev);
                return true;
            }
            let end = prev.end.min(s.start);
            if prev.start < end {
                self.out.intervals.push((prev.start, end));
                if self.out.intervals.len() == self.limit {
                    self.out.resume_us = Some(s.start);
                    return false;
                }
            }
        }
        self.prior = Some(s);
        true
    }
    fn finish(mut self) -> CoveragePage {
        if let Some(p) = self.prior {
            self.out.intervals.push((p.start, p.end));
        }
        self.out
    }
}
impl ArchiveReader {
    /// Page through a half-open range without opening media. A legacy segment with
    /// an unknown format stays separate until the background header scan identifies it.
    pub fn coverage_page(
        &self,
        key: &StreamKey,
        start: i64,
        end: i64,
        limit: usize,
        resume_us: Option<i64>,
    ) -> Result<CoveragePage> {
        ensure!(
            start < end && limit > 0,
            "invalid coverage interval or limit"
        );
        let start = resume_us.unwrap_or(start).max(start);
        let mut page = Page::new(start, end, limit);
        if start >= end {
            return Ok(page.finish());
        }
        let stream = key.to_string();
        let mut db = index::reader(&self.cfg.index)?;
        let tx = db.transaction()?;
        let mut recent = BTreeMap::new();
        {
            let core = self.lock_core()?;
            tx.query_row("SELECT id FROM recovery", [], |_| Ok(()))?;
            if let Some(tails) = core.as_ref().and_then(|core| core.recent.get(&stream)) {
                for ((wall, path), tail) in tails {
                    let last = tail
                        .written
                        .last()
                        .into_iter()
                        .chain(tail.pending.last())
                        .map(|f| f.end())
                        .max();
                    if let Some(last) = last
                        && *wall < end
                        && last > start
                    {
                        recent.insert(
                            (*wall, path.strip_prefix(&self.cfg.root)?.to_owned()),
                            (last, tail.format_id),
                        );
                    }
                }
            }
        }
        let mut tail = recent.into_iter().peekable();
        let mut stmt=tx.prepare("SELECT wall,path,end_us,format_id FROM segments WHERE stream=?1 AND wall<?3
            AND wall>=coalesce((SELECT wall FROM segments WHERE stream=?1 AND wall<?2 AND +end_us IS NOT NULL ORDER BY wall DESC LIMIT 1),
                -9223372036854775808)
            AND end_us>?2 ORDER BY wall,path")?;
        let mut rows = stmt.query(params![stream, start, end])?;
        let mut next = rows.next()?;
        loop {
            let db_key = next
                .map(|r| -> rusqlite::Result<_> {
                    Ok((r.get::<_, i64>(0)?, PathBuf::from(r.get::<_, String>(1)?)))
                })
                .transpose()?;
            let span = if tail
                .peek()
                .is_some_and(|(k, _)| db_key.as_ref().is_none_or(|d| k < d))
            {
                let ((start, path), (end, format)) =
                    tail.next().ok_or(Error::State("missing tail"))?;
                Span {
                    start,
                    end,
                    format,
                    reset: reset(&path),
                }
            } else if let (Some((start, path)), Some(row)) = (db_key, next) {
                let mut end = row.get(2)?;
                let mut format = row.get(3)?;
                if tail
                    .peek()
                    .is_some_and(|(k, _)| k.0 == start && k.1 == path)
                    && let Some((_, (last, id))) = tail.next()
                {
                    end = last.max(end);
                    format = id.or(format);
                }
                next = rows.next()?;
                Span {
                    start,
                    end,
                    format,
                    reset: reset(&path),
                }
            } else {
                break;
            };
            if !page.add(span) {
                break;
            }
        }
        Ok(page.finish())
    }
}
/// Where a binding's coverage fold stands after its first `at` segments: `kept` intervals closed and `prior` still open.
#[derive(Clone, Copy, Default)]
pub(super) struct Checkpoint {
    pub(super) at: usize,
    kept: usize,
    prior: Option<Span>,
}
impl RecordingRange {
    fn span(s: &Segment) -> Span {
        Span {
            start: s.wall,
            end: s.end,
            format: s.format_id,
            reset: reset(&s.path),
        }
    }
    /// Return maximal playable intervals using only the captured index metadata.
    pub fn coverage(&self) -> Result<Vec<(i64, i64)>> {
        let mut page = Page::new(self.start, self.end, usize::MAX);
        for s in &self.segments {
            page.add(Self::span(s));
        }
        Ok(page.finish().intervals)
    }
    /// The same as `coverage`, for a binding that follows recording: it also keeps the place from which its extensions
    /// fold coverage again.
    pub fn track_coverage(&mut self) -> Result<Vec<(i64, i64)>> {
        Ok(self.refold(Checkpoint::default()).1)
    }
    /// Fold coverage again from `base`, keep the checkpoint for the next extension, and return the number of intervals
    /// before `base` and those from it on.
    pub(super) fn refold(&mut self, mut base: Checkpoint) -> (usize, Vec<(i64, i64)>) {
        // The checkpoint goes at the newest segment with an end before the newest segment's wall, where the next
        // extension usually starts reading again. Nothing here relies on that: an extension can also change an earlier
        // segment (`capture` may read further back), and `RecordingRange::extend` then folds again from the start
        // instead of from the checkpoint, since it passes the checkpoint only when every segment it changed is at or
        // after it.
        let newest = self.segments.last().map_or(i64::MIN, |s| s.wall);
        let stable = self
            .segments
            .iter()
            .rposition(|s| s.wall < newest && s.end > s.wall)
            .map_or(0, |i| {
                let wall = self.segments[i].wall;
                self.segments.partition_point(|s| s.wall < wall)
            });
        if stable < base.at {
            base = Checkpoint::default();
        }
        let mut page = Page::new(self.start, self.end, usize::MAX);
        page.prior = base.prior;
        let mut mark = None;
        for (i, s) in self.segments.iter().enumerate().skip(base.at) {
            if i == stable {
                mark = Some(Checkpoint {
                    at: i,
                    kept: base.kept + page.out.intervals.len(),
                    prior: page.prior,
                });
            }
            page.add(Self::span(s));
        }
        self.cover = mark.unwrap_or(Checkpoint {
            at: self.segments.len(),
            kept: base.kept + page.out.intervals.len(),
            prior: page.prior,
        });
        (base.kept, page.finish().intervals)
    }
    /// Indexed chronological holes between wall positions. Results follow traversal order.
    /// Decoder resets and format changes without missing time are not gaps.
    pub fn gaps_between(&self, from: i64, to: i64) -> Result<Vec<(i64, i64)>> {
        if !(self.start..self.end).contains(&from) || !(self.start..self.end).contains(&to) {
            return Err(Error::RangeEnd);
        }
        let (a, b) = (from.min(to), from.max(to));
        let mut last = a;
        let mut gaps = Vec::new();
        let first = self
            .segments
            .partition_point(|s| s.wall < a)
            .saturating_sub(1);
        for s in &self.segments[first..] {
            if s.wall > b {
                break;
            }
            if s.wall > last.saturating_add(playback::CONTIGUITY_US) {
                gaps.push((last, s.wall));
            }
            last = last.max(s.end);
        }
        if b > last.saturating_add(playback::CONTIGUITY_US) {
            gaps.push((last, b));
        }
        if from > to {
            gaps.reverse();
        }
        Ok(gaps)
    }
}
