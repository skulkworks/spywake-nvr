//! Core traits and data structures for decoding, object detection, and still encoding.

use crate::{Picture, VisionError};
use sw_geom::Rect;

/// Identifying metadata for a loaded detection model and its active compute policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    /// Model name (for example `"rf-detr-small"`).
    pub name: String,
    /// Model package version (for example `"2026.12.1"`).
    pub version: String,
    /// Model family selecting the output decoder (for example `"rf-detr"`).
    pub family: String,
    /// Square model input side in pixels.
    pub input: u32,
    /// Compute policy selected by the server (`"gpu"`, `"ane"`, or `"all"`).
    pub compute: String,
    /// SPDX licence identifier.
    pub licence: String,
    /// Lowercase hex SHA-256 of `classes.toml` and the model's files ([`crate::PackageForm`]).
    pub package_sha256: String,
}

impl ModelInfo {
    /// Returns the combined model identifier `name@version`.
    pub fn id(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

/// One raw detection emitted by a [`Detector`] before class mapping and thresholding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawDetection {
    /// Bounding box in normalised picture coordinates.
    pub rect: Rect,
    /// Model confidence score (0.0 to 1.0 from a well-behaved model; `ClassMap::apply` drops non-finite values).
    pub confidence: f32,
    /// Raw model-specific label index.
    pub label: u32,
}

/// An encoded still image produced by a [`StillEncoder`].
#[derive(Clone, Debug, PartialEq)]
pub struct Still {
    /// Output width in pixels.
    pub width: u16,
    /// Output height in pixels.
    pub height: u16,
    /// MIME media type of `bytes`.
    pub media_type: &'static str,
    /// Encoded image payload.
    pub bytes: Vec<u8>,
}

/// Decodes encoded camera access units into analysis pictures.
pub trait Decoder: Send {
    /// One access unit in, at most one 640×360 analysis picture out (scaled to the display aspect).
    fn decode(&mut self, unit: &sw_media::AccessUnit) -> Result<Option<Picture>, VisionError>;
    /// One access unit in, at most one analysis picture and its unscaled native picture when available.
    ///
    /// Analysis calls it, live and in a replay, only for a camera with native tiles, which are cut from the native
    /// picture without copying it; every other camera uses [`decode`](Self::decode). The native picture is the
    /// decoder's own buffer: the caller lets it go as soon as it knows the picture has no detector run.
    fn decode_with_native(
        &mut self,
        unit: &sw_media::AccessUnit,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        Ok(self.decode(unit)?.map(|p| (p, None)))
    }
    /// Clears any decoder state so decoding can resume cleanly at the next key picture.
    fn reset(&mut self);
}

/// What a detector runs on, where the server finds that out by itself (Linux).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// On a graphics card; otherwise on the processor.
    pub card: bool,
    /// The card's or the processor's name.
    pub name: String,
    /// Why it isn't on a card, in plain words; `None` when it is.
    pub reason: Option<String>,
}

/// Runs object detection over analysis pictures.
pub trait Detector: Send {
    /// Metadata describing the loaded model and compute policy.
    fn model(&self) -> &ModelInfo;
    /// What it runs on, from a detector that found that out itself; `None` from one that runs where it was told to.
    fn place(&self) -> Option<&Place> {
        None
    }
    /// Runs detection on `picture` and returns raw detections before class mapping.
    ///
    /// `detect` blocks the calling thread until it finishes, so a caller on an async runtime runs
    /// it on a dedicated thread or in `spawn_blocking`.
    fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError>;
}

/// Encodes analysis pictures into scaled still images.
pub trait StillEncoder: Send {
    /// Scales to `width` (height from the picture's aspect, even) and encodes at `quality` `0..=100`.
    fn encode(&mut self, picture: &Picture, width: u16, quality: u8) -> Result<Still, VisionError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_info_id_formats_name_and_version() {
        let info = ModelInfo {
            name: "rf-detr-small".to_string(),
            version: "2026.12.1".to_string(),
            family: "rf-detr".to_string(),
            input: 512,
            compute: "gpu".to_string(),
            licence: "Apache-2.0".to_string(),
            package_sha256: "0".repeat(64),
        };
        assert_eq!(info.id(), "rf-detr-small@2026.12.1");
    }
}
