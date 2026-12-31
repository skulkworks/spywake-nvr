//! SQLite storage, sample chunk codec, write batcher and crash recovery for analysis data.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// What reached an area drawn on the picture, and when.
pub mod area;
/// Write-operation batching by age and count.
pub mod batcher;
/// Binary encoding and decoding of track sample chunks.
pub mod codec;
/// A camera's day, with everything its events were made from.
pub mod day;
/// Error types returned by the analysis store.
pub mod error;
/// Events found later in kept video, and taking them away again.
pub mod later;
/// The running record of movement: where each camera's picture moved, second by second.
pub mod movement;
/// Append-only image pack files, sealing, startup repair and image reads.
pub mod packs;
/// Read queries over tracks, samples, incidents and activity.
pub mod query;
/// Moving the image packs to another directory.
pub mod relocate;
/// Removal of a deleted camera's analysis data.
pub mod remove;
/// Footage-following retention and preview storage caps.
pub mod retain;
/// Vectors of events' pictures, for search in words and Find similar.
pub mod search;
/// Writer connection, reader handle, schema setup and crash recovery.
pub mod store;
/// Dedicated store for full-size timed stills.
pub mod timed;
/// Stored row types and write operations.
pub mod types;
/// The image directory's identity: whether it is the one the store wrote its pictures to.
pub mod volume;

pub use area::*;
pub use batcher::*;
pub use codec::*;
pub use day::*;
pub use error::*;
pub use later::*;
pub use movement::*;
pub use packs::*;
pub use query::*;
pub use relocate::*;
pub use remove::*;
pub use retain::*;
pub use search::*;
pub use store::*;
pub use timed::*;
pub use types::*;
pub use volume::*;
