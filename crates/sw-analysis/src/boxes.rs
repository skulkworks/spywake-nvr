//! What a camera that detects by itself says it sees, for the pictures it saw it on.
//!
//! Whoever receives it puts [`Moment`]s in ([`CameraBoxes::push`]); the camera's thread in [`crate::runtime`] takes the
//! boxes of each picture out ([`CameraBoxes::at`]) and gives them to its step where a detector's would go. The boxes of a
//! picture arrive after the picture, by as much as the camera takes to look at it, so the thread keeps a picture, still
//! encoded, until its boxes are there ([`CameraBoxes::ready`]). How long it waits for boxes that may not come, because
//! the camera has nothing to say, goes by how late they have been.
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sw_geom::{ClassCode, Rect, Us};

const MS: Us = 1_000;
/// The longest a picture waits for its boxes.
pub const MAX_WAIT_US: Us = 1_000 * MS;
/// How late boxes are taken to be before any have come, and what is waited beyond how late they have been.
const FIRST_LAG_US: Us = 400 * MS;
const SPARE_US: Us = 100 * MS;
/// How long a thing the camera has listed again and again counts on the pictures around its moment when the camera says no
/// more of it ([`SeenBox::holds_us`]).
pub const HOLD_US: Us = 2_000 * MS;
/// The same for one it has only just begun to list: less than half the time between two looks, so that it is seen once for
/// each time the camera lists it, and one or two false ones make no event.
pub const HOLD_NEW_US: Us = 40 * MS;
/// A moment this much after a picture still says what is on it, where the one before is further away.
const NEXT_US: Us = 500 * MS;
/// Two moments no further apart than this show one movement: a box between them is placed between them.
const BETWEEN_US: Us = 1_000 * MS;
/// Moments older than this are let go, but for the last.
const KEPT_US: Us = 5_000 * MS;
const MAX_MOMENTS: usize = 512;

/// One thing a camera sees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenBox {
    /// The camera's number for it, the same from moment to moment.
    pub id: Option<i64>,
    /// Where it is.
    pub rect: Rect,
    /// How sure the camera is of it, 0 to 1.
    pub confidence: f32,
    /// What it is.
    pub class: ClassCode,
    /// How long it counts on the pictures after its moment, and before it, while the camera says no more.
    pub holds_us: Us,
}

/// All a camera sees at one time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Moment {
    /// The time of the picture it is about, on the pictures' own times.
    pub at_us: Us,
    /// What is there; empty when nothing is.
    pub boxes: Vec<SeenBox>,
}

/// Whether anything can be expected of the camera.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Feed {
    /// Not yet, or not for a moment.
    #[default]
    Starting,
    /// It says what it sees.
    Working,
    /// It has stopped, or never began: the camera's analysis has failed, as with a detector that doesn't run.
    Failed,
}

/// What one camera says it sees. Shared between whoever receives it and the camera's thread.
#[derive(Default)]
pub struct CameraBoxes(Mutex<Book>);

#[derive(Default)]
struct Book {
    feed: Feed,
    /// By time.
    moments: VecDeque<Moment>,
    /// How long after their pictures boxes arrive.
    lag_us: Option<Us>,
}

impl CameraBoxes {
    fn lock(&self) -> MutexGuard<'_, Book> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the camera says what it sees.
    pub fn feed(&self) -> Feed {
        self.lock().feed
    }

    /// Another state of the feed. What was said before one that isn't working counts no more.
    pub fn set_feed(&self, feed: Feed) {
        let mut book = self.lock();
        book.feed = feed;
        if feed != Feed::Working {
            book.moments.clear();
        }
    }

    /// Takes what the camera said, received at `now_us`.
    pub fn push(&self, moment: Moment, now_us: Us) {
        let mut book = self.lock();
        let late = now_us.saturating_sub(moment.at_us).clamp(0, MAX_WAIT_US);
        let lag = book.lag_us.unwrap_or(late);
        // Up at once and down slowly: a picture shown without boxes that come a little later is worse than a short wait.
        book.lag_us = Some(late.max(lag - (lag - late) / 16));
        let place = book.moments.partition_point(|m| m.at_us <= moment.at_us);
        book.moments.insert(place, moment);
        let newest = book.moments.back().map_or(0, |m| m.at_us);
        while book.moments.len() > MAX_MOMENTS
            || book
                .moments
                .get(1)
                .is_some_and(|m| m.at_us < newest - KEPT_US)
        {
            book.moments.pop_front();
        }
    }

    /// Whether the picture of `at_us` need not wait any longer: what the camera saw then is known, isn't
    /// expected any more, or isn't coming. `held` is how long it has waited, by a clock that nobody sets.
    pub fn ready(&self, at_us: Us, held: Duration) -> bool {
        let book = self.lock();
        let lag = book.lag_us.unwrap_or(FIRST_LAG_US);
        book.feed != Feed::Working
            || book.moments.back().is_some_and(|m| m.at_us >= at_us)
            || held.as_micros() >= (lag + SPARE_US).min(MAX_WAIT_US) as u128
    }

    /// What was on the picture of `at_us`, of what the camera was at least `sure` of.
    pub fn at(&self, at_us: Us, sure: f32) -> Vec<(Rect, f32, ClassCode)> {
        let book = self.lock();
        let next = book.moments.partition_point(|m| m.at_us <= at_us);
        let before = next.checked_sub(1).and_then(|n| book.moments.get(n));
        let after = book
            .moments
            .get(next)
            .filter(|m| m.at_us - at_us <= NEXT_US);
        let since = before.map_or(Us::MAX, |m| at_us - m.at_us);
        let (nearest, other) = match (before, after) {
            (Some(before), Some(after)) if after.at_us - at_us < since => (after, Some(before)),
            (Some(before), after) => (before, after),
            (None, Some(after)) => (after, None),
            (None, None) => return Vec::new(),
        };
        let away = (at_us - nearest.at_us).abs();
        nearest
            .boxes
            .iter()
            .filter(|b| away <= b.holds_us && b.confidence >= sure)
            .map(|b| {
                let there = other.filter(|o| (o.at_us - nearest.at_us).abs() <= BETWEEN_US);
                let same =
                    there.and_then(|o| o.boxes.iter().find(|x| x.id.is_some() && x.id == b.id));
                let rect = match (same, other) {
                    (Some(same), Some(other)) => {
                        let part =
                            (at_us - nearest.at_us) as f32 / (other.at_us - nearest.at_us) as f32;
                        between(b.rect, same.rect, part)
                    }
                    _ => b.rect,
                };
                (rect, b.confidence, b.class)
            })
            .collect()
    }
}

/// The box `part` of the way from `a` to `b`.
fn between(a: Rect, b: Rect, part: f32) -> Rect {
    let mix = |a: f32, b: f32| a + (b - a) * part;
    Rect::new(mix(a.x, b.x), mix(a.y, b.y), mix(a.w, b.w), mix(a.h, b.h)).unwrap_or(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: i64, x: f32) -> SeenBox {
        SeenBox {
            id: Some(id),
            rect: Rect::new(x, 0.25, 0.125, 0.25).unwrap(),
            confidence: 0.8,
            class: 1,
            holds_us: HOLD_US,
        }
    }

    fn working(moments: impl IntoIterator<Item = (Us, Vec<SeenBox>)>) -> CameraBoxes {
        let boxes = CameraBoxes::default();
        boxes.set_feed(Feed::Working);
        for (at_ms, seen) in moments {
            let at_us = at_ms * MS;
            boxes.push(Moment { at_us, boxes: seen }, at_us + 200 * MS);
        }
        boxes
    }

    fn places(boxes: &CameraBoxes, at_ms: Us) -> Vec<f32> {
        let found = boxes.at(at_ms * MS, 0.5);
        found.iter().map(|(r, _, _)| r.x).collect()
    }

    /// Pictures between two moments have the box between them; a thing in one of them alone is on the pictures nearer to
    /// that one.
    #[test]
    fn boxes_follow_the_camera_between_its_moments() {
        let b = working([
            (1_000, vec![seen(1, 0.25)]),
            (1_200, vec![seen(1, 0.5), seen(2, 0.0)]),
        ]);
        assert_eq!(places(&b, 1_000), [0.25]);
        assert_eq!(places(&b, 1_050), [0.3125]);
        assert_eq!(places(&b, 1_150), [0.4375, 0.0]);
        assert_eq!(places(&b, 1_200), [0.5, 0.0]);
        assert!(b.at(1_000 * MS, 0.9).is_empty());
    }

    /// A camera that sends only changes: what it said last holds a while, what stands still holds for longer but not for
    /// ever, and a moment with nothing in it means that nothing is there.
    #[test]
    fn what_was_said_last_holds_and_what_stands_still_holds_on() {
        let still = SeenBox {
            holds_us: 900_000 * MS,
            ..seen(2, 0.75)
        };
        let b = working([(1_000, vec![seen(1, 0.25), still])]);
        assert_eq!(places(&b, 2_900), [0.25, 0.75]);
        assert_eq!(places(&b, 600_000), [0.75]);
        assert!(places(&b, 902_000).is_empty());
        b.push(
            Moment {
                at_us: 600_100 * MS,
                boxes: vec![],
            },
            600_200 * MS,
        );
        assert!(places(&b, 600_100).is_empty());
        assert!(places(&b, 700_000).is_empty());
        // Before it was there.
        assert_eq!(places(&b, 100), Vec::<f32>::new());
    }

    /// Something the camera has listed twice and never again is on the pictures at those two moments, not on every one after.
    #[test]
    fn what_has_only_just_appeared_isnt_repeated() {
        let new = |x| SeenBox {
            holds_us: HOLD_NEW_US,
            ..seen(1, x)
        };
        let b = working([(1_000, vec![new(0.25)]), (1_100, vec![new(0.5)])]);
        let looks = (0..40).filter(|n| !places(&b, 510 + n * 100).is_empty());
        assert_eq!(looks.count(), 2);
    }

    /// A picture waits for its boxes, for as long as they have been late when none come, and for nothing when the camera
    /// has stopped.
    #[test]
    fn a_picture_waits_as_long_as_boxes_have_been_late() {
        let b = CameraBoxes::default();
        let ready = |b: &CameraBoxes, at_ms: Us, held_ms: u64| {
            b.ready(at_ms * MS, Duration::from_millis(held_ms))
        };
        assert!(ready(&b, 0, 0));
        b.set_feed(Feed::Working);
        assert!(!ready(&b, 0, 499) && ready(&b, 0, 500));
        let b = working((0..200).map(|n| (n * 100, vec![])));
        assert!(ready(&b, 19_900, 0));
        assert!(!ready(&b, 20_000, 299) && ready(&b, 20_000, 300));
        b.push(
            Moment {
                at_us: 20_000 * MS,
                boxes: vec![],
            },
            99_000 * MS,
        );
        assert!(ready(&b, 20_100, 1_000), "never longer than a second");
        b.set_feed(Feed::Failed);
        assert!(ready(&b, 30_000, 0));
    }

    /// Moments come late and in any order, and only so many are kept.
    #[test]
    fn moments_are_kept_in_order_and_let_go() {
        let b = working([
            (2_000, vec![seen(1, 0.5)]),
            (1_000, vec![seen(1, 0.0)]),
            (1_500, vec![seen(1, 0.25)]),
        ]);
        assert_eq!(places(&b, 1_250), [0.125]);
        for n in 0..5_000 {
            b.push(
                Moment {
                    at_us: 3_000 * MS + n,
                    boxes: vec![],
                },
                3_000 * MS,
            );
        }
        assert_eq!(b.lock().moments.len(), MAX_MOMENTS);
        b.push(
            Moment {
                at_us: 60_000 * MS,
                boxes: vec![],
            },
            60_000 * MS,
        );
        assert_eq!(b.lock().moments.len(), 2);
    }
}
