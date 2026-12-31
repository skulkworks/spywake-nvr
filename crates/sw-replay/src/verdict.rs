//! What a change does to each event.

use std::collections::{BTreeMap, BTreeSet};

use sw_geom::{Point, Polygon, Us};
use sw_incident::IncidentState;
use uuid::Uuid;

use crate::group::{Day, Event, rect};

/// What a change does to one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// It is there with the change too.
    Stays,
    /// It isn't there with the change.
    Goes,
    /// The stored tracks can't say.
    Unsure,
}

/// Whether two events are about the same thing at the same time: they share a track and overlap.
fn same(a: &IncidentState, tracks: &[Uuid], start_us: Us, end_us: Us) -> bool {
    a.activity_end_us >= start_us
        && a.activity_start_us <= end_us
        && a.tracks.iter().any(|t| tracks.contains(t))
}

/// What became of each of `before`'s events, from the day worked out both ways round what isn't stored: in both it stays,
/// in neither it goes.
pub fn verdicts(before: &[Event], passes: &[Event], fails: &[Event]) -> Vec<Verdict> {
    let kept = |after: &[Event]| -> BTreeSet<usize> {
        let mut by_track: BTreeMap<Uuid, Vec<&IncidentState>> = BTreeMap::new();
        for e in after {
            for t in &e.state.tracks {
                by_track.entry(*t).or_default().push(&e.state);
            }
        }
        before
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                let b = &b.state;
                b.tracks
                    .iter()
                    .filter_map(|t| by_track.get(t))
                    .flatten()
                    .any(|a| same(a, &b.tracks, b.activity_start_us, b.activity_end_us))
            })
            .map(|(n, _)| n)
            .collect()
    };
    let (passes, fails) = (kept(passes), kept(fails));
    (0..before.len())
        .map(|n| match (passes.contains(&n), fails.contains(&n)) {
            (true, true) => Verdict::Stays,
            (false, false) => Verdict::Goes,
            _ => Verdict::Unsure,
        })
        .collect()
}

impl Day {
    /// The stored event `event` is, or is part of: the one it shares a track with and overlaps the most.
    pub fn stored_as(&self, event: &IncidentState) -> Option<Uuid> {
        self.stored
            .iter()
            .filter(|s| {
                s.kind == "object" && same(event, &s.tracks, s.activity_start_us, s.activity_end_us)
            })
            .max_by_key(|s| {
                event.activity_end_us.min(s.activity_end_us)
                    - event.activity_start_us.max(s.activity_start_us)
            })
            .map(|s| s.uuid)
    }
}

/// Where the thing stands in a stored sample: the middle of its box's lower edge, which is what a zone or a mask goes by.
pub fn bottom_centre(sample: &sw_analysis_store::SampleRow) -> Point {
    rect(sample).bottom_centre()
}

/// Where to mark `event` on the picture: where one of its tracks stood at its surest sighting, inside `within` when it was
/// ever there.
pub fn place(day: &Day, event: &IncidentState, within: Option<&Polygon>) -> Option<Point> {
    let samples = || {
        day.tracks
            .iter()
            .filter(|t| event.tracks.contains(&t.row.uuid))
            .flat_map(|t| &t.samples)
            .filter(|s| (event.activity_start_us..=event.activity_end_us).contains(&s.at_us))
    };
    within
        .and_then(|zone| {
            samples()
                .filter(|s| zone.contains(bottom_centre(s)))
                .max_by_key(|s| s.confidence)
        })
        .or_else(|| samples().max_by_key(|s| s.confidence))
        .map(bottom_centre)
}
