//! Object tracker core and track reporting for the analysis pipeline.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod animal;
mod looks;
mod one_object;
pub mod report;
pub mod rider;
pub mod tracker;

pub use one_object::OneObject;
pub use report::*;
pub use rider::*;
pub use tracker::*;
