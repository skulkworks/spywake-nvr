use thiserror::Error;

/// Errors returned when geometry values or cell masks fail validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum GeomError {
    /// A coordinate or dimension is `NaN` or infinite.
    #[error("value is not finite")]
    NotFinite,
    /// A coordinate lies outside the unit interval `0..=1`.
    #[error("value outside 0..=1")]
    OutOfRange,
    /// A box has no positive area after clipping to the unit square.
    #[error("box has no area")]
    Empty,
    /// A polygon has fewer than three vertices.
    #[error("polygon needs at least 3 points")]
    TooFewPoints,
    /// A polygon has more than 64 vertices.
    #[error("polygon has more than 64 points")]
    TooManyPoints,
    /// Two non-adjacent polygon edges cross or touch.
    #[error("polygon edges cross")]
    SelfIntersecting,
    /// A polygon has an area smaller than `0.0001`.
    #[error("polygon area below 0.0001")]
    TooSmall,
    /// Serialised cell mask bytes have the wrong length or non-zero padding bits.
    #[error("cell mask bytes do not match its size")]
    BadMaskBytes,
}
