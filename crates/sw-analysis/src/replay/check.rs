//! A video check: stored footage looked at again with a camera's settings as saved and with a change, side by side, to
//! say what the change does to a time that has been.
//!
//! Each side is a whole [`CameraStep`], so what counts as an event is decided by the code that decides it live. Both are
//! given the same decoded pictures, and a picture both want looked at goes to the detector once. Nothing is written: what
//! is found goes to the [`Host`], which also says when the detector may be used.
//!
//! The two sides are compared with each other and never with the live run. A check looks at every picture it asks about,
//! where live detection drops some when it is behind, and it begins cold, so with nothing changed at all it finds a few
//! events more and a few less than were found live.

use sw_geom::{ClassCode, Rect, Us};
use sw_incident::{IncidentEvent, IncidentState};
use sw_motion::{Luma, MotionError};
use sw_track::report::{EndReason, ReportOut};
use sw_vision::{Decoder, Picture, Still, StillEncoder};
use uuid::Uuid;

use super::Footage;
use super::feed::{Feed, Watch};
use crate::camera::{CameraConfig, CameraStep, SnapshotAsk, StepOut};
use crate::outputs::{SNAPSHOT_QUALITY, subject};

/// The widest picture kept of an event.
const STILL_WIDTH: u16 = 320;

/// The detector's boxes on one picture: where, how sure, and the class.
pub type Boxes = Vec<(Rect, f32, ClassCode)>;

/// One way of looking at the footage.
pub struct Side {
    /// The camera's settings.
    pub config: CameraConfig,
    /// Which of the host's detectors it uses.
    pub detector: usize,
}

/// Why a check ended before its footage did.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Halt {
    /// The host said so.
    #[error("stopped")]
    Stopped,
    /// The footage, the detector or the settings failed.
    #[error("{0}")]
    Failed(String),
}

impl From<MotionError> for Halt {
    fn from(e: MotionError) -> Halt {
        Halt::Failed(e.to_string())
    }
}

/// What a check runs with, and where what it finds goes.
pub trait Host {
    /// Asked before each piece of footage is read: an error ends the check. It may wait.
    fn go_on(&mut self) -> Result<(), Halt>;
    /// Everything detector `detector` finds on `picture`, however unsure, once it may be used.
    fn detect(&mut self, detector: usize, picture: &Picture) -> Result<Boxes, Halt>;
    /// A picture was looked at. The time between it and the one at `after_us` is covered; `None` begins a new stretch.
    fn looked(&mut self, at_us: Us, after_us: Option<Us>);
    /// Side `side` would keep this picture for the event `ask` names, better than any before it.
    fn picture(&mut self, side: usize, ask: &SnapshotAsk, picture: &Picture);
    /// What became of side `side`'s tracks at a picture, told before the events it leads to.
    fn told(&mut self, _side: usize, _report: &ReportOut) {}
    /// An event with something recognised began for side `side`.
    fn opened(&mut self, side: usize, start_us: Us);
    /// An event of side `side` is over.
    fn found(&mut self, side: usize, event: IncidentState);
}

/// Looks at `footage` from `start_us` to `end_us` (excluded) with every side, until its end or an error.
pub fn check(
    footage: Box<dyn Footage>,
    decoder: Box<dyn Decoder>,
    (start_us, end_us): (Us, Us),
    sides: Vec<Side>,
    host: &mut dyn Host,
) -> Result<(), Halt> {
    let mut eyes = Eyes {
        sides: Vec::with_capacity(sides.len()),
        host,
        halt: None,
        before_us: None,
    };
    for side in sides {
        eyes.sides.push(Eye {
            min_confidence: side.config.tracker.min_confidence,
            detector: side.detector,
            step: CameraStep::new(side.config)?,
        });
    }
    let mut feed = Feed::new(footage, decoder, false, start_us, end_us);
    loop {
        eyes.host.go_on()?;
        let more = feed.step(&mut eyes).map_err(Halt::Failed)?;
        if let Some(halt) = eyes.halt.take() {
            return Err(halt);
        }
        if !more {
            break;
        }
    }
    feed.run_out(&mut eyes);
    let last_us = feed.last_us().unwrap_or(start_us);
    for n in 0..eyes.sides.len() {
        let out = eyes.sides[n].step.end(last_us, EndReason::ServerRestart);
        eyes.pass_on(n, out, None);
    }
    Ok(())
}

struct Eye {
    step: CameraStep,
    min_confidence: f32,
    detector: usize,
}

struct Eyes<'a> {
    sides: Vec<Eye>,
    host: &'a mut dyn Host,
    halt: Option<Halt>,
    /// The last picture looked at, unless something broke since.
    before_us: Option<Us>,
}

impl Eyes<'_> {
    fn pass_on(&mut self, side: usize, out: StepOut, picture: Option<&Picture>) {
        self.host.told(side, &out.report);
        if let (Some(ask), Some(picture)) = (&out.snapshot, picture) {
            self.host.picture(side, ask, picture);
        }
        for event in out.incidents {
            match event {
                IncidentEvent::Opened(state) => {
                    self.host.opened(side, state.activity_start_us);
                }
                IncidentEvent::Closed(state) | IncidentEvent::Motion(state) => {
                    self.host.found(side, state);
                }
                _ => {}
            }
        }
    }

    fn look(&mut self, picture: &Picture, lost: bool) -> Result<bool, Halt> {
        let at_us = picture.at_us();
        let mut asked: Vec<(usize, Boxes)> = Vec::new();
        for n in 0..self.sides.len() {
            let eye = &mut self.sides[n];
            if lost {
                eye.step.pictures_lost();
            }
            let out = picture.with_luma(|data, width, height, stride| {
                let luma = Luma {
                    data,
                    width,
                    height,
                    stride,
                };
                eye.step.picture(at_us, luma, &mut Uuid::new_v4)
            });
            // Refused by one it is refused by all: only the picture's size decides.
            let Ok(out) = out else {
                return Ok(false);
            };
            self.pass_on(n, out.step, Some(picture));
            let Some(ticket) = out.ticket else {
                continue;
            };
            let detector = self.sides[n].detector;
            if !asked.iter().any(|(d, _)| *d == detector) {
                asked.push((detector, self.host.detect(detector, picture)?));
            }
            let eye = &mut self.sides[n];
            let boxes = asked
                .iter()
                .filter(|(d, _)| *d == detector)
                .flat_map(|(_, boxes)| boxes)
                .filter(|(_, confidence, _)| *confidence >= eye.min_confidence)
                .copied()
                .collect();
            let out = eye.step.detections(&ticket, boxes, &mut Uuid::new_v4);
            self.pass_on(n, out, Some(picture));
        }
        self.host.looked(at_us, self.before_us.replace(at_us));
        Ok(true)
    }
}

impl Watch for Eyes<'_> {
    fn picture(&mut self, picture: Picture, _native: Option<Picture>, lost: bool) -> bool {
        self.look(&picture, lost).unwrap_or_else(|halt| {
            self.halt = Some(halt);
            false
        })
    }

    fn stall(&mut self, at_us: Us) {
        self.before_us = None;
        for n in 0..self.sides.len() {
            let out = self.sides[n].step.stall(at_us);
            self.pass_on(n, out, None);
        }
    }

    fn source_boundary(&mut self) {
        for eye in &mut self.sides {
            eye.step.source_boundary();
        }
    }

    fn broke(&mut self) {
        self.before_us = None;
    }
}

/// Where the subject of the event `ask` names is on `picture`, as a stored event's is cut: around those that are active, or
/// else all of them.
pub(super) fn subject_of(ask: &SnapshotAsk, picture: &Picture) -> Option<subject::Crop> {
    let of = |active: bool| -> Vec<Rect> {
        let boxes = ask.boxes.iter().filter(|b| b.active || !active);
        boxes.map(|b| b.rect).collect()
    };
    let boxes = match (of(true), ask.motion) {
        (active, None) if active.is_empty() => of(false),
        (active, _) if !active.is_empty() => active,
        (_, motion) => motion.into_iter().collect(),
    };
    subject::subject_crop(&boxes, picture.width(), picture.height(), picture.aspect())
}

/// The picture to keep of the event `ask` names: cut to its subject as a stored event's is, or whole.
pub fn still(
    ask: &SnapshotAsk,
    picture: &Picture,
    encoder: &mut dyn StillEncoder,
) -> Option<Still> {
    subject_of(ask, picture)
        .and_then(|crop| {
            let cut = subject::cut(picture, crop)?;
            encoder
                .encode(&cut, crop.encode_width(), SNAPSHOT_QUALITY)
                .ok()
        })
        .or_else(|| {
            let width = STILL_WIDTH.min(picture.width());
            encoder.encode(picture, width, SNAPSHOT_QUALITY).ok()
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::super::tests::{SEC, config, decoder, factory, footage, seen, times, units};
    use super::*;
    use crate::outputs::tests::T0;

    struct Notes {
        detector: crate::runtime::LoadedDetector,
        asked: Vec<Us>,
        found: Vec<(usize, IncidentState)>,
        looked_us: Us,
        pictures: [usize; 2],
        /// Stops after so many detections.
        stop_after: usize,
    }

    impl Host for Notes {
        fn go_on(&mut self) -> Result<(), Halt> {
            Ok(())
        }
        fn detect(&mut self, _detector: usize, picture: &Picture) -> Result<Boxes, Halt> {
            if self.asked.len() >= self.stop_after {
                return Err(Halt::Stopped);
            }
            self.asked.push(picture.at_us());
            let raw = self.detector.detector.detect(picture).unwrap();
            Ok(self.detector.classes.apply(&raw, 0.0))
        }
        fn looked(&mut self, at_us: Us, after_us: Option<Us>) {
            self.looked_us += after_us.map_or(0, |a| at_us - a);
        }
        fn picture(&mut self, side: usize, ask: &SnapshotAsk, picture: &Picture) {
            assert_eq!(ask.at_us, picture.at_us());
            self.pictures[side] += 1;
        }
        fn opened(&mut self, _side: usize, _start_us: Us) {}
        fn found(&mut self, side: usize, event: IncidentState) {
            self.found.push((side, event));
        }
    }

    fn run(stop_after: usize) -> (Result<(), Halt>, Notes) {
        let mut notes = Notes {
            detector: factory(Arc::new(seen), Duration::ZERO)().unwrap(),
            asked: vec![],
            found: vec![],
            looked_us: 0,
            pictures: [0; 2],
            stop_after,
        };
        let saved = config("gate");
        // The fake detector is 80% sure.
        let mut changed = saved.clone();
        changed.tracker.strong = 0.9;
        let sides = [saved, changed].map(|config| Side {
            config,
            detector: 0,
        });
        let ended = check(
            footage(&units(&times(60 * SEC, None))),
            decoder(),
            (T0, T0 + 60 * SEC),
            sides.into(),
            &mut notes,
        );
        (ended, notes)
    }

    #[test]
    fn both_sides_see_the_same_pictures_and_each_is_looked_at_once() {
        let (ended, notes) = run(usize::MAX);
        assert_eq!(ended, Ok(()));
        let mut once = notes.asked.clone();
        once.dedup();
        assert_eq!(once.len(), notes.asked.len());
        // As saved, the person who walked across is an event, with a picture. At 90% nobody is there.
        let people = |side| {
            let of = notes.found.iter().filter(|(s, _)| *s == side);
            of.filter(|(_, e)| !e.tracks.is_empty()).count()
        };
        assert_eq!((people(0), people(1)), (1, 0));
        assert!(notes.pictures[0] > 0);
        assert!((58 * SEC..=60 * SEC).contains(&notes.looked_us));
    }

    #[test]
    fn a_stop_is_within_one_detection() {
        let (ended, notes) = run(5);
        assert_eq!(ended, Err(Halt::Stopped));
        assert_eq!(notes.asked.len(), 5);
    }
}
