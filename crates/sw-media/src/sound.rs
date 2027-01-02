//! Encoded sound, as a camera sends it.
use bytes::Bytes;
use std::sync::Arc;

/// The kinds of sound taken from a camera, passed on as they come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundCodec {
    /// AAC-LC access units without framing.
    Aac,
    /// G.711 µ-law.
    Ulaw,
    /// G.711 A-law.
    Alaw,
    /// Opus packets.
    Opus,
}
/// What a decoder needs to know, shared by the blocks it is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundFormat {
    /// Codec.
    pub codec: SoundCodec,
    /// Samples a second.
    pub rate: u32,
    /// Channels, 1 or 2.
    pub channels: u8,
    /// AAC's AudioSpecificConfig, otherwise empty.
    pub config: Bytes,
}
/// One block of sound. Cloning shares its bytes.
#[derive(Clone, Debug)]
pub struct SoundUnit {
    /// The bytes the camera sent.
    pub data: Bytes,
    /// Its format.
    pub format: Arc<SoundFormat>,
    /// When its first sample was heard, on the clock of the stream's pictures.
    pub wall_us: i64,
    /// How long it lasts.
    pub duration_us: u32,
    /// Monotonic per stream, across reconnects. Packets lost on the way leave a gap in it.
    pub sequence: u64,
}
