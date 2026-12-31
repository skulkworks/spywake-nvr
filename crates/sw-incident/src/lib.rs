//! Incident grouping, recording cues, motion-only incidents, snapshot choice, and preview cadence.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod camera;
pub mod group;
pub use group::*;
pub mod pick;
pub use pick::*;
pub mod record;
pub use record::*;
