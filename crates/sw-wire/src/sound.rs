use super::{EXACT, Invalid, MAX_CONFIG, clock};
use bytes::{Buf, BufMut, Bytes, BytesMut};

pub(super) const FIXED: usize = 32;
/// Largest block of sound in one record.
pub const MAX_SOUND: usize = 64 * 1024;
/// Longest block of sound in one record, in microseconds.
pub const MAX_SOUND_US: u32 = 10_000_000;
const RESET: u8 = 1;
const END: u8 = 2;

/// Encoding of a block of sound.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundCodec {
    /// AAC access units without framing, configured by an AudioSpecificConfig.
    Aac = 1,
    /// G.711 µ-law.
    Ulaw = 2,
    /// G.711 A-law.
    Alaw = 3,
    /// Opus packets.
    Opus = 4,
}

/// One block of sound of a lane that asked for it, or word that there is none for now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sound {
    /// Sound as the camera sent it.
    Block(SoundBlock),
    /// No sound from here on, until a block that starts afresh. The clock time is where it ended.
    End {
        /// Sequence of the record among this stream's sound.
        sequence: u64,
        /// Server time.
        pts_us: i64,
    },
}

/// One block of sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundBlock {
    /// Sequence among this stream's sound. A step of more than one is a gap.
    pub sequence: u64,
    /// Server presentation time of the first sample, on the clock of the pictures.
    pub pts_us: i64,
    /// How long the block lasts.
    pub duration_us: u32,
    /// Start afresh: the format follows, and nothing before this block belongs with it.
    pub reset: bool,
    /// Sound codec.
    pub codec: SoundCodec,
    /// Channels, 1 or 2.
    pub channels: u8,
    /// Samples a second.
    pub rate: u32,
    /// The decoder's configuration on a reset, where the codec has one (AAC), otherwise empty.
    pub config: Bytes,
    /// The block, retained without copying on decode.
    pub data: Bytes,
}

impl Sound {
    pub(super) fn checked_len(&self) -> Result<usize, Invalid> {
        let (sequence, pts_us) = match self {
            Self::Block(b) => (b.sequence, b.pts_us),
            Self::End { sequence, pts_us } => (*sequence, *pts_us),
        };
        if sequence > EXACT as u64 || !clock(pts_us) {
            return Err(Invalid::Value);
        }
        let Self::Block(b) = self else {
            return Ok(FIXED);
        };
        if b.config.len() > MAX_CONFIG || b.data.is_empty() || b.data.len() > MAX_SOUND {
            return Err(Invalid::Length);
        }
        if !(1..=MAX_SOUND_US).contains(&b.duration_us)
            || !(1..=2).contains(&b.channels)
            || !(8_000..=96_000).contains(&b.rate)
            || (!b.reset && !b.config.is_empty())
            || (b.reset && b.config.is_empty() == (b.codec == SoundCodec::Aac))
        {
            return Err(Invalid::Value);
        }
        Ok(FIXED + b.config.len() + b.data.len())
    }

    pub(super) fn write(&self, out: &mut BytesMut) {
        match self {
            Self::Block(b) => {
                out.put_u64(b.sequence);
                out.put_i64(b.pts_us);
                out.put_u32(b.duration_us);
                out.put_u8(if b.reset { RESET } else { 0 });
                out.put_u8(b.codec as u8);
                out.put_u8(b.channels);
                out.put_u8(0);
                out.put_u32(b.rate);
                out.put_u32(b.config.len() as u32);
                out.extend_from_slice(&b.config);
                out.extend_from_slice(&b.data);
            }
            Self::End { sequence, pts_us } => {
                out.put_u64(*sequence);
                out.put_i64(*pts_us);
                out.put_u32(0);
                out.put_u8(END);
                out.put_bytes(0, 11);
            }
        }
    }

    pub(super) fn read(mut b: Bytes) -> Result<Self, Invalid> {
        if b.len() < FIXED {
            return Err(Invalid::Length);
        }
        let sequence = b.get_u64();
        let pts_us = b.get_i64();
        let duration_us = b.get_u32();
        let flags = b.get_u8();
        let codec = b.get_u8();
        let channels = b.get_u8();
        let spare = b.get_u8();
        let rate = b.get_u32();
        let config = b.get_u32() as usize;
        if flags & !(RESET | END) != 0 || spare != 0 {
            return Err(Invalid::Value);
        }
        if flags & END != 0 {
            if !b.is_empty() {
                return Err(Invalid::Length);
            }
            if flags != END
                || duration_us != 0
                || codec != 0
                || channels != 0
                || rate != 0
                || config != 0
            {
                return Err(Invalid::Value);
            }
            let end = Self::End { sequence, pts_us };
            end.checked_len()?;
            return Ok(end);
        }
        let codec = match codec {
            1 => SoundCodec::Aac,
            2 => SoundCodec::Ulaw,
            3 => SoundCodec::Alaw,
            4 => SoundCodec::Opus,
            _ => return Err(Invalid::Kind),
        };
        if config > MAX_CONFIG || config >= b.len() {
            return Err(Invalid::Length);
        }
        let block = Self::Block(SoundBlock {
            sequence,
            pts_us,
            duration_us,
            reset: flags & RESET != 0,
            codec,
            channels,
            rate,
            config: b.split_to(config),
            data: b,
        });
        block.checked_len()?;
        Ok(block)
    }
}
