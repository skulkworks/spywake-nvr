//! A version of a recorded clip that every browser plays: H.264, at most 1080p. Made only for a clip that is sent with a link.
//! What makes it is the computer's own encoder, so the server binary brings it, as it does for enhanced pictures.
use std::{io, io::Write};
use sw_media::{Recorded, SoundTrack};
use tokio_util::sync::CancellationToken;

/// The most pixels of the long side.
pub const PLAYABLE_LONG: u16 = 1920;
/// The most pixels of the short side.
pub const PLAYABLE_SHORT: u16 = 1080;
/// The most pictures a second.
pub const PLAYABLE_FPS: u32 = 30;
/// About how many bits a second.
pub const PLAYABLE_BITS: u32 = 4_000_000;

/// What was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playable {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// The pictures' codec as browsers ask for it: `avc1.640028`.
    pub codec: String,
    /// From the first picture to the end of the last one.
    pub duration_us: u64,
}

/// Why there is none.
#[derive(Debug, thiserror::Error)]
pub enum PlayableError {
    /// This computer has no encoder for it, now or ever: only the original is sent.
    #[error("no encoder")]
    Unsupported,
    /// Nobody wants it any more.
    #[error("cancelled")]
    Cancelled,
    /// Reading the recording or writing the file failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The decoder or the encoder gave up.
    #[error("{0}")]
    Failed(String),
}

/// Makes that version.
pub trait PlayableMaker: Send + Sync {
    /// Whether this computer can. Asked before anything is offered, so it must be quick and may be remembered.
    fn available(&self) -> bool;

    /// Reads the recording, its pictures in the order they were decoded and the first one a key picture, and writes one
    /// fragmented MP4: `ftyp` and `moov` first, then fragments of at most 2 seconds that each begin with a key picture. Times
    /// begin at 0 and keep the recording's own spacing; a gap in it is closed. With `sound` the file has that track, and the
    /// recording's sound in it as it comes, each part of it behind the pictures it was heard with. Blocking: called on a
    /// thread of its own, one at a time, and it gives way to everything live.
    fn make(
        &self,
        recording: &mut dyn Iterator<Item = io::Result<Recorded>>,
        sound: Option<&SoundTrack>,
        out: &mut dyn Write,
        cancel: &CancellationToken,
    ) -> Result<Playable, PlayableError>;
}
