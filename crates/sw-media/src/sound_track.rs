//! Sound on its way into an MP4 beside pictures.
use crate::AccessUnit;
use bytes::Bytes;

/// What the beginning of an MP4 says of its sound track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundTrack {
    /// The sample entry, a whole box.
    pub entry: Bytes,
    /// Ticks a second, which are samples.
    pub rate: u32,
    /// As browsers ask for it: `mp4a.40.2`, `opus` or `flac`.
    pub codec: String,
}

/// One block as it stands in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundSample {
    /// Its bytes.
    pub data: Bytes,
    /// How long it lasts, in the track's ticks.
    pub ticks: u32,
}

/// Blocks that follow each other without a break.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundRun {
    /// The samples before it in the file, which is its time there.
    pub at: u64,
    /// The same in microseconds.
    pub at_us: i64,
    /// Samples a second.
    pub rate: u32,
    /// The blocks, never none.
    pub samples: Vec<SoundSample>,
}

/// What a recording that is read once has in it, in the order of time. Sound comes after the picture it begins with.
#[derive(Clone, Debug)]
pub enum Recorded {
    /// A stretch without a gap begins with the next picture. From here on the pictures' times are those in the file the sound
    /// was laid out for: they begin at 0, and nothing is missing between them.
    Begins,
    /// The next picture, in the order it is decoded in.
    Picture(AccessUnit),
    /// Sound beside the pictures.
    Sound(SoundRun),
}
