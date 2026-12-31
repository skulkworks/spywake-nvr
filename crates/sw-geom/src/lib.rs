//! Picture geometry, cell masks, 16-bit wire quantising, and object class codes.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod class;
mod error;
mod mask;
mod polygon;
mod quant;
mod rect;

pub use class::{
    ANIMAL, BICYCLE, CYCLIST, ClassCode, ClassEntry, MOTORCYCLE, MOTORCYCLIST, PERSON, UNKNOWN,
    VEHICLE, builtin_classes, counted_under, is_builtin_class, is_rider, is_species,
    list_covers_class, parent, rider_of, same_parent,
};
pub use error::GeomError;
pub use mask::CellMask;
pub use polygon::{Polygon, aspect_distance, first_crossing};
pub use quant::{dequantise, quantise};
pub use rect::{Point, Rect};

/// Time in microseconds.
pub type Us = i64;
