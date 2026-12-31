//! Error types for video decoding, object detection, still encoding, and model package loading.

/// Errors returned by vision components and model package loaders.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum VisionError {
    /// Decoder has not yet received a key picture to begin output.
    #[error("waiting for a key picture")]
    NeedKey,
    /// Input stream contains reordered pictures, which analysis does not accept.
    #[error("stream reorders pictures")]
    Reordered,
    /// Codec, parameter, or option is not supported.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Detector model is not loaded.
    #[error("model not loaded: {0}")]
    NotLoaded(String),
    /// General runtime failure.
    #[error("{0}")]
    Failed(String),
    /// Picture dimensions, plane byte lengths, or aspect ratio are invalid.
    #[error("bad picture geometry")]
    BadGeometry,
    /// Model package files are missing, unreadable, or malformed.
    #[error("bad model package: {0}")]
    BadPackage(String),
    /// Recomputed hash over `classes.toml` and `model.mlmodelc/` does not match `manifest.json`.
    #[error("model package hash mismatch")]
    HashMismatch,
    /// Model licence is not in [`crate::ALLOWED_LICENCES`].
    #[error("licence not allowed: {0}")]
    Licence(String),
}
