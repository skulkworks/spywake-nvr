//! Detector scheduling cadence and shared detector queue.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Per-camera detector cadence schedules, follow-up bursts, and tickets.
pub mod cadence;
/// The interval every camera keeps between runs when the detector can't keep up.
pub mod pace;
/// Shared per-camera detector job queue with priority, round-robin, and staleness expiry.
pub mod queue;
/// When work that can wait may use what the detector runs on.
pub mod spare;

pub use cadence::*;
pub use pace::*;
pub use queue::*;
pub use spare::*;
