//! Which events of a second look at kept video are new. The look only adds, so the
//! one mistake it can make is a double: an event beside the same one that is there. In doubt nothing is added.

use sw_analysis_store::{FoundTrack, SampleRow};
use sw_geom::{Rect, Us};

use crate::video::Span;

/// An event with something recognised that is this close to one that is there is taken for the same. Live, ten seconds
/// without anything end an event; a second look begins and ends a small one by its own runs, some seconds apart.
pub const NEAR_US: Us = 30_000_000;
/// The same among the events of one look: two it told apart are two. Only one that it found again, going on after a
/// restart, isn't.
const AGAIN_US: Us = 1_000_000;
/// How much two boxes have to cover each other to be of the same thing.
const SAME_PLACE: f32 = 0.5;

/// An event that is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    /// When it was going on; without an end it still is.
    pub span: (Us, Option<Us>),
    /// Found by the look that asks.
    pub own: bool,
    /// It was cut off for its length, and what comes right after goes on from it.
    pub split: bool,
}

/// A track that is there: its class and samples, in time order.
pub type ShownTrack = (u16, Vec<SampleRow>);

/// Whether an event at `at` is one of `there`.
pub fn is_there(at: Span, there: &[Shown]) -> bool {
    there.iter().any(|s| {
        let near = if s.own { AGAIN_US } else { NEAR_US };
        let (from, to) = (s.span.0, s.span.1.unwrap_or(Us::MAX));
        // The second half of one thing, whose first half this look added.
        let goes_on = s.own && s.split && at.0 >= to;
        !goes_on && at.0 <= to.saturating_add(near) && from <= at.1.saturating_add(near)
    })
}

/// Which of an event's tracks to add, in their order: those that don't lie on one that is `there`, such as a parked car's.
/// `None` when what is left wouldn't have made an event.
pub fn new_tracks(tracks: &[FoundTrack], there: &[ShownTrack]) -> Option<Vec<bool>> {
    let keep: Vec<bool> = tracks
        .iter()
        .map(|t| !there.iter().any(|(class, at)| lies_on(t, *class, at)))
        .collect();
    let counts = |(t, keep): (&FoundTrack, &bool)| *keep && t.row.counted_us.is_some();
    tracks.iter().zip(&keep).any(counts).then_some(keep)
}

fn rect(s: &SampleRow) -> Rect {
    let [x, y, w, h] = [s.x, s.y, s.w, s.h].map(sw_geom::dequantise);
    Rect { x, y, w, h }
}

/// Whether most of `track` is where a track of the same kind was at the same time.
fn lies_on(track: &FoundTrack, class: u16, there: &[SampleRow]) -> bool {
    let (Some(first), Some(last)) = (there.first(), there.last()) else {
        return false;
    };
    if sw_geom::parent(track.row.class) != sw_geom::parent(class) {
        return false;
    }
    let on = track.samples.iter().filter(|s| {
        if s.at_us < first.at_us || s.at_us > last.at_us {
            return false;
        }
        // Something standing still has a sample now and then: it was there in between.
        let after = there.partition_point(|t| t.at_us < s.at_us);
        let around = [after.checked_sub(1), Some(after)];
        let mut around = around.into_iter().flatten().filter_map(|n| there.get(n));
        around.any(|t| rect(t).iou(rect(s)) >= SAME_PLACE)
    });
    on.count() * 2 > track.samples.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_analysis_store::{RunId, TrackRow};
    use uuid::Uuid;

    const SEC: Us = 1_000_000;

    fn samples(from: Us, to: Us, every: Us, x: f32) -> Vec<SampleRow> {
        let rect = Rect::new(x, 0.4, 0.2, 0.2).unwrap();
        (from..=to)
            .step_by(every as usize)
            .map(|s| SampleRow::from_box(s * SEC, rect, 0.6, true, false))
            .collect()
    }

    fn track(class: u16, x: f32) -> FoundTrack {
        FoundTrack {
            row: TrackRow {
                uuid: Uuid::new_v4(),
                run: RunId(0),
                camera: "a".into(),
                class,
                start_us: 100 * SEC,
                last_us: 110 * SEC,
                end_us: Some(110 * SEC),
                end_reason: None,
                confirmed_us: Some(100 * SEC),
                moved_us: Some(100 * SEC),
                counted_us: Some(100 * SEC),
                stationary_since_us: None,
                max_confidence: 0,
                samples: 0,
            },
            zones: vec![],
            samples: samples(100, 110, 1, x),
        }
    }

    fn shown(from: Us, to: Option<Us>) -> Shown {
        Shown {
            span: (from * SEC, to.map(|t| t * SEC)),
            own: false,
            split: false,
        }
    }

    #[test]
    fn a_small_event_beside_the_same_one_is_no_new_one() {
        let there = |from, to, s: Shown| is_there((from * SEC, to * SEC), &[s]);
        // Two seconds of someone passing, seen a little earlier or later the second time.
        let small = shown(100, Some(102));
        assert!(there(99, 101, small) && there(103, 104, small) && there(96, 98, small));
        assert!(there(120, 121, small) && there(75, 80, small));
        assert!(!there(140, 150, small) && !there(50, 60, small));
        // One still under way has no end yet.
        assert!(there(5000, 5001, shown(100, None)));
        // Two events the look itself told apart are two; the same one found again after a restart is one.
        let own = Shown { own: true, ..small };
        assert!(!there(115, 120, own) && there(100, 102, own));
        // What was cut off for its length goes on in the next, which begins where it ended.
        let split = Shown { split: true, ..own };
        assert!(!there(102, 300, split) && there(102, 300, own) && there(101, 300, split));
        assert!(there(
            102,
            300,
            Shown {
                own: false,
                ..split
            }
        ));
    }

    #[test]
    fn a_parked_car_that_is_there_is_not_added_again() {
        let (person, car, truck, dog) = (1, 201, 202, 101);
        assert_eq!(sw_geom::parent(car), sw_geom::parent(truck));
        // Known since long before, with a sample now and then.
        let parked = (car, samples(0, 1000, 60, 0.5));
        let tracks = [track(truck, 0.51), track(person, 0.5)];
        let there = [parked.clone()];
        assert_eq!(new_tracks(&tracks, &there), Some(vec![false, true]));
        assert_eq!(new_tracks(&tracks[..1], &there), None);
        // Beside it, or after it left, it is another.
        assert_eq!(new_tracks(&[track(car, 0.8)], &there), Some(vec![true]));
        let left = [(car, samples(0, 100, 50, 0.5))];
        assert_eq!(new_tracks(&[track(car, 0.5)], &left), Some(vec![true]));
        // What stays has to be reason enough for an event.
        let mut still = track(dog, 0.1);
        still.row.counted_us = None;
        assert_eq!(new_tracks(&[track(car, 0.5), still], &there), None);
    }
}
