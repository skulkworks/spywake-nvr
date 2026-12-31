//! A camera's day worked out again from what is stored of it, with something changed.
//!
//! Nothing here decides what an event, a zone or an alert is. Tracks are grouped by [`sw_incident::Incidents`], a zone is
//! entered by [`sw_track::report::zones_entered`] and an alert is matched by [`sw_rules::Matcher`], all as they run live.
//! This crate only works out what those were told while the day was live: which tracks were there at each detector run,
//! and which of them counted.
//!
//! It reads no video and starts no detector, so from the tracks it can only take away or sort what was found; what a look
//! at the video itself says ([`video`]) is told apart here too. What the store doesn't say
//! (a track's first sighting, most sightings of something standing still, what the tracker would have made of a gap) is
//! taken both ways round ([`Unknown`]), and an event the two disagree about is one that might go.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod alerts;
mod group;
pub mod later;
mod motion;
mod verdict;
pub mod video;

pub use alerts::{Alert, alerts};
pub use group::{Day, Event, How, Track, Unknown, regroup};
pub use motion::motion_under;
pub use verdict::{Verdict, bottom_centre, place, verdicts};
