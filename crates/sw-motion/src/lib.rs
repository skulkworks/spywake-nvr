//! Motion detection on reduced 80x45 luma grids.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Motion detector, luma reduction, and camera motion masks.
pub mod motion;

/// The clutter filter that decides which motion counts as something moving through the scene.
pub mod clutter;

/// Left-object and object-removed detection on watched zones.
pub mod left;

pub use clutter::Clutter;
pub use left::*;
pub use motion::*;
