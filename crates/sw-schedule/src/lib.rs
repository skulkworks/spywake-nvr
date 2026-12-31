//! Weekly schedules in a named IANA time zone.
//!
//! This crate answers two questions about UTC timestamps in microseconds since
//! the Unix epoch: whether an instant falls inside a weekly schedule, and when
//! that answer next changes. Time zone answers follow the host's time zone
//! database when it has one, falling back to the bundled database otherwise.

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Weekday as JiffWeekday};
use jiff::tz::{AmbiguousOffset, Offset, TimeZone, TimeZoneDatabase};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const MAX_INTERVALS: usize = 336;
const MINUTES_PER_DAY: u16 = 1440;
const US_PER_MINUTE: i64 = 60_000_000;
const DAY_US: i64 = 86_400_000_000;
const LINEAR_PREV_BUFFER_SECS: i64 = 86_400;
const LINEAR_NEXT_BUFFER_SECS: i64 = 172_800;
const MAX_SEARCH_DAYS: usize = 28;

/// A weekly schedule as stored and sent. Serialises to JSON with serde; unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// IANA zone name, for example `"America/Boise"`.
    pub zone: String,
    /// Stretches of the local week that are inside the schedule. Any order; overlaps and touching stretches are allowed and mean their union.
    pub intervals: Vec<WeeklyInterval>,
}

/// A single local-time stretch on one day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WeeklyInterval {
    /// Day of the week this interval belongs to.
    pub day: Weekday,
    /// Start minute, `0..=1439`, minutes after local midnight.
    pub start_minute: u16,
    /// End minute, `1..=1440`, greater than `start_minute`; `1440` is the end of the day.
    pub end_minute: u16,
}

/// Day of the week, serialised as lowercase three-letter names (`"mon"` through `"sun"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

impl Weekday {
    fn index(self) -> usize {
        match self {
            Self::Mon => 0,
            Self::Tue => 1,
            Self::Wed => 2,
            Self::Thu => 3,
            Self::Fri => 4,
            Self::Sat => 5,
            Self::Sun => 6,
        }
    }
}

fn timestamp_from_us(us: i64) -> Option<Timestamp> {
    if us < Timestamp::MIN.as_microsecond() || us > Timestamp::MAX.as_microsecond() {
        return None;
    }
    Timestamp::from_microsecond(us).ok()
}

fn timestamp_from_sec(sec: i64) -> Option<Timestamp> {
    if sec < Timestamp::MIN.as_second() || sec > Timestamp::MAX.as_second() {
        return None;
    }
    Timestamp::from_second(sec).ok()
}

fn date_yesterday(date: Date) -> Option<Date> {
    if date == Date::MIN {
        return None;
    }
    date.yesterday().ok()
}

fn date_tomorrow(date: Date) -> Option<Date> {
    if date == Date::MAX {
        return None;
    }
    date.tomorrow().ok()
}

fn offset_to_timestamp(offset: Offset, dt: DateTime) -> Option<Timestamp> {
    if dt < offset.to_datetime(Timestamp::MIN) || dt > offset.to_datetime(Timestamp::MAX) {
        return None;
    }
    offset.to_timestamp(dt).ok()
}

fn jiff_weekday_index(day: JiffWeekday) -> usize {
    match day {
        JiffWeekday::Monday => 0,
        JiffWeekday::Tuesday => 1,
        JiffWeekday::Wednesday => 2,
        JiffWeekday::Thursday => 3,
        JiffWeekday::Friday => 4,
        JiffWeekday::Saturday => 5,
        JiffWeekday::Sunday => 6,
    }
}

/// A schedule transition instant and the active state from that instant on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// UTC timestamp in microseconds since the Unix epoch when the active state changes.
    pub at_us: i64,
    /// Active state from `at_us` onward until the next change.
    pub active: bool,
}

/// Reason a [`Schedule`] failed validation or time zone lookup.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScheduleError {
    /// The IANA time zone name could not be resolved.
    #[error("unknown time zone: {0}")]
    UnknownZone(String),
    /// One of the intervals in the schedule has invalid minute bounds.
    #[error("invalid interval at index {index}: {reason}")]
    BadInterval {
        /// Zero-based index of the offending interval in [`Schedule::intervals`].
        index: usize,
        /// Specific bound violation for that interval.
        reason: BadInterval,
    },
    /// The schedule contains more than 336 intervals.
    #[error("too many intervals (maximum is 336)")]
    TooManyIntervals,
}

/// Reason a single [`WeeklyInterval`] is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadInterval {
    /// `start_minute` is outside `0..=1439`.
    StartOutOfRange,
    /// `end_minute` is outside `1..=1440`.
    EndOutOfRange,
    /// `end_minute` is not strictly greater than `start_minute`.
    EndNotAfterStart,
}

impl fmt::Display for BadInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartOutOfRange => f.write_str("start_minute must be in 0..=1439"),
            Self::EndOutOfRange => f.write_str("end_minute must be in 1..=1440"),
            Self::EndNotAfterStart => f.write_str("end_minute must be greater than start_minute"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MinuteSpan {
    start: u16,
    end: u16,
}

#[derive(Debug)]
struct CompiledWeek {
    spans: Box<[MinuteSpan]>,
    day_ranges: [(u16, u16); 7],
    is_empty: bool,
    is_always_active: bool,
}

impl CompiledWeek {
    fn day_spans(&self, day: JiffWeekday) -> &[MinuteSpan] {
        let (start, end) = self.day_ranges[jiff_weekday_index(day)];
        &self.spans[usize::from(start)..usize::from(end)]
    }
}

/// A schedule checked and ready to answer questions. Holds the resolved zone; cheap to clone.
#[derive(Debug, Clone)]
pub struct CompiledSchedule {
    tz: TimeZone,
    week: Arc<CompiledWeek>,
}

impl CompiledSchedule {
    /// Validates `schedule`, resolves its IANA time zone, and compiles it for fast queries.
    pub fn new(schedule: &Schedule) -> Result<Self, ScheduleError> {
        Self::new_with_db(schedule, jiff::tz::db())
    }

    pub(crate) fn new_with_db(
        schedule: &Schedule,
        db: &TimeZoneDatabase,
    ) -> Result<Self, ScheduleError> {
        if schedule.intervals.len() > MAX_INTERVALS {
            return Err(ScheduleError::TooManyIntervals);
        }

        let tz = db
            .get(&schedule.zone)
            .map_err(|_| ScheduleError::UnknownZone(schedule.zone.clone()))?;

        let mut per_day: [Vec<MinuteSpan>; 7] = std::array::from_fn(|_| Vec::new());

        for (index, interval) in schedule.intervals.iter().enumerate() {
            if interval.start_minute >= MINUTES_PER_DAY {
                return Err(ScheduleError::BadInterval {
                    index,
                    reason: BadInterval::StartOutOfRange,
                });
            }
            if interval.end_minute == 0 || interval.end_minute > MINUTES_PER_DAY {
                return Err(ScheduleError::BadInterval {
                    index,
                    reason: BadInterval::EndOutOfRange,
                });
            }
            if interval.end_minute <= interval.start_minute {
                return Err(ScheduleError::BadInterval {
                    index,
                    reason: BadInterval::EndNotAfterStart,
                });
            }

            per_day[interval.day.index()].push(MinuteSpan {
                start: interval.start_minute,
                end: interval.end_minute,
            });
        }

        let mut packed: Vec<MinuteSpan> = Vec::new();
        let mut day_ranges = [(0u16, 0u16); 7];
        let mut is_always_active = true;

        for (day_idx, day_spans) in per_day.iter_mut().enumerate() {
            day_spans.sort_unstable_by_key(|s| (s.start, s.end));
            let range_start = packed.len() as u16;
            for span in day_spans.iter().copied() {
                let last_on_day = (packed.len() > usize::from(range_start))
                    .then(|| packed.last_mut())
                    .flatten();
                if let Some(prev) = last_on_day
                    && span.start <= prev.end
                {
                    if span.end > prev.end {
                        prev.end = span.end;
                    }
                } else {
                    packed.push(span);
                }
            }
            let range_end = packed.len() as u16;
            day_ranges[day_idx] = (range_start, range_end);

            let full_day = range_end - range_start == 1
                && packed[usize::from(range_start)]
                    == MinuteSpan {
                        start: 0,
                        end: MINUTES_PER_DAY,
                    };
            if !full_day {
                is_always_active = false;
            }
        }

        let is_empty = packed.is_empty();
        let week = Arc::new(CompiledWeek {
            spans: packed.into_boxed_slice(),
            day_ranges,
            is_empty,
            is_always_active,
        });

        Ok(Self { tz, week })
    }

    /// True when the instant is inside the schedule.
    pub fn active_at(&self, at_us: i64) -> bool {
        let Some(ts) = timestamp_from_us(at_us) else {
            return false;
        };
        if self.week.is_empty {
            return false;
        }
        if self.week.is_always_active {
            return true;
        }
        self.max_end_covering(ts, at_us).is_some()
    }

    /// The first instant strictly after `after_us` at which `active_at` changes value, or `None` when it never changes (no intervals, or the whole week covered).
    pub fn next_change(&self, after_us: i64) -> Option<i64> {
        let ts = timestamp_from_us(after_us)?;
        if self.week.is_empty || self.week.is_always_active {
            return None;
        }

        let max_us = Timestamp::MAX.as_microsecond();

        if let Some(mut frontier) = self.max_end_covering(ts, after_us) {
            while let Some(frontier_ts) = timestamp_from_us(frontier)
                && let Some(next_frontier) = self.max_end_covering(frontier_ts, frontier)
            {
                if next_frontier <= frontier {
                    break;
                }
                frontier = next_frontier;
            }
            return (frontier <= max_us).then_some(frontier);
        }

        let base_date = self.tz.to_datetime(ts).date();
        let base_linear = self.day_linear_base(base_date);
        let mut cur_date = if base_linear.is_some() {
            base_date
        } else {
            date_yesterday(base_date).unwrap_or(base_date)
        };
        let mut best: Option<i64> = None;
        let mut extra_day_checked = false;

        for _ in 0..MAX_SEARCH_DAYS {
            let linear_base = if cur_date == base_date {
                base_linear
            } else {
                self.day_linear_base(cur_date)
            };
            if let Some(start_us) = self.date_earliest_start_after(cur_date, after_us, linear_base)
            {
                best = Some(best.map_or(start_us, |b| b.min(start_us)));
                if linear_base.is_some() && !extra_day_checked {
                    // No transition near cur_date, so cur_date + 1 starts strictly later.
                    break;
                }
            }
            if best.is_some() {
                if extra_day_checked {
                    break;
                }
                extra_day_checked = true;
            }
            let Some(next_date) = date_tomorrow(cur_date) else {
                break;
            };
            cur_date = next_date;
        }

        best.filter(|&t| t <= max_us)
    }

    /// Every change in `[start_us, end_us)` in order, each with the value from that instant on.
    /// Empty when `end_us <= start_us`.
    ///
    /// Callers must bound the range: there is no internal cap on the result size, and a schedule at
    /// the 336-interval limit can produce about 35,000 changes per year.
    pub fn changes(&self, start_us: i64, end_us: i64) -> Vec<Change> {
        if end_us <= start_us || self.week.is_empty || self.week.is_always_active {
            return Vec::new();
        }
        let min_us = Timestamp::MIN.as_microsecond();
        let max_us = Timestamp::MAX.as_microsecond();
        if end_us <= min_us || start_us > max_us {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut cur = match start_us.checked_sub(1) {
            Some(before_start) if before_start >= min_us => {
                let Some(first) = self.next_change(before_start) else {
                    return out;
                };
                first
            }
            _ => {
                if self.active_at(min_us) {
                    min_us
                } else {
                    let Some(first) = self.next_change(min_us) else {
                        return out;
                    };
                    first
                }
            }
        };

        let mut active = self.active_at(cur);
        while cur < end_us {
            out.push(Change { at_us: cur, active });
            let Some(next) = self.next_change(cur) else {
                break;
            };
            cur = next;
            active = !active;
        }
        out
    }

    /// Returns the UTC microsecond timestamp of `date 00:00:00` if no time zone
    /// transition occurs near `date`, so all minutes `0..=1440` map linearly.
    fn day_linear_base(&self, date: Date) -> Option<i64> {
        let dt0 = date.at(0, 0, 0, 0);
        let AmbiguousOffset::Unambiguous { offset } = self.tz.to_ambiguous_timestamp(dt0).offset()
        else {
            return None;
        };
        let t0 = offset_to_timestamp(offset, dt0)?;
        let t0_sec = t0.as_second();

        if let Some(prev) = self.tz.preceding(t0).next()
            && t0_sec.saturating_sub(prev.timestamp().as_second()) <= LINEAR_PREV_BUFFER_SECS
        {
            return None;
        }
        if let Some(next) = self.tz.following(t0).next()
            && next.timestamp().as_second().saturating_sub(t0_sec) <= LINEAR_NEXT_BUFFER_SECS
        {
            return None;
        }
        if let Some(t0_minus_1) = timestamp_from_sec(t0_sec.saturating_sub(1))
            && self.tz.to_offset(t0_minus_1) != offset
        {
            return None;
        }

        Some(t0.as_microsecond())
    }

    fn resolve_gap(&self, dt: DateTime, before: Offset, after: Offset) -> Option<Timestamp> {
        let t_early = offset_to_timestamp(after, dt)?;
        let t_late = offset_to_timestamp(before, dt)?;
        for tr in self.tz.following(t_early) {
            let ts = tr.timestamp();
            if ts > t_late {
                break;
            }
            if self.tz.to_datetime(ts) > dt {
                return Some(ts);
            }
        }
        None
    }

    fn resolve_start(&self, date: Date, minute: u16) -> Option<i64> {
        let dt = date.at((minute / 60) as i8, (minute % 60) as i8, 0, 0);
        let ts = match self.tz.to_ambiguous_timestamp(dt).offset() {
            AmbiguousOffset::Unambiguous { offset } => offset_to_timestamp(offset, dt)?,
            AmbiguousOffset::Fold { before, .. } => offset_to_timestamp(before, dt)?,
            AmbiguousOffset::Gap { before, after } => self.resolve_gap(dt, before, after)?,
        };
        Some(ts.as_microsecond())
    }

    fn resolve_end(&self, date: Date, minute: u16) -> Option<i64> {
        if minute == MINUTES_PER_DAY {
            let next_date = date_tomorrow(date)?;
            return self.resolve_start(next_date, 0);
        }
        let dt = date.at((minute / 60) as i8, (minute % 60) as i8, 0, 0);
        let ts = match self.tz.to_ambiguous_timestamp(dt).offset() {
            AmbiguousOffset::Unambiguous { offset } => offset_to_timestamp(offset, dt)?,
            AmbiguousOffset::Fold { before, after } => {
                // End is the instant after the last moment the wall clock reads a time
                // before `dt` on `date`. When `dt` is the exact start of the repeated
                // stretch, the wall clock immediately before the second occurrence is at
                // or past `dt`, so the first occurrence is the end.
                let second = offset_to_timestamp(after, dt)?;
                let preceded_by_earlier_on_date = second
                    .as_microsecond()
                    .checked_sub(1)
                    .and_then(timestamp_from_us)
                    .is_some_and(|prev_ts| {
                        let prev_dt = self.tz.to_datetime(prev_ts);
                        prev_dt.date() == date && prev_dt < dt
                    });
                if preceded_by_earlier_on_date {
                    second
                } else {
                    offset_to_timestamp(before, dt)?
                }
            }
            AmbiguousOffset::Gap { before, after } => self.resolve_gap(dt, before, after)?,
        };
        Some(ts.as_microsecond())
    }

    fn resolve_span(&self, date: Date, span: MinuteSpan) -> Option<(i64, i64)> {
        let start_us = self.resolve_start(date, span.start)?;
        let end_us = self.resolve_end(date, span.end)?;
        (start_us < end_us).then_some((start_us, end_us))
    }

    fn linear_max_end_covering(spans: &[MinuteSpan], base_us: i64, at_us: i64) -> Option<i64> {
        let offset_us = at_us - base_us;
        if !(0..DAY_US).contains(&offset_us) {
            return None;
        }
        let minute = (offset_us / US_PER_MINUTE) as u16;
        let idx = spans.partition_point(|s| s.end <= minute);
        let span = spans.get(idx)?;
        (span.start <= minute).then(|| base_us + i64::from(span.end) * US_PER_MINUTE)
    }

    fn date_max_end_covering(&self, date: Date, at_us: i64) -> Option<i64> {
        let spans = self.week.day_spans(date.weekday());
        if spans.is_empty() {
            return None;
        }

        if let Some(base_us) = self.day_linear_base(date) {
            return Self::linear_max_end_covering(spans, base_us, at_us);
        }

        let mut max_end: Option<i64> = None;
        for &span in spans {
            if let Some((start_us, end_us)) = self.resolve_span(date, span)
                && start_us <= at_us
                && at_us < end_us
            {
                max_end = Some(max_end.map_or(end_us, |m| m.max(end_us)));
            }
        }
        max_end
    }

    fn max_end_covering(&self, ts: Timestamp, at_us: i64) -> Option<i64> {
        let date = self.tz.to_datetime(ts).date();

        if let Some(base_us) = self.day_linear_base(date)
            && (0..DAY_US).contains(&(at_us - base_us))
        {
            return Self::linear_max_end_covering(
                self.week.day_spans(date.weekday()),
                base_us,
                at_us,
            );
        }

        let mut max_end: Option<i64> = None;
        if let Some(prev) = date_yesterday(date)
            && let Some(e) = self.date_max_end_covering(prev, at_us)
        {
            max_end = Some(max_end.map_or(e, |m| m.max(e)));
        }
        if let Some(e) = self.date_max_end_covering(date, at_us) {
            max_end = Some(max_end.map_or(e, |m| m.max(e)));
        }
        if let Some(next) = date_tomorrow(date)
            && let Some(e) = self.date_max_end_covering(next, at_us)
        {
            max_end = Some(max_end.map_or(e, |m| m.max(e)));
        }
        max_end
    }

    fn date_earliest_start_after(
        &self,
        date: Date,
        after_us: i64,
        linear_base: Option<i64>,
    ) -> Option<i64> {
        let spans = self.week.day_spans(date.weekday());
        if spans.is_empty() {
            return None;
        }

        if let Some(base_us) = linear_base {
            if after_us < base_us {
                return Some(base_us + i64::from(spans[0].start) * US_PER_MINUTE);
            }
            let offset_us = after_us - base_us;
            if offset_us >= DAY_US {
                return None;
            }
            let minute_floor = (offset_us / US_PER_MINUTE) as u16;
            let idx = spans.partition_point(|s| s.start <= minute_floor);
            return spans
                .get(idx)
                .map(|s| base_us + i64::from(s.start) * US_PER_MINUTE);
        }

        let mut best: Option<i64> = None;
        for &span in spans {
            if let Some((start_us, _end_us)) = self.resolve_span(date, span)
                && start_us > after_us
            {
                best = Some(best.map_or(start_us, |b| b.min(start_us)));
            }
        }
        best
    }
}

#[cfg(test)]
mod tests;
