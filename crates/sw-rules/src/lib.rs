//! Notification rule matching and notification building for analysis incidents.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod matcher;
pub mod notify;
pub mod types;

pub use matcher::*;
pub use notify::*;
pub use types::*;

#[cfg(test)]
mod tests;
