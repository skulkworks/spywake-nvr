//! Encoded video shared by ingest, recording and live consumers.
#![deny(missing_docs)]

mod sound;
pub use sound::{SoundCodec, SoundFormat, SoundUnit};
mod sound_track;
pub use sound_track::{Recorded, SoundRun, SoundSample, SoundTrack};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

/// The two independently configured video streams of a camera.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    /// Full-resolution stream.
    Main,
    /// Secondary stream.
    Sub,
}

impl fmt::Display for StreamKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Main => "main",
            Self::Sub => "sub",
        })
    }
}

/// A camera identifier safe to use as a single archive directory component.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct StreamKey {
    camera: Arc<str>,
    kind: StreamKind,
}

/// Invalid camera identifier.
#[derive(Debug, thiserror::Error)]
#[error(
    "camera ID must contain 1–128 ASCII letters, digits, underscores or hyphens and cannot be quarantine"
)]
pub struct InvalidCamera;

impl StreamKey {
    /// Validate a camera ID and pair it with a stream.
    pub fn new(camera: &str, kind: StreamKind) -> Result<Self, InvalidCamera> {
        if camera.is_empty()
            || camera.len() > 128
            || camera.eq_ignore_ascii_case("quarantine")
            || !camera
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(InvalidCamera);
        }
        Ok(Self {
            camera: camera.into(),
            kind,
        })
    }
    /// Configured camera ID.
    pub fn camera(&self) -> &str {
        &self.camera
    }
    /// Stream selection.
    pub fn kind(&self) -> StreamKind {
        self.kind
    }
}

impl fmt::Display for StreamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.camera, self.kind)
    }
}

/// Video encoding. Payloads use MP4 length-prefixed NAL units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Codec {
    /// AVC.
    H264,
    /// HEVC.
    H265,
}

/// Active decoder configuration, shared until the encoder changes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Parameters {
    /// Codec of the encoded pictures.
    pub codec: Codec,
    /// Complete avc1 or hvc1 sample entry, including decoder parameter sets.
    pub sample_entry: Bytes,
    /// Encoded width.
    pub width: u16,
    /// Encoded height.
    pub height: u16,
}

/// One encoded picture. Cloning shares its media bytes.
#[derive(Debug)]
pub struct AccessUnit {
    /// Original length-prefixed picture data.
    pub data: Bytes,
    /// Decoder configuration for this picture.
    pub parameters: Arc<Parameters>,
    /// True for an independently decodable picture.
    pub key: bool,
    /// Server timeline in Unix microseconds.
    pub wall_us: i64,
    /// Server time the picture arrived, in Unix microseconds, before slewing onto the
    /// server timeline. It is not written to disk: recorded pictures read back carry
    /// `wall_us` here.
    pub arrival_us: i64,
    /// Extended camera RTP time, in 90 kHz ticks.
    pub camera_tick: i64,
    /// Monotonic per-stream sequence, including across reconnects.
    pub sequence: u64,
    /// Estimated duration of the terminal sample when no next sample exists.
    pub nominal_ticks: u32,
}

#[cfg(feature = "test-fixtures")]
thread_local! {
    static ACCESS_UNIT_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Clone for AccessUnit {
    fn clone(&self) -> Self {
        #[cfg(feature = "test-fixtures")]
        ACCESS_UNIT_CLONES.with(|c| c.set(c.get() + 1));
        Self {
            data: self.data.clone(),
            parameters: self.parameters.clone(),
            key: self.key,
            wall_us: self.wall_us,
            arrival_us: self.arrival_us,
            camera_tick: self.camera_tick,
            sequence: self.sequence,
            nominal_ticks: self.nominal_ticks,
        }
    }
}

/// Number of [`AccessUnit::clone`] calls performed on the current thread so far (test fixtures only).
#[cfg(feature = "test-fixtures")]
pub fn access_unit_clones() -> usize {
    ACCESS_UNIT_CLONES.with(std::cell::Cell::get)
}

/// Per-stream byte bound for the recent-picture pre-roll buffer: 56 MiB.
///
/// Holds the longest real keyframe gap measured (08:25:08 to 08:28:47, 219 s, about 54.6 MB with
/// headers), while keeping the 18-stream worst case (18 × 56 MiB = 1,008 MiB) under 1 GiB without a shared pool.
pub const MAX_STREAM_BYTES: usize = 56 * 1024 * 1024;

/// Maximum number of pictures sent in one live join prefix.
///
/// Half the web client's `LIVE_QUEUE_MAX` (512), so the prefix plus live pictures arriving while it decodes stay under
/// the client's queue limit.
pub const MAX_LIVE_PREFIX_FRAMES: usize = 256;

/// Bytes charged for one retained or queued [`AccessUnit`]: its encoded payload plus its header, so a stream of tiny
/// pictures cannot bypass a byte bound.
pub const fn access_unit_bytes(payload_len: usize) -> usize {
    payload_len.saturating_add(std::mem::size_of::<AccessUnit>())
}

/// Input accepted by a consumer attached to one stream.
pub trait UnitSink {
    /// Consumer-specific delivery error.
    type Error;
    /// Deliver a picture without waiting for a downstream disk or network write.
    fn push(&self, unit: AccessUnit) -> Result<(), Self::Error>;
}

/// A keyframe-aligned snapshot and its continuation from the same stream.
pub trait UnitSource {
    /// Subscription type supplied by this source.
    type Subscription;
    /// Atomically join the stream.
    fn subscribe(&self) -> Self::Subscription;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_components() {
        for id in ["", "../a", "a/b", "Quarantine", ".vol"] {
            assert!(StreamKey::new(id, StreamKind::Main).is_err());
        }
        assert_eq!(
            StreamKey::new("north-2", StreamKind::Sub)
                .unwrap()
                .to_string(),
            "north-2/sub"
        );
    }
    #[test]
    fn a_copied_picture_keeps_its_arrival_time_apart_from_its_timeline() {
        let unit = AccessUnit {
            data: Bytes::from_static(b"picture"),
            parameters: Arc::new(Parameters {
                codec: Codec::H264,
                sample_entry: Bytes::new(),
                width: 640,
                height: 360,
            }),
            key: true,
            wall_us: 1_000_000,
            arrival_us: 1_000_640,
            camera_tick: 90_000,
            sequence: 1,
            nominal_ticks: 4500,
        };
        let copy = unit.clone();
        assert_eq!((copy.wall_us, copy.arrival_us), (1_000_000, 1_000_640));
        assert_eq!(copy.data.as_ptr(), unit.data.as_ptr());
    }
}
