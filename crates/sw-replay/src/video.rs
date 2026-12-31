//! What a video check found, told apart: the day's video looked at with the settings as saved and with the change
//! (`sw_analysis::replay::check`), one compared with the other.
//!
//! Never the changed look with the live events: a second look differs a little from the live one with nothing changed at
//! all, and that would pass for the change's work.

use sw_geom::Us;
use uuid::Uuid;

/// How much video before an event is looked at too, for the detector and the motion background to settle as they were:
/// three times the slower background's 6.4 s. Half of what a cold start missed began within 9 s of the video.
pub const WARM_US: Us = 20_000_000;
/// How much after it.
pub const TAIL_US: Us = 5_000_000;
/// Two events this close are the same one: each look starts and ends it by its own runs.
const NEAR_US: Us = 1_000_000;
/// The part of an event that has to have been looked at to say anything of it, in hundredths.
const ENOUGH: Us = 80;

/// A stretch of time.
pub type Span = (Us, Us);

/// An event a look found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Its id, which is nowhere else.
    pub id: Uuid,
    /// Only motion, with nothing recognised.
    pub motion: bool,
    /// The activity's start.
    pub start_us: Us,
    /// The activity's end.
    pub end_us: Us,
    /// The classes recognised in it.
    pub classes: Vec<u16>,
}

/// Whether two spans are about the same moment.
fn meet(a: Span, b: Span) -> bool {
    a.0 <= b.1 + NEAR_US && b.0 <= a.1 + NEAR_US
}

/// The place in `spans` of the one that overlaps `of` the most.
pub fn closest(spans: impl Iterator<Item = Span>, of: Span) -> Option<usize> {
    spans
        .enumerate()
        .filter(|(_, s)| meet(*s, of))
        .max_by_key(|(_, s)| s.1.min(of.1) - s.0.max(of.0))
        .map(|(n, _)| n)
}

/// What the change does to an event of a day looked at from beginning to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// There both ways.
    Stays,
    /// Only there as saved.
    Goes,
    /// Only there with the change.
    New,
}

/// Every event of one sort (`motion` or not) of either look, with what the change does to it. `live` are the stored ones
/// of the same sort: what only the change's look found isn't new when it was there live. Events that end after
/// `settled_us` are left out, for a look still under way.
pub fn compare<'a>(
    before: &'a [Found],
    after: &'a [Found],
    motion: bool,
    live: &[Span],
    settled_us: Us,
) -> Vec<(&'a Found, Change)> {
    let of = |list: &'a [Found]| -> Vec<&'a Found> {
        let sort = list.iter().filter(|f| f.motion == motion);
        sort.collect()
    };
    let settled = |f: &&Found| f.end_us <= settled_us;
    let (before, after) = (of(before), of(after));
    let span = |f: &&Found| (f.start_us, f.end_us);
    let in_one = |list: &[&Found], f: &Found| {
        closest(list.iter().map(span), (f.start_us, f.end_us)).is_some()
    };
    let mut out: Vec<(&Found, Change)> = Vec::new();
    out.extend(before.iter().copied().filter(|f| settled(f)).map(|f| {
        let stays = in_one(&after, f);
        (f, if stays { Change::Stays } else { Change::Goes })
    }));
    let only = after
        .iter()
        .copied()
        .filter(|f| settled(f) && !in_one(&before, f));
    out.extend(only.map(|f| {
        let was = closest(live.iter().copied(), (f.start_us, f.end_us)).is_some();
        (f, if was { Change::Stays } else { Change::New })
    }));
    out.sort_by_key(|(f, _)| f.start_us);
    out
}

/// What a look at one event's video says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It is there with the change too.
    Stays,
    /// It isn't there with the change.
    Goes,
    /// There is no video of it, or it couldn't be read.
    NoVideo,
    /// The look with the settings as saved didn't find it either, so the change can't be judged by it.
    NotFound,
}

/// What the looks `before` and `after` say of the event at `at`, of which `looked` was seen.
pub fn answer(
    at: Span,
    motion: bool,
    looked: &[Span],
    before: &[Found],
    after: &[Found],
) -> Answer {
    if !covered(looked, at) {
        return Answer::NoVideo;
    }
    let there = |list: &[Found]| {
        list.iter()
            .any(|f| f.motion == motion && meet((f.start_us, f.end_us), at))
    };
    match (there(before), there(after)) {
        (false, _) => Answer::NotFound,
        (true, true) => Answer::Stays,
        (true, false) => Answer::Goes,
    }
}

/// How much of `spans` (in order, apart) lies in `within`.
pub fn length(spans: &[Span], within: Span) -> Us {
    spans
        .iter()
        .map(|s| (s.1.min(within.1) - s.0.max(within.0)).max(0))
        .sum()
}

/// Whether enough of an event was seen to say something of it.
pub fn covered(spans: &[Span], event: Span) -> bool {
    // An event can be a single sighting.
    let event = (event.0, event.1.max(event.0 + 1));
    length(spans, event) * 100 >= (event.1 - event.0) * ENOUGH
}

/// The stretches to look at for `events`, those that `video` covers: each with what comes before and after it, joined
/// where they meet.
pub fn stretches(events: &[Span], video: &[Span]) -> Vec<Span> {
    let mut wanted: Vec<Span> = events
        .iter()
        .filter(|e| covered(video, **e))
        .map(|e| (e.0 - WARM_US, e.1 + TAIL_US))
        .collect();
    wanted.sort_unstable();
    let mut out: Vec<Span> = Vec::new();
    for s in wanted {
        match out.last_mut() {
            Some(last) if s.0 <= last.1 => last.1 = last.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Us = 1_000_000;

    fn found(start: Us, end: Us) -> Found {
        Found {
            id: Uuid::new_v4(),
            motion: false,
            start_us: start * SEC,
            end_us: end * SEC,
            classes: vec![1],
        }
    }

    #[test]
    fn a_day_is_compared_look_with_look_and_live_only_says_what_is_not_new() {
        let before = [found(100, 110), found(200, 220), found(900, 910)];
        let after = [
            // A run later and a little shorter: the same.
            found(101, 108),
            found(400, 410),
            found(500, 510),
            found(901, 905),
        ];
        let live = [(500 * SEC, 512 * SEC), (700 * SEC, 710 * SEC)];
        let told: Vec<_> = compare(&before, &after, false, &live, 800 * SEC)
            .into_iter()
            .map(|(f, c)| (f.start_us / SEC, c))
            .collect();
        assert_eq!(
            told,
            [
                (100, Change::Stays),
                (200, Change::Goes),
                (400, Change::New),
                // The cameras saw it live, though the look as saved missed it.
                (500, Change::Stays),
            ]
        );
        assert!(compare(&before, &after, true, &live, Us::MAX).is_empty());
    }

    #[test]
    fn one_event_is_only_judged_when_it_was_seen_and_found_again() {
        let event = (100 * SEC, 110 * SEC);
        let all = [(0, 200 * SEC)];
        let there = [found(100, 109)];
        let ask = |looked: &[Span], before: &[Found], after: &[Found]| {
            answer(event, false, looked, before, after)
        };
        assert_eq!(ask(&all, &there, &there), Answer::Stays);
        assert_eq!(ask(&all, &there, &[]), Answer::Goes);
        assert_eq!(ask(&all, &[], &[]), Answer::NotFound);
        // Found only with the change says nothing of the change either.
        assert_eq!(ask(&all, &[], &there), Answer::NotFound);
        assert_eq!(ask(&[(0, 105 * SEC)], &there, &[]), Answer::NoVideo);
        assert_eq!(ask(&[], &there, &there), Answer::NoVideo);
    }

    #[test]
    fn only_what_there_is_video_of_is_looked_at() {
        let video = [(0, 300 * SEC)];
        let events = [
            (100 * SEC, 110 * SEC),
            (120 * SEC, 120 * SEC),
            (200 * SEC, 210 * SEC),
            (290 * SEC, 400 * SEC),
            (500 * SEC, 510 * SEC),
        ];
        assert_eq!(
            stretches(&events, &video),
            [(80 * SEC, 125 * SEC), (180 * SEC, 215 * SEC)]
        );
    }
}
