//! Synchronous per-camera analysis step combining motion, cadence, tracking, reporting, and incidents, and the
//! runtime of threads and queues around it.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Per-camera analysis step, configuration, and detection core.
pub mod camera;

pub use camera::*;

/// What a camera that detects by itself says it sees.
pub mod boxes;

mod missing;

/// Native-resolution tiles of the main stream: where they go, and one list of boxes from them and the full picture.
pub mod tiles;

/// The runtime around the step: bus readers, camera threads, detector workers, track buses and health.
pub mod runtime;

/// The runtime's outputs: the writer, the image thread, the mirror publisher and the incident notices.
pub mod outputs;

/// The replay command's pipeline: stored footage through the step into a `replay` run, and the comparison with
/// the live run.
pub mod replay;
