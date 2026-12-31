//! What becomes of somebody's voice before a camera's speaker plays it: it is made about as loud as a camera takes
//! ([`Voice`]) and put into the camera's own format ([`Encoder`]). And the short [`tone`] that goes before it.
//!
//! Everything comes in as 16-bit PCM at [`RATE`] in one channel, whatever the camera wants.
#![warn(missing_docs)]

#[cfg(target_os = "macos")]
mod aac;
mod g711;
mod voice;

pub use voice::{Voice, tone};

/// Samples a second of everything that comes in.
pub const RATE: u32 = 16_000;

/// A format a camera may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// AAC-LC at 16 kHz.
    Aac,
    /// G.711 A-law at 8 kHz.
    Alaw,
    /// G.711 µ-law at 8 kHz.
    Ulaw,
}

impl Codec {
    /// Whether this computer can make it. AAC needs macOS for now.
    pub fn available(self) -> bool {
        self != Self::Aac || cfg!(target_os = "macos")
    }

    /// Samples a second, which is also how fast its packets' clock runs.
    pub fn rate(self) -> u32 {
        match self {
            Self::Aac => RATE,
            Self::Alaw | Self::Ulaw => 8_000,
        }
    }

    /// Samples in one block, at its own rate.
    pub fn block(self) -> u32 {
        match self {
            Self::Aac => 1_024,
            Self::Alaw | Self::Ulaw => 160,
        }
    }
}

/// The voice couldn't be put into the camera's format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the sound couldn't be encoded")
    }
}
impl std::error::Error for Failed {}

enum Kind {
    #[cfg(target_os = "macos")]
    Aac(aac::Aac),
    G711(Box<g711::G711>),
}

/// Puts sound into a camera's format, block by block.
pub struct Encoder {
    codec: Codec,
    kind: Kind,
}

impl Encoder {
    /// An encoder for one talk. Fails for a codec that isn't [`Codec::available`].
    pub fn new(codec: Codec) -> Result<Self, Failed> {
        let kind = match codec {
            #[cfg(target_os = "macos")]
            Codec::Aac => Kind::Aac(aac::Aac::new()?),
            #[cfg(not(target_os = "macos"))]
            Codec::Aac => return Err(Failed),
            Codec::Alaw => Kind::G711(Box::new(g711::G711::new(g711::alaw))),
            Codec::Ulaw => Kind::G711(Box::new(g711::G711::new(g711::ulaw))),
        };
        Ok(Self { codec, kind })
    }

    /// The format.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Takes samples of any number and gives the blocks that are whole, each of [`Codec::block`] samples. What is left
    /// over goes into the next.
    pub fn push(&mut self, samples: &[i16]) -> Result<Vec<Vec<u8>>, Failed> {
        match &mut self.kind {
            #[cfg(target_os = "macos")]
            Kind::Aac(aac) => aac.push(samples),
            Kind::G711(g711) => Ok(g711.push(samples)),
        }
    }
}
