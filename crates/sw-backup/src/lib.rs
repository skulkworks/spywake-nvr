//! Copies of events kept somewhere else: what waits, what was copied, and a folder on another
//! disk or a network drive that takes copies.
//!
//! - [`queue`]: `backup.sqlite`, one row for each event and place and one for each stored file.
//! - [`folder`]: the folder the server makes for itself inside the one the owner chose, and everything done in it.
//! - [`place`]: a place's turns: clear old copies, make room, copy the newest event that waits.
//! - [`names`]: what folders are called.
//! - [`online`]: the owner's own bucket in a store that speaks S3 ([`s3`]), with every file locked ([`age`]) and videos in
//!   parts ([`mp4`]).
//! - [`fetch`]: gets copies back out of a bucket as ordinary files.
//!
//! Everything that touches the disk may wait on it for minutes, so a place has a process of its own ([`helper`]), which shares
//! only the queue's database with the server.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod age;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod fake_store;
pub mod fault;
pub mod fetch;
pub mod folder;
pub mod helper;
pub mod mp4;
pub mod names;
pub mod online;
pub mod place;
pub mod queue;
pub mod s3;

pub use fault::Fault;
pub use folder::{Draft, Files, Folder};
pub use place::{Place, Prepared, Ready, Source, Turn};
pub use queue::{Copy, Queue, StoredFile};
