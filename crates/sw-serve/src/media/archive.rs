//! Finite archive bindings. Only blocking-pool operations touch a recording's index or media.
use super::picture;
use crate::footage::{Charge, Footage};
use std::{
    ops::Range,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use sw_api::{Direction, Lane, Playback as Action, PositionPrecision as Precision};
use sw_control::{Error, Result};
use sw_ingest::{Announcements, LiveItem, PacketBus};
use sw_media::{AccessUnit, StreamKey};
use sw_store::{
    ArchiveReader, Playback, PlaybackItem, Position, RecordingRange,
    sound::{SoundPiece, Sounds},
};
use tokio_util::sync::ReusableBoxFuture;
/// Longest wait for one index or media operation. A drive that stops answering closes the lane, not the socket.
pub(crate) const ARCHIVE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
pub(super) fn storage(e: sw_store::Error) -> Error {
    Error::Rule(match e {
        sw_store::Error::Pruned | sw_store::Error::RangeGap => "range_gap",
        sw_store::Error::RangeEnd => "range_end",
        _ => return Error::Unavailable,
    })
}
enum Cursor {
    Paused(RecordingRange),
    Playing(Playback),
}
impl Cursor {
    fn range(&self) -> &RecordingRange {
        match self {
            Self::Paused(r) => r,
            Self::Playing(p) => p.binding(),
        }
    }
    fn into_range(self) -> RecordingRange {
        match self {
            Self::Paused(r) => r,
            Self::Playing(p) => p.into_binding(),
        }
    }
    fn extend(&mut self) -> sw_store::Result<sw_store::Extension> {
        match self {
            Self::Paused(r) => r.extend(),
            Self::Playing(p) => p.extend(),
        }
    }
}
type Gaps = Vec<(i64, i64)>;
pub(super) struct Plan {
    pub pos: Position,
    /// The time of the key the lane's next epoch starts at (its first picture, the pre-roll's start).
    pub key_us: i64,
    pub precision: Precision,
    pub preroll: u64,
    pub gaps: Gaps,
    pub once: bool,
}
/// What a lane is to send of its sound before a picture.
#[derive(Debug)]
pub(super) enum Heard {
    /// The next block, with its bytes.
    Block(SoundPiece, axum::body::Bytes),
    /// Nothing was recorded from this time on, for a second of pictures or more.
    End(i64),
}
/// Where a play at normal speed stands in its recorded sound.
struct Hearing {
    /// The location it is read from.
    at: usize,
    sounds: Option<Sounds>,
    next: Option<SoundPiece>,
    /// The sound up to here has been gone through, as it was recorded at the picture `looked`.
    to: i64,
    looked: i64,
    /// Something was found in it.
    found: bool,
    /// The time of the last picture given. Sound from before it comes too late.
    passed: i64,
    /// The start of the last block given.
    given: i64,
    /// The end of the last block given.
    until: i64,
    /// The client knows that there is none at the moment.
    told: bool,
}
/// No sound for this long is worth telling.
const SILENCE_US: i64 = 1_000_000;
/// Sound is looked for this far ahead at a time, so that a week without any is never gone through for one picture.
const AHEAD_US: i64 = 60_000_000;
/// A lane that follows recording looks again after this much of pictures: sound is written a second or two after them.
const LOOK_AGAIN_US: i64 = 500_000;
impl Hearing {
    fn from(wall: i64) -> Self {
        Self {
            at: 0,
            sounds: None,
            next: None,
            to: i64::MIN,
            looked: i64::MIN,
            found: false,
            passed: wall.saturating_sub(1),
            given: i64::MIN,
            until: i64::MIN,
            told: false,
        }
    }
    /// The next block from `range` that isn't too late for the picture at `pts`. None while there is none for a second.
    fn peek(
        &mut self,
        range: &RecordingRange,
        end: i64,
        follow: bool,
        pts: i64,
    ) -> Option<&SoundPiece> {
        while self.next.is_none() {
            let sounds = self.sounds.as_mut();
            if let Some(piece) = sounds.and_then(|s| s.next_piece().ok().flatten()) {
                if piece.wall_us > self.passed.max(self.given) {
                    (self.next, self.found) = (Some(piece), true);
                }
                continue;
            }
            let further = self.to < end && pts.saturating_add(SILENCE_US) >= self.to;
            // At once where there was some until now, so that none of what came since is missed.
            let soon = if self.found { 1 } else { LOOK_AGAIN_US };
            let again = follow && pts.saturating_sub(self.looked) >= soon;
            if !further && !again {
                break;
            }
            let from = self.passed.max(self.given).saturating_add(1);
            let to = pts.saturating_add(AHEAD_US).min(end);
            (self.to, self.looked, self.found) = (to, pts, false);
            let turned = match &mut self.sounds {
                Some(sounds) => sounds.turn_to(range, from, to, follow),
                None => if follow {
                    range.sounds_now(from, to)
                } else {
                    range.sounds(from, to)
                }
                .map(|sounds| self.sounds = Some(sounds)),
            };
            // Sound that can't be read is silence, never a reason to stop the pictures.
            if let Err(e) = turned {
                eprintln!("recorded sound left out: {e}");
                self.sounds = None;
            }
        }
        self.next.as_ref()
    }
    /// What goes out before the picture at `pts`.
    fn before(
        &mut self,
        (at, range): (usize, &RecordingRange),
        end: i64,
        follow: bool,
        pts: i64,
    ) -> Vec<Heard> {
        // Going on at another location starts from a key again: pictures that are only there to decode.
        if pts <= self.passed {
            return vec![];
        }
        if self.at != at {
            (self.at, self.sounds, self.next) = (at, None, None);
            (self.to, self.looked) = (i64::MIN, i64::MIN);
        }
        let mut heard = vec![];
        let next = loop {
            match self.peek(range, end, follow, pts) {
                Some(piece) if piece.wall_us <= pts => {}
                next => break next.map(|p| p.wall_us),
            }
            let (Some(piece), Some(sounds)) = (self.next.take(), &mut self.sounds) else {
                break None;
            };
            self.given = piece.wall_us;
            if let Ok(Some(data)) = sounds.read(&piece) {
                self.until = piece.wall_us + i64::from(piece.duration_us);
                self.told = false;
                heard.push(Heard::Block(piece, data));
            }
        };
        if !self.told
            && pts >= self.until
            && next.is_none_or(|next| next >= pts.saturating_add(SILENCE_US))
        {
            self.told = true;
            heard.push(Heard::End(if self.until == i64::MIN {
                pts
            } else {
                self.until
            }));
        }
        self.passed = pts;
        heard
    }
}
struct Catalog {
    /// The sound of the play that runs, when the lane asked for it and it runs at normal speed.
    hearing: Option<Hearing>,
    /// Where the play that runs was asked to start. Pictures before it are only there to decode.
    played_from: i64,
    cursors: Vec<Option<Cursor>>,
    interval: Range<i64>,
    coverage: Vec<(i64, i64)>,
    active: usize,
    reset: bool,
    keys: bool,
    next_key: Option<Position>,
    last: Option<Position>,
    /// A cursor was given up and could not be replaced: the lane can no longer play.
    lost: bool,
    /// The binding follows recording: it takes in what is recorded after it opened.
    follow: bool,
    /// Each location's coverage, as `coverage` merges it; an extension replaces only the end that changed.
    spans: Vec<Vec<(i64, i64)>>,
    /// This read already took in new recording: a following binding extends at most once per read.
    fresh: bool,
    /// A picture known, since the last extension, to have nothing recorded after it.
    edge: Option<Position>,
    /// The server's time when the binding last took in new recording (bound or extended); `i64::MIN` until then.
    looked: i64,
    /// How many times the binding was extended, for tests.
    #[cfg(test)]
    extends: usize,
}
/// Holes this short are not gaps: playback runs straight across them. It matches `sw-store`'s own threshold.
const CONTIGUITY_US: i64 = 2000;

/// Join playable intervals, running straight across holes no longer than `CONTIGUITY_US`.
fn merge(mut spans: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    spans.sort_unstable();
    let mut coverage: Vec<(i64, i64)> = vec![];
    for (a, b) in spans {
        if let Some(last) = coverage.last_mut()
            && last.1.saturating_add(CONTIGUITY_US) >= a
        {
            last.1 = last.1.max(b);
        } else {
            coverage.push((a, b));
        }
    }
    coverage
}

impl Catalog {
    #[cfg(test)]
    fn open(readers: Vec<ArchiveReader>, key: StreamKey, interval: Range<i64>) -> Result<Self> {
        Self::bind(readers, key, interval, false)
    }
    /// Bind every readable location. A following binding keeps a location with nothing in the interval yet, since
    /// recording may reach it.
    fn bind(
        readers: Vec<ArchiveReader>,
        key: StreamKey,
        interval: Range<i64>,
        follow: bool,
    ) -> Result<Self> {
        let mut spans = vec![];
        let mut cursors = vec![];
        let mut each = vec![];
        let mut unreadable = 0;
        // A location that cannot be read is logged and skipped; the others still play.
        for reader in readers {
            let bound = reader
                .bind(&key, interval.start, interval.end)
                .and_then(|mut r| Ok((r.track_coverage()?, r)));
            let (coverage, r) = match bound {
                Ok(v) => v,
                Err(error) => {
                    eprintln!(
                        "recorded playback skips a storage location that cannot be read: {error}"
                    );
                    unreadable += 1;
                    continue;
                }
            };
            if coverage.is_empty() && !follow {
                continue;
            }
            spans.extend_from_slice(&coverage);
            each.push(coverage);
            cursors.push(Some(Cursor::Paused(r)));
        }
        if cursors.is_empty() && unreadable > 0 {
            return Err(Error::Unavailable);
        }
        Ok(Self {
            hearing: None,
            played_from: i64::MIN,
            cursors,
            interval,
            coverage: merge(spans),
            active: 0,
            reset: true,
            keys: false,
            next_key: None,
            last: None,
            lost: false,
            follow,
            spans: each,
            fresh: false,
            edge: None,
            looked: i64::MIN,
            #[cfg(test)]
            extends: 0,
        })
    }
    /// Take in what every location recorded since the binding was captured. Returns whether anything was added.
    /// Coverage is merged again only from the earliest interval that changed.
    fn extend(&mut self) -> Result<bool> {
        self.edge = None;
        self.looked = sw_control::now_us()?;
        #[cfg(test)]
        {
            self.extends += 1;
        }
        let mut grew = false;
        let mut from: Option<i64> = None;
        for (i, cursor) in self.cursors.iter_mut().enumerate() {
            let Some(cursor) = cursor else { continue };
            let extension = cursor.extend().map_err(storage)?;
            grew |= extension.grew;
            if let (Some((kept, tail)), Some(spans)) = (extension.coverage, self.spans.get_mut(i)) {
                let changed = spans
                    .get(kept)
                    .into_iter()
                    .chain(tail.first())
                    .map(|s| s.0)
                    .min();
                spans.truncate(kept);
                spans.extend(tail);
                from = changed.map_or(from, |c| Some(from.map_or(c, |f| f.min(c))));
            }
        }
        if let Some(t) = from {
            // Merged intervals that end more than the contiguity threshold before the change stay as they are; every
            // location's intervals from the first one that does not are merged again.
            let m = self
                .coverage
                .partition_point(|c| c.1.saturating_add(CONTIGUITY_US) < t);
            let s0 = self.coverage.get(m).map_or(t, |c| c.0.min(t));
            let mut spans = vec![];
            for location in &self.spans {
                let first = location.partition_point(|s| s.1.saturating_add(CONTIGUITY_US) < s0);
                spans.extend_from_slice(&location[first..]);
            }
            self.coverage.truncate(m);
            self.coverage.extend(merge(spans));
        }
        Ok(grew)
    }
    /// For a following binding: take in new recording, at most once per read, and once more if the binding's end has
    /// passed since it last looked, so whatever was recorded before the end is in it before the lane is ended. Returns
    /// whether it looked.
    fn refresh(&mut self) -> Result<bool> {
        if !self.follow {
            return Ok(false);
        }
        if self.fresh {
            let end = self.interval.end;
            if self.looked >= end || sw_control::now_us()? < end {
                return Ok(false);
            }
        }
        self.fresh = true;
        self.extend()?;
        Ok(true)
    }
    /// Whether the active cursor plays on with a picture it already knows of.
    fn ahead(&self) -> bool {
        !self.keys
            && matches!(self.cursors.get(self.active), Some(Some(Cursor::Playing(p))) if !p.at_end())
    }
    /// For a following binding: whether `pos` is the newest picture recorded, after taking in anything newer once in
    /// this read. A picture found to be the newest is remembered until the next extension, so it is looked up once.
    fn newest(&mut self, pos: Position) -> Result<bool> {
        if self.ahead() {
            return Ok(false);
        }
        if self.edge == Some(pos) {
            return Ok(true);
        }
        if self.refresh()? && self.ahead() {
            return Ok(false);
        }
        // With no other location, the active cursor at its end has nothing after `pos`.
        let alone = !self.keys
            && self
                .cursors
                .iter()
                .enumerate()
                .all(|(i, c)| i == self.active || c.is_none());
        let newest = alone || self.directional(pos, true, false, false)?.is_none();
        if newest {
            self.edge = Some(pos);
        }
        Ok(newest)
    }
    fn ranges(&self) -> impl Iterator<Item = (usize, &RecordingRange)> {
        self.cursors
            .iter()
            .enumerate()
            .filter_map(|(i, c)| Some((i, c.as_ref()?.range())))
    }
    fn gaps(&self, from: i64, to: i64) -> Gaps {
        let (a, b) = (from.min(to), from.max(to));
        let mut left = self.interval.start;
        let mut gaps = Vec::new();
        for &(start, end) in &self.coverage {
            if left.saturating_add(CONTIGUITY_US) < start && a < start && b >= left {
                gaps.push((left, start));
            }
            left = end;
            if left > b {
                break;
            }
        }
        if self.coverage.last().is_some_and(|v| v.1 == left)
            && left.saturating_add(CONTIGUITY_US) < self.interval.end
            && b >= left
        {
            gaps.push((left, self.interval.end));
        }
        if from > to {
            gaps.reverse();
        }
        gaps
    }
    fn exact(&self, pos: Position) -> Result<usize> {
        for (i, r) in self.ranges() {
            match r.dependencies(pos) {
                Ok(_) => return Ok(i),
                Err(sw_store::Error::Pruned | sw_store::Error::RangeGap) => {}
                Err(e) => return Err(storage(e)),
            }
        }
        Err(Error::Rule("range_gap"))
    }
    /// The nearest picture (or key) of the binding strictly after or before `from` (or at it, when `inclusive`).
    ///
    /// `from` may be a decode prerequisite that precedes the binding's start (an exact play's preroll). Nothing of the
    /// binding comes before it, and forward the answer is the binding's first picture or key, which the store's
    /// range-checked lookups would refuse to give from there: so that case is answered from the start instead.
    fn directional(
        &self,
        from: Position,
        forward: bool,
        inclusive: bool,
        key: bool,
    ) -> Result<Option<(Position, usize)>> {
        let before_start = from.wall_us < self.interval.start;
        if before_start && !forward {
            return Ok(None);
        }
        let start = Position {
            wall_us: self.interval.start,
            sequence: 0,
        };
        let mut found = Vec::new();
        for (i, r) in self.ranges() {
            // `from` may be held by another location: each location answers with its nearest picture in that
            // direction, and the nearest of those wins.
            let pos = if before_start && key {
                r.directional_key(start, true, true).map_err(storage)?
            } else if before_start {
                r.at_or_after(start.wall_us).map_err(storage)?
            } else if key {
                r.directional_key(from, forward, inclusive)
                    .map_err(storage)?
            } else {
                r.directional(from, forward).map_err(storage)?
            };
            if let Some(p) = pos {
                found.push((p, i));
            }
        }
        Ok(if forward {
            found.into_iter().min()
        } else {
            found.into_iter().max()
        })
    }
    /// Move the lane to a new position. A rejected change leaves the lane exactly as it was: the target is checked
    /// against the binding before the current cursor is given up. If footage is pruned in the moment between that
    /// check and the new cursor, the binding is gone and the lane is marked lost, to be closed with range_gap.
    fn change(&mut self, i: usize, pos: Position, keys: bool) -> Result<()> {
        let slot = self.cursors.get_mut(i).ok_or(Error::Unavailable)?;
        slot.as_ref()
            .ok_or(Error::Unavailable)?
            .range()
            .dependencies(pos)
            .map_err(storage)?;
        let range = slot.take().ok_or(Error::Unavailable)?.into_range();
        *slot = Some(if keys {
            Cursor::Paused(range)
        } else {
            match range.playback(pos) {
                Ok(p) => Cursor::Playing(p),
                Err(e) => {
                    self.lost = true;
                    return Err(storage(e));
                }
            }
        });
        self.active = i;
        self.keys = keys;
        self.next_key = keys.then_some(pos);
        self.reset = true;
        self.last = None;
        Ok(())
    }
    fn position(&mut self, lane: &Lane, action: &Action) -> Result<Plan> {
        // A following binding first takes in what was recorded since, so the command sees what a binding opened now
        // would.
        if self.follow {
            self.extend()?;
        }
        let (at, from) = match action {
            Action::Play { at_us, .. } | Action::Seek { at_us } | Action::Scrub { at_us } => {
                (i64::from(*at_us), None)
            }
            Action::Step {
                from_us,
                sequence,
                direction,
            } => (
                i64::from(*from_us),
                Some((
                    Position {
                        wall_us: (*from_us).into(),
                        sequence: (*sequence).into(),
                    },
                    matches!(direction, Direction::Forward),
                )),
            ),
            _ => return Err(Error::Rule("invalid_value")),
        };
        if !self.interval.contains(&at) {
            return Err(Error::Rule("range_end"));
        }
        if self.cursors.is_empty() {
            return Err(Error::Rule("range_gap"));
        }
        let keys = matches!(
            action,
            Action::Play {
                rate_quarters: 17..,
                ..
            }
        );
        let exact_start = matches!(
            action,
            Action::Play {
                exact_start: true,
                ..
            }
        );
        let scrub = matches!(action, Action::Scrub { .. });
        let mut once = !matches!(action, Action::Play { .. });
        let mut precision = Precision::Exact;
        let mut gaps = vec![];
        let (mut pos, mut i) = if let Some((from, forward)) = from {
            self.exact(from)?;
            let dest = self
                .directional(from, forward, false, false)?
                .ok_or(Error::Rule("range_end"))?;
            gaps = self.gaps(at, dest.0.wall_us);
            dest
        } else if let Action::Play { sequence, .. } = action {
            let dest = if let Some(sequence) = sequence {
                let p = Position {
                    wall_us: at,
                    sequence: (*sequence).into(),
                };
                (p, self.exact(p)?)
            } else if keys {
                precision = Precision::NearestKey;
                self.directional(
                    Position {
                        wall_us: at,
                        sequence: 0,
                    },
                    true,
                    true,
                    true,
                )?
                .ok_or(Error::Rule("range_end"))?
            } else {
                let mut choices = Vec::new();
                for (i, r) in self.ranges() {
                    if let Some(p) = r.at_or_after(at).map_err(storage)? {
                        choices.push((p, i));
                    }
                }
                choices.into_iter().min().ok_or(Error::Rule("range_end"))?
            };
            gaps = self.gaps(at, dest.0.wall_us);
            dest
        } else {
            let mut choices = Vec::new();
            for (i, r) in self.ranges() {
                if let Some((p, gap)) = r.seek(at).map_err(storage)? {
                    choices.push((gap, p.wall_us.abs_diff(at), p, i));
                }
            }
            let (gap, _, mut p, i) = choices.into_iter().min().ok_or(Error::Rule("range_gap"))?;
            if gap {
                precision = Precision::GapEdge;
                gaps = self.gaps(at, p.wall_us);
            } else if scrub {
                precision = Precision::NearestKey;
                p = self
                    .range(i)?
                    .nearest_key(at)
                    .map_err(storage)?
                    .ok_or(Error::Rule("range_gap"))?;
            }
            (p, i)
        };
        let mut cost = self.range(i)?.dependencies(pos).map_err(storage)?;
        if !exact_start && !cost.interactive() {
            (pos, i) = if let Some((mut origin, forward)) = from {
                origin.sequence = if forward { u64::MAX } else { 0 };
                let dest = self
                    .directional(origin, forward, false, true)?
                    .ok_or(Error::Rule("range_end"))?;
                gaps = self.gaps(at, dest.0.wall_us);
                dest
            } else {
                (
                    self.range(i)?
                        .nearest_key(pos.wall_us)
                        .map_err(storage)?
                        .ok_or(Error::Rule("range_gap"))?,
                    i,
                )
            };
            cost = self.range(i)?.dependencies(pos).map_err(storage)?;
            precision = Precision::DecodeLimit;
            once = true;
        }
        if !picture::permitted(lane, &*self.range(i)?.parameters(pos).map_err(storage)?) {
            return Err(Error::Rule("unsupported_feature"));
        }
        self.change(i, pos, keys)?;
        self.hearing = None;
        self.played_from = pos.wall_us;
        Ok(Plan {
            pos,
            key_us: cost.key.wall_us,
            precision,
            preroll: cost.pictures.saturating_sub(1),
            gaps,
            once,
        })
    }
    /// Whether the play that runs is heard. Turned on in the middle of it (`anew`), it is heard from the next picture on.
    fn hear(&mut self, wanted: bool, anew: bool) {
        if !wanted || anew {
            self.hearing = None;
        }
        if wanted && self.hearing.is_none() {
            let next = self.last.map_or(i64::MIN, |p| p.wall_us.saturating_add(1));
            self.hearing = Some(Hearing::from(next.max(self.played_from)));
        }
    }
    /// The sound that goes out before the picture at `pts`.
    fn sounds_before(&mut self, pts: i64) -> Vec<Heard> {
        let range = (self.cursors.get(self.active))
            .and_then(Option::as_ref)
            .map(Cursor::range);
        match (&mut self.hearing, range) {
            (Some(hearing), Some(range)) if pts >= self.played_from => {
                let end = self.interval.end;
                hearing.before((self.active, range), end, self.follow, pts)
            }
            _ => vec![],
        }
    }
    fn range(&self, i: usize) -> Result<&RecordingRange> {
        self.cursors
            .get(i)
            .and_then(Option::as_ref)
            .map(Cursor::range)
            .ok_or(Error::Unavailable)
    }
    /// The next picture. `open`: the binding follows recording and its end has not passed, so the newest picture
    /// recorded is marked as the live edge.
    fn next(&mut self, open: bool) -> Result<Option<Delivery>> {
        if self.keys {
            let (p, i) = if let Some(pos) = self.next_key.take() {
                (pos, self.active)
            } else if let Some(last) = self.last {
                let mut dest = if self.edge == Some(last) {
                    None
                } else {
                    self.directional(last, true, false, true)?
                };
                // Whatever the extension found, look again: a new key need not move the newest end later.
                if dest.is_none() && self.refresh()? {
                    dest = self.directional(last, true, false, true)?;
                }
                let Some(dest) = dest else {
                    return Ok(None);
                };
                dest
            } else {
                return Ok(None);
            };
            let gaps = self
                .last
                .map(|last| self.gaps(last.wall_us, p.wall_us))
                .unwrap_or_default();
            let unit = self.range(i)?.read_key(p).map_err(storage)?;
            self.last = Some(p);
            self.active = i;
            let live_edge = open && self.newest(p)?;
            return Ok(Some(Delivery {
                sounds: vec![],
                ended: false,
                unit,
                reset: true,
                gaps,
                live_edge,
            }));
        }
        let mut gaps = vec![];
        loop {
            let Some(Cursor::Playing(cursor)) =
                self.cursors.get_mut(self.active).and_then(Option::as_mut)
            else {
                return Ok(None);
            };
            match cursor.next_item().map_err(storage)? {
                Some(PlaybackItem::Gap { start_us, end_us }) => {
                    gaps.push((start_us, end_us));
                    self.reset = true;
                }
                Some(PlaybackItem::Parameters(_)) => self.reset = true,
                Some(PlaybackItem::Picture(unit)) => {
                    let pos = Position {
                        wall_us: unit.wall_us,
                        sequence: unit.sequence,
                    };
                    self.last = Some(pos);
                    let live_edge = open && self.newest(pos)?;
                    return Ok(Some(Delivery {
                        sounds: self.sounds_before(pos.wall_us),
                        ended: false,
                        unit,
                        reset: std::mem::take(&mut self.reset),
                        gaps,
                        live_edge,
                    }));
                }
                None => {
                    let Some(last) = self.last else {
                        return Ok(None);
                    };
                    // A following binding first takes in what was recorded since; the cursor then continues.
                    if self.refresh()? {
                        continue;
                    }
                    if self.edge == Some(last) {
                        return Ok(None);
                    }
                    let Some((next, i)) = self.directional(last, true, false, false)? else {
                        return Ok(None);
                    };
                    if i == self.active {
                        return Ok(None);
                    }
                    gaps = self.gaps(last.wall_us, next.wall_us);
                    self.change(i, next, false)?;
                }
            }
        }
    }
}
pub(super) struct Delivery {
    /// The sound that goes out before it.
    pub sounds: Vec<Heard>,
    pub ended: bool,
    pub unit: AccessUnit,
    pub reset: bool,
    pub gaps: Gaps,
    /// A following binding's picture that was the newest recorded when read.
    pub live_edge: bool,
}
/// The pictures one hop to the footage threads read, and why it stopped.
pub(super) struct Batch {
    pub items: Vec<Delivery>,
    pub end: End,
    /// A following lane found nothing new and its stream is still recording.
    recording: bool,
}
pub(super) enum End {
    /// Credit, the one-shot target or the batch's size stopped it; the lane plays on.
    More,
    /// The interval has no picture after these.
    Ended,
    /// A following binding delivered the newest picture recorded so far: the lane waits for the next.
    Waiting,
    /// Reading failed after these pictures.
    Failed(Error),
}
/// A batch stops adding pictures once it holds this much, so a socket holds at most one moderate batch at a time. It
/// always takes at least one picture.
const BATCH_BYTES: usize = 2 * 1024 * 1024;
/// After a new picture is announced on the live bus but not yet found in the archive (the writer adds it on its own
/// thread), look again after these delays.
const LADDER: [std::time::Duration; 6] = [
    std::time::Duration::from_millis(1),
    std::time::Duration::from_millis(2),
    std::time::Duration::from_millis(4),
    std::time::Duration::from_millis(8),
    std::time::Duration::from_millis(16),
    std::time::Duration::from_millis(32),
];
/// A waiting following lane looks again at least this often: for recording that resumes on a new bus, for the end of
/// its interval, and to learn whether its stream still records.
const RECHECK: std::time::Duration = std::time::Duration::from_secs(1);
type Receive = ReusableBoxFuture<'static, (Option<LiveItem>, Announcements)>;
async fn receive(mut sub: Announcements) -> (Option<LiveItem>, Announcements) {
    (sub.next().await, sub)
}
/// How a following lane at the newest picture learns that the next one was recorded: the stream's live bus, which
/// live lanes use, and a timer. Held only while the lane stays at the edge, so the subscription never falls behind.
struct Wake {
    receive: Option<Receive>,
    sleep: Pin<Box<tokio::time::Sleep>>,
    /// Whether the lane is waiting now. A wake disarms it; the next read that finds nothing arms it again.
    armed: bool,
    /// How far down `LADDER` the lane is after a bus wake, if it is on it.
    attempt: Option<usize>,
}
pub(super) struct Archive {
    /// The bound footage while the lane plays, and after a seek, step or scrub delivered its picture, so the next
    /// positioning command needs no new binding. A Pause from the client lets it go, so an explicitly paused lane
    /// holds no file or database handle; the lane closing or its idle limit lets it go too. The next positioning
    /// command after a Pause binds the interval again.
    state: Arc<Mutex<Option<Catalog>>>,
    /// How many times this lane bound its interval, for tests.
    #[cfg(test)]
    opens: Arc<std::sync::atomic::AtomicUsize>,
    readers: Vec<ArchiveReader>,
    key: StreamKey,
    range: Range<i64>,
    footage: Footage,
    /// Memory charged for this binding, returned when the lane goes.
    pub charge: Charge,
    pub request: Option<sw_api::Uint>,
    pub credit: u16,
    pub target: Option<Position>,
    pub progress: tokio::time::Instant,
    pub scrub: bool,
    /// The running command plays key pictures only (a rate above 4×).
    pub key_only: bool,
    /// The running command plays at exactly 1×, the only speed with sound.
    normal_speed: bool,
    /// The lane's sound, while it asks for it and its caller may hear the camera.
    pub sound: Option<super::sound::RecordedSound>,
    /// It was turned on since the last read.
    heard_anew: bool,
    /// The number of its last record of sound, kept while it is off.
    sound_sequence: u64,
    pub pending: Option<(sw_api::Uint, Action)>,
    /// The binding follows recording.
    follow: bool,
    /// Present while a following lane is at the newest picture.
    wake: Option<Wake>,
    /// The newest picture sent, so a bus announcement of a picture already sent wakes nothing.
    sent: Option<Position>,
}
impl Archive {
    #[cfg(test)]
    pub async fn open(
        footage: Footage,
        charge: Charge,
        readers: Vec<ArchiveReader>,
        key: StreamKey,
        range: Range<i64>,
    ) -> Result<Self> {
        Self::bind(footage, charge, readers, key, range, false).await
    }
    pub async fn bind(
        footage: Footage,
        charge: Charge,
        readers: Vec<ArchiveReader>,
        key: StreamKey,
        range: Range<i64>,
        follow: bool,
    ) -> Result<Self> {
        let (r, k, i) = (readers.clone(), key.clone(), range.clone());
        let state = footage
            .run(ARCHIVE_WAIT, move || Catalog::bind(r, k, i, follow))
            .await?;
        Ok(Self {
            state: Arc::new(Mutex::new(Some(state))),
            #[cfg(test)]
            opens: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
            readers,
            key,
            range,
            footage,
            charge,
            request: None,
            credit: 0,
            target: None,
            progress: tokio::time::Instant::now(),
            scrub: false,
            key_only: false,
            normal_speed: false,
            sound: None,
            heard_anew: false,
            sound_sequence: 0,
            pending: None,
            follow,
            wake: None,
            sent: None,
        })
    }
    pub async fn position(
        &mut self,
        lane: Lane,
        request: sw_api::Uint,
        action: Action,
    ) -> Result<Plan> {
        let state = self.state.clone();
        let (readers, key, range) = (self.readers.clone(), self.key.clone(), self.range.clone());
        let follow = self.follow;
        let scrub = matches!(action, Action::Scrub { .. });
        let key_only = matches!(
            action,
            Action::Play {
                rate_quarters: 17..,
                ..
            }
        );
        let normal_speed = matches!(
            action,
            Action::Play {
                rate_quarters: 4,
                ..
            }
        );
        #[cfg(test)]
        let opens = self.opens.clone();
        let plan = self
            .footage
            .run(ARCHIVE_WAIT, move || {
                let mut catalog = state.lock().map_err(|_| Error::Unavailable)?;
                if catalog.is_none() {
                    *catalog = Some(Catalog::bind(readers, key, range, follow)?);
                    #[cfg(test)]
                    opens.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                catalog
                    .as_mut()
                    .ok_or(Error::Unavailable)?
                    .position(&lane, &action)
            })
            .await?;
        self.request = Some(request);
        self.target = plan.once.then_some(plan.pos);
        self.credit = u16::from(scrub);
        self.scrub = scrub;
        self.key_only = key_only;
        self.normal_speed = normal_speed && !plan.once;
        self.progress = tokio::time::Instant::now();
        self.wake = None;
        self.sent = None;
        Ok(plan)
    }
    /// Takes its sound up, or leaves it: the last word of it then, if it had any.
    pub fn listen(&mut self, on: bool) -> Option<sw_wire::Sound> {
        let left = self.sound.take();
        if let Some(left) = &left {
            self.sound_sequence = left.sequence();
        }
        if on {
            self.sound = Some(super::sound::RecordedSound::after(self.sound_sequence));
            self.heard_anew = true;
        }
        left.map(|left| left.end())
    }
    /// Read as many pictures as the lane's credit allows in one hop to the footage threads, stopping after a one-shot
    /// command's target, at the end of the interval, at a failure or at `BATCH_BYTES`.
    pub async fn read(&mut self) -> Batch {
        let state = self.state.clone();
        let (credit, target) = (usize::from(self.credit), self.target);
        let (follow, readers, key) = (self.follow, self.readers.clone(), self.key.clone());
        let hear = self.normal_speed && self.sound.is_some();
        let anew = std::mem::take(&mut self.heard_anew);
        // A following lane that has found nothing for a while asks whether its stream still records (the idle rule).
        let probe = follow && self.progress.elapsed() >= RECHECK;
        let result = self
            .footage
            .run(ARCHIVE_WAIT, move || {
                let mut guard = state.lock().map_err(|_| Error::Unavailable)?;
                let catalog = guard.as_mut().ok_or(Error::Unavailable)?;
                catalog.fresh = false;
                catalog.hear(hear, anew);
                let mut items: Vec<Delivery> = Vec::new();
                let mut bytes = 0;
                let end = loop {
                    if items.len() >= credit || bytes >= BATCH_BYTES {
                        break End::More;
                    }
                    // A following binding stays open until its end has passed by the server's clock.
                    let open = follow && sw_control::now_us()? < catalog.interval.end;
                    let mut item = match catalog.next(open) {
                        Ok(Some(item)) => item,
                        Ok(None) if open => break End::Waiting,
                        Ok(None) => break End::Ended,
                        Err(e) => break End::Failed(e),
                    };
                    let pos = Position {
                        wall_us: item.unit.wall_us,
                        sequence: item.unit.sequence,
                    };
                    // The picture that spends the last credit of an open-ended play says whether it is the last one. A
                    // following binding's last one is the newest before its end, once that end has passed.
                    if target.is_none() && items.len() + 1 == credit && !open {
                        // A following binding first takes in what was recorded before its end.
                        let next = catalog
                            .refresh()
                            .and_then(|_| catalog.directional(pos, true, false, catalog.keys));
                        match next {
                            Ok(next) => item.ended = next.is_none(),
                            Err(e) => {
                                items.push(item);
                                break End::Failed(e);
                            }
                        }
                    }
                    bytes += item.unit.data.len();
                    items.push(item);
                    if target == Some(pos) {
                        break End::More;
                    }
                };
                let recording = probe
                    && items.is_empty()
                    && matches!(end, End::Waiting)
                    && recording(&readers, &key);
                Ok::<_, Error>(Batch {
                    items,
                    end,
                    recording,
                })
            })
            .await;
        let batch = result.unwrap_or_else(|e| Batch {
            items: vec![],
            end: End::Failed(e),
            recording: false,
        });
        if batch.recording {
            self.progress = tokio::time::Instant::now();
        }
        if let Some(last) = batch.items.last() {
            self.sent = Some(Position {
                wall_us: last.unit.wall_us,
                sequence: last.unit.sequence,
            });
            self.credit = self
                .credit
                .saturating_sub(u16::try_from(batch.items.len()).unwrap_or(u16::MAX));
            self.progress = tokio::time::Instant::now();
            if self
                .target
                .is_some_and(|p| p.wall_us == last.unit.wall_us && p.sequence == last.unit.sequence)
            {
                self.finish_target();
            }
        }
        batch
    }
    /// After a read: a following lane at the newest picture waits, woken by `bus` or its timer; any other lane lets the
    /// wake go, so a subscription is never left unread.
    pub fn settle(&mut self, end: &End, delivered: bool, bus: impl FnOnce() -> Option<PacketBus>) {
        if !matches!(end, End::Waiting) {
            self.wake = None;
            return;
        }
        let wake = self.wake.get_or_insert_with(|| Wake {
            receive: None,
            sleep: Box::pin(tokio::time::sleep(RECHECK)),
            armed: false,
            attempt: None,
        });
        let mut subscribed = false;
        if wake.receive.is_none()
            && let Some(bus) = bus()
        {
            // Every later announcement, unfiltered: a picture, a lag, a discontinuity or a source reset wakes the lane.
            wake.receive = Some(ReusableBoxFuture::new(receive(bus.announcements())));
            subscribed = true;
        }
        wake.attempt = match wake.attempt {
            // A receiver made only now missed whatever was announced during the read: look again on the short ladder.
            _ if subscribed => Some(1),
            Some(n) if !delivered => Some(n + 1),
            _ => None,
        };
        let delay = wake
            .attempt
            .and_then(|n| LADDER.get(n - 1).copied())
            .unwrap_or(RECHECK);
        wake.sleep
            .as_mut()
            .reset(tokio::time::Instant::now() + delay);
        wake.armed = true;
    }
    /// Whether a following lane is waiting for its next picture.
    pub fn waiting(&self) -> bool {
        self.wake.as_ref().is_some_and(|w| w.armed)
    }
    /// Ready once a waiting lane should look again: a picture it has not sent was announced, or its timer ran out.
    pub fn poll_wake(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        let sent = self.sent;
        let Some(wake) = self.wake.as_mut().filter(|w| w.armed) else {
            return Poll::Pending;
        };
        while let Some(pending) = wake.receive.as_mut() {
            let Poll::Ready((item, sub)) = pending.poll(cx) else {
                break;
            };
            let Some(item) = item else {
                // The bus went away; the timer carries on until the next settle finds a new one.
                wake.receive = None;
                break;
            };
            pending.set(receive(sub));
            // Only times are compared: the bus and the archive number pictures independently. A picture at the same
            // time as the one sent may be new (a timestamp tie), so it wakes the lane; the cost is at most one read.
            if let LiveItem::Frame(u) = &item
                && sent.is_some_and(|s| u.wall_us < s.wall_us)
            {
                continue;
            }
            wake.armed = false;
            wake.attempt = Some(0);
            return Poll::Ready(());
        }
        if wake.sleep.as_mut().poll(cx).is_ready() {
            wake.armed = false;
            if wake.attempt.is_some_and(|n| n >= LADDER.len()) {
                wake.attempt = None;
            }
            return Poll::Ready(());
        }
        Poll::Pending
    }
    /// Whether the binding was lost to pruning during a change, so the lane must close with range_gap.
    /// Never waits: a footage job that timed out may still hold the catalog, and then the lane closes as unavailable.
    pub fn lost(&self) -> bool {
        self.state
            .try_lock()
            .is_ok_and(|c| c.as_ref().is_some_and(|c| c.lost))
    }
    /// A seek, step or scrub delivered its picture: the lane stops and keeps its binding.
    fn finish_target(&mut self) {
        self.credit = 0;
        self.target = None;
        self.request = None;
        self.scrub = false;
    }
    /// Pause the lane. Only pausing a running command restarts its idle time; pausing a paused lane changes nothing.
    /// The binding is let go without waiting for it: a footage job still running keeps its own reference until done.
    pub fn pause(&mut self) {
        if self.request.is_some() {
            self.progress = tokio::time::Instant::now();
        }
        self.credit = 0;
        self.target = None;
        self.request = None;
        self.scrub = false;
        self.state = Arc::new(Mutex::new(None));
        self.wake = None;
    }
}
/// Whether any location's writer is recording the stream now, judged against the clock pictures are stamped with.
fn recording(readers: &[ArchiveReader], key: &StreamKey) -> bool {
    let now = sw_ingest::wall_clock_us();
    readers.iter().any(|r| {
        r.footage(key, now)
            .ok()
            .flatten()
            .is_some_and(|f| f.recording_since_us.is_some())
    })
}

#[cfg(test)]
mod binding_tests {
    use super::*;
    use std::time::{Duration, Instant};
    use sw_media::StreamKind;

    /// A full 7-day binding over one-minute segments, the most a recorded lane may bind.
    #[test]
    fn a_seven_day_binding_over_one_minute_segments_opens_within_half_a_second() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("footage");
        std::fs::create_dir(&root).unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(&root).unwrap()),
            root,
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        archive.shutdown().unwrap();
        let minutes = 7 * 24 * 60;
        rusqlite::Connection::open(&index)
            .unwrap()
            .execute_batch(&format!(
                "INSERT INTO formats VALUES(1,x'01');
                 WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<{last})
                 INSERT INTO segments(stream,path,wall,rtp,end_us,format_id,clean)
                 SELECT 'gate/main',printf('gate/main/day/%d.mp4',i),i*60000000,0,(i+1)*60000000,1,1 FROM n;",
                last = minutes - 1
            ))
            .unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let week = i64::try_from(sw_api::PLAYBACK_MAX_DURATION_US).unwrap();
        let started = Instant::now();
        let catalog = Catalog::open(vec![archive.reader()], key, 0..week).unwrap();
        let took = started.elapsed();
        assert_eq!(catalog.coverage, [(0, week)]);
        assert_eq!(catalog.ranges().count(), 1);
        eprintln!("7-day binding over {minutes} segments opened in {took:?}");
        assert!(took < Duration::from_millis(500), "{took:?}");
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;
    use std::sync::Arc;
    use sw_media::{StreamKind, UnitSink};

    fn parameters() -> Arc<sw_media::Parameters> {
        let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        Arc::new(sw_media::Parameters {
            codec: sw_media::Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + len].to_vec().into(),
        })
    }

    /// Record `pictures` (time from `base`, sequence) for the gate's main stream in a new archive under `dir`.
    fn record(dir: &std::path::Path, base: i64, pictures: &[(i64, u64)]) -> sw_store::Archive {
        let root = dir.join("footage");
        std::fs::create_dir(&root).unwrap();
        let mut archive = sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(&root).unwrap()),
            root,
            index: dir.join("index.db"),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let params = parameters();
        let w = archive.writer(&key, false).unwrap();
        for (i, &(at, sequence)) in pictures.iter().enumerate() {
            // A gap starts a new run, with a key.
            let gap = i > 0 && pictures[i - 1].0 + 1_000_000 < at;
            if gap {
                w.discontinuity().unwrap();
            }
            let mut data = 3u32.to_be_bytes().to_vec();
            data.extend([0x65, 1, 1]);
            w.push(sw_media::AccessUnit {
                parameters: params.clone(),
                key: i == 0 || gap,
                wall_us: base + at,
                arrival_us: base + at,
                sequence,
                camera_tick: at * 9 / 100,
                nominal_ticks: 4500,
                data: data.into(),
            })
            .unwrap();
        }
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
        archive
    }

    /// Location 1 holds runs at 0 s and 21 s, location 2 a short run at 20 s. A backward step from location 2's first
    /// picture lands on location 1's first run, though location 1's nearest picture by time is later.
    #[test]
    fn a_backward_step_across_locations_finds_the_nearest_earlier_picture() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let base = 1_700_000_000_000_000i64;
        let frames = |start: i64, count: u64, first: u64| {
            (0..count)
                .map(|n| (start + n as i64 * 50_000, first + n))
                .collect::<Vec<_>>()
        };
        let mut a: Vec<_> = frames(0, 20, 0);
        a.extend(frames(21_000_000, 20, 400));
        let a = record(one.path(), base, &a);
        let b = record(two.path(), base, &frames(20_000_000, 10, 200));
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let catalog =
            Catalog::open(vec![a.reader(), b.reader()], key, base..base + 30_000_000).unwrap();
        let from = Position {
            wall_us: base + 20_000_000,
            sequence: 200,
        };
        let (back, location) = catalog
            .directional(from, false, false, false)
            .unwrap()
            .expect("range_end");
        assert_eq!(
            (back.wall_us - base, back.sequence, location),
            (950_000, 19, 0)
        );
        let (on, location) = catalog
            .directional(from, true, false, false)
            .unwrap()
            .unwrap();
        assert_eq!((on.sequence, location), (201, 1));
    }

    /// A binding that starts inside a GOP: a lookup from one of its decode prerequisites, which precede the start, is
    /// answered without an error. Forward it finds the binding's first picture (and no key, as the only key is before
    /// the start); backward nothing of the binding comes before it.
    #[test]
    fn a_lookup_from_a_prerequisite_before_the_bindings_start_is_answered_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let base = 1_700_000_000_000_000i64;
        // One key at 0 s, then nineteen more pictures, 50 ms apart.
        let pictures: Vec<_> = (0..20u64).map(|n| (n as i64 * 50_000, n)).collect();
        let archive = record(dir.path(), base, &pictures);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let catalog = Catalog::open(
            vec![archive.reader()],
            key,
            base + 500_000..base + 1_000_000,
        )
        .unwrap();
        let prerequisite = Position {
            wall_us: base + 100_000,
            sequence: 2,
        };
        let (next, _) = catalog
            .directional(prerequisite, true, false, false)
            .unwrap()
            .expect("the binding's first picture");
        assert_eq!((next.wall_us - base, next.sequence), (500_000, 10));
        assert!(
            catalog
                .directional(prerequisite, true, false, true)
                .unwrap()
                .is_none()
        );
        assert!(
            catalog
                .directional(prerequisite, false, false, false)
                .unwrap()
                .is_none()
        );
    }

    /// Two locations whose footage is a millisecond apart, and an interval that ends a millisecond after the footage,
    /// hold no gap: playback runs straight across holes that short. A real hole is still a gap.
    #[test]
    fn holes_shorter_than_the_contiguity_threshold_are_not_gaps() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let base = 1_700_000_000_000_000i64;
        let frames = |start: i64, count: u64, first: u64| {
            (0..count)
                .map(|n| (start + n as i64 * 50_000, first + n))
                .collect::<Vec<_>>()
        };
        // Each picture lasts 50 ms: location 1 covers 0 s to 1 s, location 2 1.001 s to 2.001 s.
        let a = record(one.path(), base, &frames(0, 20, 0));
        let b = record(two.path(), base, &frames(1_001_000, 20, 20));
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let end = base + 2_002_000;
        let catalog = Catalog::open(vec![a.reader(), b.reader()], key.clone(), base..end).unwrap();
        assert_eq!(catalog.gaps(base, end - 1), vec![]);
        assert_eq!(catalog.gaps(end - 1, base), vec![]);
        // A hole of 5 ms is a gap.
        let (three, four) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = record(three.path(), base, &frames(0, 20, 0));
        let d = record(four.path(), base, &frames(1_005_000, 20, 20));
        let catalog = Catalog::open(vec![c.reader(), d.reader()], key, base..end).unwrap();
        assert_eq!(
            catalog.gaps(base, base + 1_500_000),
            vec![(base + 1_000_000, base + 1_005_000)]
        );
    }

    /// A play reads as many pictures as its credit allows in one hop to the footage threads, and the last hop ends at
    /// the end of the interval.
    #[test]
    fn a_play_reads_as_many_pictures_as_its_credit_in_one_hop() {
        let dir = tempfile::tempdir().unwrap();
        let base = 1_700_000_000_000_000i64;
        let pictures: Vec<_> = (0..50u64).map(|n| (n as i64 * 50_000, n)).collect();
        let archive = record(dir.path(), base, &pictures);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let footage = crate::footage::Footage::new(1, 4).unwrap();
            let charge = crate::footage::BindingBudget::default().charge(1).unwrap();
            let range = base..base + 10_000_000;
            let mut a = Archive::open(footage, charge, vec![archive.reader()], key, range)
                .await
                .unwrap();
            let lane: Lane = serde_json::from_value(serde_json::json!({
                "lane": 1, "camera_id": "11111111-0000-4000-8000-000000000001", "stream": "main",
                "source": {"kind": "recorded", "range": {"start_us": base, "end_us": base + 10_000_000}},
                "codecs": ["avc"], "tracks": false
            }))
            .unwrap();
            let play: Action = serde_json::from_value(
                serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 4}),
            )
            .unwrap();
            a.position(lane, 1u64.try_into().unwrap(), play).await.unwrap();
            a.credit = 40;
            let batch = a.read().await;
            let sequences: Vec<_> = batch.items.iter().map(|d| d.unit.sequence).collect();
            assert_eq!(sequences, (0..40).collect::<Vec<_>>());
            assert!(matches!(batch.end, End::More));
            assert_eq!(a.credit, 0);
            a.credit = 64;
            let batch = a.read().await;
            assert_eq!(batch.items.len(), 10);
            assert!(matches!(batch.end, End::Ended));
            assert_eq!(a.credit, 54);
        });
    }

    /// Two scrubs in a row bind the interval once: a delivered target keeps the binding. A Pause lets it go, and the
    /// next scrub binds again.
    #[test]
    fn two_scrubs_in_a_row_open_the_catalog_once() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let base = 1_700_000_000_000_000i64;
        let pictures: Vec<_> = (0..50u64).map(|n| (n as i64 * 50_000, n)).collect();
        let archive = record(dir.path(), base, &pictures);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let footage = crate::footage::Footage::new(1, 4).unwrap();
            let charge = crate::footage::BindingBudget::default().charge(1).unwrap();
            let range = base..base + 10_000_000;
            let mut a = Archive::open(footage, charge, vec![archive.reader()], key, range)
                .await
                .unwrap();
            let lane: Lane = serde_json::from_value(serde_json::json!({
                "lane": 1, "camera_id": "11111111-0000-4000-8000-000000000001", "stream": "main",
                "source": {"kind": "recorded", "range": {"start_us": base, "end_us": base + 10_000_000}},
                "codecs": ["avc"], "tracks": false
            }))
            .unwrap();
            let scrub = |at: i64| -> Action {
                serde_json::from_value(serde_json::json!({"op": "scrub", "at_us": at})).unwrap()
            };
            for (n, at) in [(1u64, base + 1_300_000), (2, base + 300_000)] {
                a.position(lane.clone(), n.try_into().unwrap(), scrub(at))
                    .await
                    .unwrap();
                let batch = a.read().await;
                assert_eq!(batch.items.len(), 1);
                assert!(a.request.is_none() && a.target.is_none() && !a.scrub);
                assert_eq!(a.credit, 0);
            }
            assert_eq!(a.opens.load(Ordering::Relaxed), 1);
            // An explicit Pause holds no binding; the next scrub binds again.
            a.pause();
            assert!(a.state.lock().unwrap().is_none());
            a.position(lane.clone(), 3u64.try_into().unwrap(), scrub(base))
                .await
                .unwrap();
            assert_eq!(a.opens.load(Ordering::Relaxed), 2);
        });
    }

    /// A seek to a position pruned after its preflight is rejected, and the play already running carries on.
    #[test]
    fn a_change_to_a_pruned_position_leaves_the_running_play_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("footage");
        std::fs::create_dir(&root).unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(&root).unwrap()),
            root,
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let params = parameters();
        let base = 1_700_000_000_000_000i64;
        let w = archive.writer(&key, false).unwrap();
        for n in 0..50u64 {
            let wall = base + n as i64 * 50_000;
            let mut data = 3u32.to_be_bytes().to_vec();
            data.extend([0x65, 1, 1]);
            w.push(sw_media::AccessUnit {
                parameters: params.clone(),
                key: n % 25 == 0,
                wall_us: wall,
                arrival_us: wall,
                sequence: n,
                camera_tick: (wall - base) * 9 / 100,
                nominal_ticks: 4500,
                data: data.into(),
            })
            .unwrap();
        }
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
        let mut catalog =
            Catalog::open(vec![archive.reader()], key, base..base + 10_000_000).unwrap();
        let at = |n: u64| Position {
            wall_us: base + n as i64 * 50_000,
            sequence: n,
        };
        catalog.change(0, at(0), false).unwrap();
        for n in 0..2 {
            assert_eq!(catalog.next(false).unwrap().unwrap().unit.sequence, n);
        }
        // The second run is pruned after the seek to it was checked.
        rusqlite::Connection::open(&index)
            .unwrap()
            .execute("DELETE FROM frames WHERE wall>=?1", [at(25).wall_us])
            .unwrap();
        assert!(matches!(
            catalog.change(0, at(30), false),
            Err(Error::Rule("range_gap"))
        ));
        assert!(!catalog.lost);
        assert_eq!(catalog.next(false).unwrap().unwrap().unit.sequence, 2);
    }

    fn open_archive(dir: &std::path::Path, segment_seconds: i64) -> sw_store::Archive {
        let root = dir.join("footage");
        std::fs::create_dir(&root).unwrap();
        sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(&root).unwrap()),
            root,
            index: dir.join("index.db"),
            segment_seconds,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap()
    }
    /// A picture at `base + at` lasting `ticks` (90 kHz) unless the next one comes sooner.
    fn picture(base: i64, at: i64, sequence: u64, key: bool, ticks: u32) -> sw_media::AccessUnit {
        let mut data = 3u32.to_be_bytes().to_vec();
        data.extend([if key { 0x65 } else { 0x41 }, 1, 1]);
        sw_media::AccessUnit {
            parameters: parameters(),
            key,
            wall_us: base + at,
            arrival_us: base + at,
            sequence,
            camera_tick: at * 9 / 100,
            nominal_ticks: ticks,
            data: data.into(),
        }
    }
    /// Wait until a binding opened now holds a picture at `wall`.
    fn visible(reader: &ArchiveReader, key: &StreamKey, wall: i64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while reader
            .bind(key, wall, wall + 1)
            .ok()
            .and_then(|r| r.at_or_after(wall).ok().flatten())
            .is_none_or(|p| p.wall_us != wall)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "picture at {wall} never recorded"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    fn lane(start: i64, end: i64) -> Lane {
        serde_json::from_value(serde_json::json!({
            "lane": 1, "camera_id": "11111111-0000-4000-8000-000000000001", "stream": "main",
            "source": {"kind": "recorded", "range": {"start_us": start, "end_us": end}, "follow": true},
            "codecs": ["avc"], "tracks": false
        }))
        .unwrap()
    }
    fn action(value: serde_json::Value) -> Action {
        serde_json::from_value(value).unwrap()
    }
    /// What one read of a lane with ample credit takes from the catalog: pictures until it finds no more.
    fn drain(catalog: &mut Catalog) -> Vec<Delivery> {
        catalog.fresh = false;
        let mut out = vec![];
        while let Some(d) = catalog.next(true).unwrap() {
            out.push(d);
        }
        out
    }
    fn now() -> i64 {
        sw_control::now_us().unwrap()
    }
    /// Whether a waiting lane wakes within 300 ms, well before its one-second timer.
    async fn woken(a: &mut Archive) -> bool {
        let wake = std::future::poll_fn(|cx| a.poll_wake(cx));
        tokio::time::timeout(std::time::Duration::from_millis(300), wake)
            .await
            .is_ok()
    }

    /// A following binding opened over ten seconds of footage seeks inside it; ten
    /// more seconds are recorded; Play, Seek, Scrub and Step aimed at the new time behave as on a binding opened now.
    #[test]
    fn a_following_binding_positions_into_time_recorded_after_it_opened() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 60_000_000;
        let w = archive.writer(&key, false).unwrap();
        let at = |n: u64| n as i64 * 100_000;
        let push = |from: u64, to: u64| {
            for n in from..to {
                w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
            }
        };
        push(0, 100);
        visible(&archive.reader(), &key, base + at(99));
        let end = base + 3_600_000_000;
        let lane = lane(base, end);
        let mut catalog =
            Catalog::bind(vec![archive.reader()], key.clone(), base..end, true).unwrap();
        let plan = catalog
            .position(
                &lane,
                &action(serde_json::json!({"op": "seek", "at_us": base + at(50)})),
            )
            .unwrap();
        assert!(matches!(plan.precision, Precision::Exact));
        push(100, 200);
        visible(&archive.reader(), &key, base + at(199));
        let plan = catalog
            .position(
                &lane,
                &action(
                    serde_json::json!({"op": "play", "at_us": base + at(150), "rate_quarters": 4}),
                ),
            )
            .unwrap();
        assert_eq!(plan.pos.wall_us - base, at(150));
        assert!(matches!(plan.precision, Precision::Exact));
        let plan = catalog
            .position(
                &lane,
                &action(serde_json::json!({"op": "seek", "at_us": base + at(150)})),
            )
            .unwrap();
        assert_eq!(plan.pos.wall_us - base, at(150));
        assert!(
            matches!(plan.precision, Precision::Exact),
            "not snapped to a gap edge"
        );
        let plan = catalog
            .position(
                &lane,
                &action(serde_json::json!({"op": "scrub", "at_us": base + at(152)})),
            )
            .unwrap();
        assert_eq!(plan.pos.wall_us - base, at(150));
        assert!(matches!(plan.precision, Precision::NearestKey));
        push(200, 201);
        visible(&archive.reader(), &key, base + at(200));
        let plan = catalog
            .position(
                &lane,
                &action(serde_json::json!({"op": "step", "from_us": base + at(199), "sequence": 199, "direction": "forward"})),
            )
            .unwrap();
        assert_eq!((plan.pos.wall_us - base, plan.pos.sequence), (at(200), 200));
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }

    /// A following binding opened over two storage locations, the second empty, follows the recording when
    /// it moves there: the read that reaches the end of the first location's pictures carries on into the second's,
    /// in order, and a seek into the new time lands there.
    #[test]
    fn a_following_binding_follows_recording_onto_a_location_that_was_empty_when_it_opened() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut first = open_archive(one.path(), 60);
        let mut second = open_archive(two.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 60_000_000;
        let at = |n: u64| n as i64 * 100_000;
        let w = first.writer(&key, false).unwrap();
        for n in 0..50 {
            w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
        }
        visible(&first.reader(), &key, base + at(49));
        let end = base + 3_600_000_000;
        let lane = lane(base, end);
        let mut catalog = Catalog::bind(
            vec![first.reader(), second.reader()],
            key.clone(),
            base..end,
            true,
        )
        .unwrap();
        assert_eq!(catalog.cursors.len(), 2, "the empty location is kept");
        catalog
            .position(
                &lane,
                &action(serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 4})),
            )
            .unwrap();
        let sequences = |d: &[Delivery]| d.iter().map(|d| d.unit.sequence).collect::<Vec<_>>();
        assert_eq!(sequences(&drain(&mut catalog)), (0..50).collect::<Vec<_>>());
        // The recording moves to the second location, which held nothing when the binding opened.
        drop(w);
        first.close_writer(&key).unwrap();
        let w = second.writer(&key, false).unwrap();
        for n in 50..100 {
            w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
        }
        visible(&second.reader(), &key, base + at(99));
        let read = drain(&mut catalog);
        assert_eq!(sequences(&read), (50..100).collect::<Vec<_>>());
        assert!(read.iter().all(|d| d.unit.wall_us >= base + at(50)));
        assert!(read.last().unwrap().live_edge);
        let plan = catalog
            .position(
                &lane,
                &action(serde_json::json!({"op": "seek", "at_us": base + at(80)})),
            )
            .unwrap();
        assert_eq!(plan.pos.wall_us - base, at(80));
        assert!(matches!(plan.precision, Precision::Exact));
        drop(w);
        second.close_writer(&key).unwrap();
        first.shutdown().unwrap();
        second.shutdown().unwrap();
    }

    /// The newest picture before a following binding's end is the live edge only while that end is ahead.
    /// Read after the end has passed, with newer pictures recorded past it, none is, and the lane ends.
    #[test]
    fn the_newest_picture_before_a_following_bindings_end_is_not_the_live_edge_once_the_end_has_passed()
     {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 2_000_000;
        let end = base + 3_500_000;
        let w = archive.writer(&key, false).unwrap();
        let at = |n: u64| n as i64 * 100_000;
        for n in 0..20 {
            w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
        }
        visible(&archive.reader(), &key, base + at(19));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let footage = crate::footage::Footage::new(1, 4).unwrap();
            let charge = crate::footage::BindingBudget::default().charge(1).unwrap();
            let mut a = Archive::bind(
                footage,
                charge,
                vec![archive.reader()],
                key.clone(),
                base..end,
                true,
            )
            .await
            .unwrap();
            let play = action(serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 4}));
            a.position(lane(base, end), 1u64.try_into().unwrap(), play)
                .await
                .unwrap();
            a.credit = 100;
            let batch = a.read().await;
            let edges: Vec<_> = batch.items.iter().map(|d| d.live_edge).collect();
            assert_eq!(edges.len(), 20);
            assert!(edges[..19].iter().all(|e| !e) && edges[19], "{edges:?}");
            assert!(matches!(batch.end, End::Waiting));
            // Five more pictures before the end, then the end passes while recording goes on past it.
            for n in 20..25 {
                w.push(picture(base, at(n), n, false, 9000)).unwrap();
            }
            for n in 25..45 {
                w.push(picture(base, at(n), n, n == 25, 9000)).unwrap();
            }
            visible(&archive.reader(), &key, base + at(44));
            while now() < end + 100_000 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let batch = a.read().await;
            let seen: Vec<_> = batch
                .items
                .iter()
                .map(|d| (d.unit.sequence, d.live_edge, d.ended))
                .collect();
            assert_eq!(
                seen,
                (20..35).map(|n| (n, false, false)).collect::<Vec<_>>(),
                "pictures before the end only, none the live edge"
            );
            assert!(matches!(batch.end, End::Ended));
        });
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }

    /// In normal and in key-only play: a following binding whose end has
    /// passed, given credit that runs out on the last picture it had captured, takes in what was recorded before the end
    /// instead of ending there; the next read delivers those pictures and only then ends.
    #[test]
    fn a_following_binding_whose_end_passed_takes_in_recording_before_ending_on_its_last_credit() {
        for keys in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut archive = open_archive(dir.path(), 60);
            let key = StreamKey::new("gate", StreamKind::Main).unwrap();
            let base = now() - 2_500_000;
            let end = base + 4_000_000;
            let w = archive.writer(&key, false).unwrap();
            let at = |n: u64| n as i64 * 100_000;
            for n in 0..25 {
                w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
            }
            visible(&archive.reader(), &key, base + at(24));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let footage = crate::footage::Footage::new(1, 4).unwrap();
                let charge = crate::footage::BindingBudget::default().charge(1).unwrap();
                let mut a = Archive::bind(
                    footage,
                    charge,
                    vec![archive.reader()],
                    key.clone(),
                    base..end,
                    true,
                )
                .await
                .unwrap();
                let rate = if keys { 32 } else { 4 };
                let play = action(
                    serde_json::json!({"op": "play", "at_us": base, "rate_quarters": rate}),
                );
                a.position(lane(base, end), 1u64.try_into().unwrap(), play)
                    .await
                    .unwrap();
                let sequences = |batch: &Batch| -> Vec<(u64, bool)> {
                    batch
                        .items
                        .iter()
                        .map(|d| (d.unit.sequence, d.ended))
                        .collect()
                };
                // The first read leaves the rest of the captured pictures (or the last captured key) in the cursor.
                a.credit = if keys { 2 } else { 15 };
                let batch = a.read().await;
                let first: Vec<u64> = if keys {
                    vec![0, 10]
                } else {
                    (0..15).collect()
                };
                assert_eq!(
                    sequences(&batch),
                    first.iter().map(|&n| (n, false)).collect::<Vec<_>>()
                );
                assert!(matches!(batch.end, End::More));
                // More is recorded before the end, then the end passes.
                for n in 25..40 {
                    w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
                }
                visible(&archive.reader(), &key, base + at(39));
                while now() < end + 100_000 {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                // Credit that runs out exactly on the last picture captured before.
                a.credit = if keys { 1 } else { 10 };
                let batch = a.read().await;
                let second: Vec<u64> = if keys { vec![20] } else { (15..25).collect() };
                assert_eq!(
                    sequences(&batch),
                    second.iter().map(|&n| (n, false)).collect::<Vec<_>>(),
                    "keys {keys}: the lane ended with pictures recorded before its end still to come"
                );
                assert!(matches!(batch.end, End::More));
                a.credit = 30;
                let batch = a.read().await;
                let rest: Vec<u64> = if keys { vec![30] } else { (25..40).collect() };
                assert_eq!(
                    sequences(&batch),
                    rest.iter().map(|&n| (n, false)).collect::<Vec<_>>()
                );
                assert!(matches!(batch.end, End::Ended));
            });
            drop(w);
            archive.close_writer(&key).unwrap();
            archive.shutdown().unwrap();
        }
    }

    /// A key-only following lane at the edge gets a new key even when it does not move the newest end
    /// later (it shortens the key before it), and when recording stops right after it.
    #[test]
    fn a_key_only_following_lane_at_the_edge_gets_every_new_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 60_000_000;
        let w = archive.writer(&key, false).unwrap();
        let at = |n: u64| n as i64 * 100_000;
        for n in 0..30 {
            w.push(picture(base, at(n), n, n % 10 == 0, 9000)).unwrap();
        }
        visible(&archive.reader(), &key, base + at(29));
        let end = base + 3_600_000_000;
        let mut catalog =
            Catalog::bind(vec![archive.reader()], key.clone(), base..end, true).unwrap();
        catalog
            .position(
                &lane(base, end),
                &action(serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 20})),
            )
            .unwrap();
        let keys = |d: &[Delivery]| {
            d.iter()
                .map(|d| (d.unit.sequence, d.live_edge))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(&drain(&mut catalog)),
            [(0, false), (10, false), (20, false)]
        );
        // A key 100 ms long, then nothing: it is the newest picture.
        w.push(picture(base, at(30), 30, true, 9000)).unwrap();
        visible(&archive.reader(), &key, base + at(30));
        assert_eq!(keys(&drain(&mut catalog)), [(30, true)]);
        // A key 33 ms later lasting 33 ms ends before the first one's 100 ms did; recording stops right after it.
        w.push(picture(base, at(30) + 33_000, 31, true, 2970))
            .unwrap();
        w.discontinuity().unwrap();
        visible(&archive.reader(), &key, base + at(30) + 33_000);
        assert_eq!(keys(&drain(&mut catalog)), [(31, true)]);
        assert!(drain(&mut catalog).is_empty());
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }

    /// At the edge, each read extends the binding once and looks up the newest picture once, and coverage
    /// kept by extensions equals that of a binding opened now, across segments, a gap and a format change.
    #[test]
    fn a_following_binding_at_the_edge_extends_once_per_read_and_keeps_coverage_exact() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 1);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 60_000_000;
        let w = archive.writer(&key, false).unwrap();
        let at = |n: u64| n as i64 * 100_000;
        for n in 0..5 {
            w.push(picture(base, at(n), n, n == 0, 9000)).unwrap();
        }
        visible(&archive.reader(), &key, base + at(4));
        let end = base + 3_600_000_000;
        let mut catalog =
            Catalog::bind(vec![archive.reader()], key.clone(), base..end, true).unwrap();
        catalog
            .position(
                &lane(base, end),
                &action(serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 4})),
            )
            .unwrap();
        assert_eq!(drain(&mut catalog).len(), 5);
        let wide = Arc::new(sw_media::Parameters {
            width: 1280,
            ..(*parameters()).clone()
        });
        let mut wall = at(5);
        for (n, step) in (5u64..).zip(0..60) {
            // Keys every ten pictures rotate the one-second segments; a gap at step 30, a format change at step 45.
            if step == 30 {
                w.discontinuity().unwrap();
                wall += 3_000_000;
            }
            let mut p = picture(
                base,
                wall,
                n,
                n.is_multiple_of(10) || step == 30 || step == 45,
                9000,
            );
            if step >= 45 {
                p.parameters = wide.clone();
            }
            w.push(p).unwrap();
            visible(&archive.reader(), &key, base + wall);
            let extends = catalog.extends;
            let read = drain(&mut catalog);
            assert_eq!(
                read.iter()
                    .map(|d| (d.unit.sequence, d.live_edge))
                    .collect::<Vec<_>>(),
                [(n, true)],
                "step {step}"
            );
            assert_eq!(catalog.extends - extends, 1, "step {step}");
            let fresh =
                Catalog::bind(vec![archive.reader()], key.clone(), base..end, true).unwrap();
            assert_eq!(catalog.coverage, fresh.coverage, "step {step}");
            wall += 100_000;
        }
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }

    /// A waiting lane wakes on any announced picture not older than the one it sent, a timestamp tie
    /// included whatever its sequence, and on a discontinuity or source reset; never only on its one-second timer.
    #[test]
    fn a_waiting_following_lane_wakes_on_every_announcement_not_older_than_what_it_sent() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 60_000_000;
        let w = archive.writer(&key, false).unwrap();
        w.push(picture(base, 0, 0, true, 9000)).unwrap();
        visible(&archive.reader(), &key, base);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let footage = crate::footage::Footage::new(1, 4).unwrap();
            let charge = crate::footage::BindingBudget::default().charge(1).unwrap();
            let end = base + 3_600_000_000;
            let mut a = Archive::bind(
                footage,
                charge,
                vec![archive.reader()],
                key.clone(),
                base..end,
                true,
            )
            .await
            .unwrap();
            let bus = PacketBus::new(0);
            a.sent = Some(Position {
                wall_us: base + 1_000_000,
                sequence: 500,
            });
            a.settle(&End::Waiting, false, || Some(bus.clone()));
            assert!(a.waiting());
            // A receiver made in this settle starts on the short ladder; let it run out, so that from here on only the
            // bus can wake the lane within `woken`'s 300 ms. Each settle below is the one after a read that delivered
            // a picture, which leaves the ladder.
            let mut ladder = 0;
            while woken(&mut a).await {
                ladder += 1;
                a.settle(&End::Waiting, true, || Some(bus.clone()));
            }
            assert_eq!(ladder, 1);
            // An older picture wakes nothing.
            bus.publish(picture(base, 900_000, 900, true, 9000));
            assert!(!woken(&mut a).await);
            // The same time with a lower sequence number from the bus's own numbering: a new picture.
            bus.publish(picture(base, 1_000_000, 7, false, 9000));
            assert!(woken(&mut a).await);
            for announce in [PacketBus::discontinuity, PacketBus::reset] {
                a.settle(&End::Waiting, true, || Some(bus.clone()));
                assert!(!woken(&mut a).await, "woken without an announcement");
                announce(&bus);
                assert!(woken(&mut a).await);
            }
            // After a discontinuity a picture that is not a key still wakes the lane.
            a.settle(&End::Waiting, true, || Some(bus.clone()));
            bus.publish(picture(base, 1_100_000, 8, false, 9000));
            assert!(woken(&mut a).await);
        });
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }

    /// A lane that reaches the edge for the first time subscribes to the bus only after its read, so a
    /// picture announced during that read wakes nothing; the lane looks again within milliseconds instead of after the
    /// one-second timer, and the next read delivers the picture.
    #[test]
    fn a_picture_announced_during_the_read_that_first_reaches_the_edge_is_seen_within_milliseconds()
    {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now() - 10_000_000;
        let w = archive.writer(&key, false).unwrap();
        let at = |n: u64| n as i64 * 100_000;
        for n in 0..10 {
            w.push(picture(base, at(n), n, n == 0, 9000)).unwrap();
        }
        visible(&archive.reader(), &key, base + at(9));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let footage = crate::footage::Footage::new(1, 4).unwrap();
            let charge = crate::footage::BindingBudget::default().charge(1).unwrap();
            let end = base + 3_600_000_000;
            let mut a = Archive::bind(
                footage,
                charge,
                vec![archive.reader()],
                key.clone(),
                base..end,
                true,
            )
            .await
            .unwrap();
            let play = action(serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 4}));
            a.position(lane(base, end), 1u64.try_into().unwrap(), play)
                .await
                .unwrap();
            a.credit = 64;
            let batch = a.read().await;
            assert_eq!(batch.items.len(), 10);
            assert!(matches!(batch.end, End::Waiting));
            assert!(!a.waiting(), "the lane was not waiting during its read");
            // Announced after the read found the edge and before the lane subscribed, as if during the read.
            let bus = PacketBus::new(0);
            let next = picture(base, at(10), 10, false, 9000);
            w.push(next.clone()).unwrap();
            bus.publish(next);
            visible(&archive.reader(), &key, base + at(10));
            a.settle(&batch.end, true, || Some(bus.clone()));
            assert!(
                woken(&mut a).await,
                "the lane slept until its one-second timer"
            );
            let batch = a.read().await;
            let got: Vec<_> = batch.items.iter().map(|d| d.unit.sequence).collect();
            assert_eq!(got, [10]);
        });
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }

    /// One read at the edge, as the footage threads do it: pictures until the catalog finds no more.
    fn edge_read(catalog: &mut Catalog) -> usize {
        drain(catalog).len()
    }

    /// Measured: footage-thread time per picture at the edge of a seven-day following binding over one-minute
    /// segments, the stream recording 20 pictures a second. Run in a release build:
    /// `cargo test --release -p sw-serve --all-features seven_day_following -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timed measurement; run in a release build"]
    fn seven_day_following_binding_at_the_edge_costs_per_picture() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = open_archive(dir.path(), 60);
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let base = now();
        let minute = 60_000_000i64;
        let minutes = 7 * 24 * 60 - 1;
        // Seven days of one-minute segments in the index before the writer starts; only their index rows are read.
        {
            let db = rusqlite::Connection::open(dir.path().join("index.db")).unwrap();
            db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            db.execute_batch(&format!(
                "INSERT INTO formats(init) VALUES(x'01');
                 WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<{minutes})
                 INSERT INTO segments(stream,path,wall,rtp,end_us,format_id,clean)
                 SELECT 'gate/main',printf('gate/main/old/%d.mp4',i),{base}-i*{minute},0,{base}-(i-1)*{minute},
                     (SELECT id FROM formats WHERE init=x'01'),1 FROM n;"
            ))
            .unwrap();
        }
        let w = archive.writer(&key, false).unwrap();
        let at = |n: u64| n as i64 * 50_000;
        for n in 0..20 {
            w.push(picture(base, at(n), n, n % 20 == 0, 4500)).unwrap();
        }
        visible(&archive.reader(), &key, base + at(19));
        let start = base - minutes * minute;
        let end = base + 3_600_000_000;
        let opened = std::time::Instant::now();
        let mut catalog =
            Catalog::bind(vec![archive.reader()], key.clone(), start..end, true).unwrap();
        let opened = opened.elapsed();
        catalog
            .position(
                &lane(start, end),
                &action(serde_json::json!({"op": "play", "at_us": base, "rate_quarters": 4})),
            )
            .unwrap();
        assert_eq!(edge_read(&mut catalog), 20);
        let mut times = vec![];
        for n in 20..420u64 {
            w.push(picture(base, at(n), n, n % 20 == 0, 4500)).unwrap();
            visible(&archive.reader(), &key, base + at(n));
            let started = std::time::Instant::now();
            let read = edge_read(&mut catalog);
            times.push(started.elapsed());
            assert_eq!(read, 1, "picture {n}");
        }
        times.sort();
        eprintln!(
            "seven-day following binding ({} segments, opened in {opened:?}): footage-thread time per picture at the edge median {:?}, p95 {:?}, worst {:?}",
            minutes + 1,
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times[times.len() - 1]
        );
        drop(w);
        archive.close_writer(&key).unwrap();
        archive.shutdown().unwrap();
    }
}
