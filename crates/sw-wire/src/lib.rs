//! Length-prefixed v0 media and track records. Decoded picture bytes share the
//! input allocation and can be retained by an external decoder.
#![deny(missing_docs)]

use bytes::{Buf, BufMut, Bytes, BytesMut};
use thiserror::Error;

mod picture;
mod sound;
mod tracks;
pub use picture::{Codec, Picture};
pub use sound::{MAX_SOUND, MAX_SOUND_US, Sound, SoundBlock, SoundCodec};
pub use tracks::{BoxSample, Track, TrackOp};

/// Maximum body bytes, including the common header but excluding its length.
pub const MAX_BODY: usize = 16 * 1024 * 1024;
/// Largest decoder configuration.
pub const MAX_CONFIG: usize = 64 * 1024;
/// Maximum observations in one record.
pub const MAX_TRACKS: usize = 256;
const HEADER: usize = 8;
const EXACT: i64 = (1_i64 << 53) - 1;

fn clock(t: i64) -> bool {
    (-EXACT..=EXACT).contains(&t)
}

/// A malformed or unsupported v0 record.
#[derive(Debug, Copy, Clone, Error, PartialEq, Eq)]
pub enum Invalid {
    /// A record or field is truncated, overlong or has trailing data.
    #[error("invalid record or field length")]
    Length,
    /// The peer did not use the negotiated version.
    #[error("unsupported record version")]
    Version,
    /// An unknown record, codec or operation discriminator.
    #[error("unsupported wire discriminator")]
    Kind,
    /// A value violates the v0 field constraints.
    #[error("invalid field value")]
    Value,
}

/// One record from a single subscription and source epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Nonzero connection-local binding.
    pub lane: u16,
    /// Nonzero source generation on this lane.
    pub epoch: u32,
    /// Typed body.
    pub payload: Payload,
}

/// Server-to-client payloads sharing the same ordered media transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// Analysis cadence and delay to seed the presentation hold.
    Timing {
        /// Target interval between detections, zero when unavailable.
        detector_period_us: u32,
        /// Estimated p95 from picture time to result ready.
        analysis_delay_us: u32,
    },
    /// One compressed access unit in decode order.
    Picture(Picture),
    /// Ordered operations for one presentation time.
    Tracks {
        /// Server-clock presentation timestamp.
        sample_us: i64,
        /// Between one and MAX_TRACKS observations.
        entries: Vec<Track>,
    },
    /// Sound, only on a lane that asked for it.
    Sound(Sound),
}

impl Record {
    /// Encode and check every length and value before allocating output.
    pub fn encode(&self) -> Result<Bytes, Invalid> {
        if self.lane == 0 || self.epoch == 0 {
            return Err(Invalid::Value);
        }
        let (kind, size) = match &self.payload {
            Payload::Timing {
                detector_period_us,
                analysis_delay_us,
            } => {
                check_timing(*detector_period_us, *analysis_delay_us)?;
                (1, 8)
            }
            Payload::Picture(picture) => (2, picture.checked_len()?),
            Payload::Tracks { sample_us, entries } => {
                (3, tracks::checked_len(*sample_us, entries)?)
            }
            Payload::Sound(sound) => (4, sound.checked_len()?),
        };
        let body = HEADER
            .checked_add(size)
            .filter(|n| *n <= MAX_BODY)
            .ok_or(Invalid::Length)?;
        let mut out = BytesMut::with_capacity(4 + body);
        out.put_u32(body as u32);
        out.put_u8(0);
        out.put_u8(kind);
        out.put_u16(self.lane);
        out.put_u32(self.epoch);
        match &self.payload {
            Payload::Timing {
                detector_period_us,
                analysis_delay_us,
            } => {
                out.put_u32(*detector_period_us);
                out.put_u32(*analysis_delay_us);
            }
            Payload::Picture(picture) => picture.write(&mut out),
            Payload::Tracks { sample_us, entries } => tracks::write(*sample_us, entries, &mut out),
            Payload::Sound(sound) => sound.write(&mut out),
        }
        Ok(out.freeze())
    }

    /// Decode exactly one record, as received in a WS binary message.
    pub fn decode(mut input: Bytes) -> Result<Self, Invalid> {
        if input.len() < 4 + HEADER {
            return Err(Invalid::Length);
        }
        let n = input.get_u32() as usize;
        if n != input.len() || n > MAX_BODY {
            return Err(Invalid::Length);
        }
        let (kind, lane, epoch) = read_header(&input[..HEADER], n)?;
        input.advance(HEADER);
        let payload = match kind {
            1 => {
                if input.len() != 8 {
                    return Err(Invalid::Length);
                }
                let detector_period_us = input.get_u32();
                let analysis_delay_us = input.get_u32();
                check_timing(detector_period_us, analysis_delay_us)?;
                Payload::Timing {
                    detector_period_us,
                    analysis_delay_us,
                }
            }
            2 => Payload::Picture(Picture::read(input)?),
            3 => tracks::read(input)?,
            4 => Payload::Sound(Sound::read(input)?),
            _ => return Err(Invalid::Kind),
        };
        Ok(Self {
            lane,
            epoch,
            payload,
        })
    }
}

fn check_timing(period: u32, delay: u32) -> Result<(), Invalid> {
    if period == 0 && delay != 0 {
        Err(Invalid::Value)
    } else {
        Ok(())
    }
}

fn read_header(mut bytes: &[u8], body: usize) -> Result<(u8, u16, u32), Invalid> {
    // Both callers have a complete eight-byte common header.
    if bytes.get_u8() != 0 {
        return Err(Invalid::Version);
    }
    let kind = bytes.get_u8();
    if !(1..=4).contains(&kind) {
        return Err(Invalid::Kind);
    }
    let lane = bytes.get_u16();
    let epoch = bytes.get_u32();
    if lane == 0 || epoch == 0 {
        return Err(Invalid::Value);
    }
    let possible = match kind {
        1 => body == HEADER + 8,
        2 => body > HEADER + picture::FIXED,
        4 => {
            (HEADER + sound::FIXED..=HEADER + sound::FIXED + MAX_CONFIG + MAX_SOUND).contains(&body)
        }
        _ => (HEADER + 10 + 17..=HEADER + 10 + MAX_TRACKS * 33).contains(&body),
    };
    if !possible {
        return Err(Invalid::Length);
    }
    Ok((kind, lane, epoch))
}

/// Incrementally reads one length-prefixed record from an ordered byte stream.
#[derive(Default)]
pub struct StreamDecoder {
    header: [u8; 4 + HEADER],
    filled: usize,
    packet: BytesMut,
}

impl StreamDecoder {
    /// Consume at most one record. Invalid input clears all retained state.
    pub fn next(&mut self, input: &mut &[u8]) -> Result<Option<Record>, Invalid> {
        let result = self.read(input);
        if result.is_err() {
            *self = Self::default();
        }
        result
    }

    fn read(&mut self, input: &mut &[u8]) -> Result<Option<Record>, Invalid> {
        self.fill_header(input, 4);
        if self.filled < 4 {
            return Ok(None);
        }
        let body = (&self.header[..4]).get_u32() as usize;
        if !(HEADER..=MAX_BODY).contains(&body) {
            return Err(Invalid::Length);
        }
        if self.packet.is_empty() {
            self.fill_header(input, 4 + HEADER);
            if self.filled < 4 + HEADER {
                return Ok(None);
            }
            read_header(&self.header[4..], body)?;
            self.packet = BytesMut::with_capacity(4 + body);
            self.packet.extend_from_slice(&self.header);
        }
        let n = (4 + body - self.packet.len()).min(input.len());
        self.packet.extend_from_slice(&input[..n]);
        *input = &input[n..];
        if self.packet.len() != 4 + body {
            return Ok(None);
        }
        self.filled = 0;
        Record::decode(std::mem::take(&mut self.packet).freeze()).map(Some)
    }

    fn fill_header(&mut self, input: &mut &[u8], target: usize) {
        let n = target.saturating_sub(self.filled).min(input.len());
        self.header[self.filled..self.filled + n].copy_from_slice(&input[..n]);
        self.filled += n;
        *input = &input[n..];
    }

    /// Report truncation when the transport reaches EOF mid-record.
    pub fn finish(self) -> Result<(), Invalid> {
        if self.filled == 0 {
            Ok(())
        } else {
            Err(Invalid::Length)
        }
    }
}

/// Binary features selected on a single subscription. Apply on session send and receive.
#[derive(Debug, Copy, Clone, Default)]
pub struct LaneOptions {
    /// AVC pictures are decodable.
    pub avc: bool,
    /// HEVC pictures are decodable.
    pub hevc: bool,
    /// Separate presentation/decode timestamps permitted.
    pub reorder: bool,
    /// Track batches permitted.
    pub tracks: bool,
    /// Tentative measurements permitted.
    pub tentative: bool,
    /// Still operations permitted (recorded lanes).
    pub still: bool,
    /// Sound permitted.
    pub sound: bool,
}

impl Record {
    /// Encode only a payload admitted by the negotiated lane.
    pub fn encode_for(&self, options: LaneOptions) -> Result<Bytes, Invalid> {
        self.check_options(options)?;
        self.encode()
    }

    /// Decode one complete record and check negotiated lane features.
    pub fn decode_for(input: Bytes, options: LaneOptions) -> Result<Self, Invalid> {
        let record = Self::decode(input)?;
        record.check_options(options)?;
        Ok(record)
    }

    /// Check session restrictions after incremental or whole-record decoding.
    pub fn check_options(&self, options: LaneOptions) -> Result<(), Invalid> {
        let permitted = match &self.payload {
            Payload::Timing { .. } => true,
            Payload::Sound(_) => options.sound,
            Payload::Picture(p) => {
                (match p.codec {
                    Codec::Avc => options.avc,
                    Codec::Hevc => options.hevc,
                }) && (options.reorder || p.pts_us == p.dts_us)
            }
            Payload::Tracks { entries, .. } => {
                options.tracks
                    && entries.iter().enumerate().all(|(i, entry)| match entry.op {
                        TrackOp::Tentative(_) => options.tentative,
                        // Right after a measured sample of its own track in the same record.
                        TrackOp::Still => {
                            options.still
                                && i.checked_sub(1).is_some_and(|before| {
                                    let before = &entries[before];
                                    before.id == entry.id
                                        && matches!(before.op, TrackOp::Measured(_))
                                })
                        }
                        _ => true,
                    })
            }
        };
        if permitted {
            Ok(())
        } else {
            Err(Invalid::Kind)
        }
    }
}

#[cfg(test)]
mod decoder_tests {
    use super::*;

    #[test]
    fn allocates_only_after_valid_header_and_releases_all_capacity() {
        let mut decoder = StreamDecoder::default();
        let packet = Record {
            lane: 1,
            epoch: 1,
            payload: Payload::Timing {
                detector_period_us: 1,
                analysis_delay_us: 2,
            },
        }
        .encode()
        .unwrap();
        assert!(decoder.next(&mut &packet[..11]).unwrap().is_none());
        assert_eq!(decoder.packet.capacity(), 0);
        assert!(decoder.next(&mut &packet[11..12]).unwrap().is_none());
        assert_eq!(decoder.packet.capacity(), packet.len());
        assert!(decoder.next(&mut &packet[12..]).unwrap().is_some());
        assert_eq!(decoder.packet.capacity(), 0);
    }

    #[test]
    fn invalid_common_header_is_rejected_before_reading_payload() {
        let mut header = [0u8; 13];
        header[..4].copy_from_slice(&(MAX_BODY as u32).to_be_bytes());
        header[5] = 2;
        header[7] = 1;
        header[11] = 1;
        for (at, value, err) in [
            (4, 1, Invalid::Version),
            (5, 5, Invalid::Kind),
            (7, 0, Invalid::Value),
            (11, 0, Invalid::Value),
        ] {
            let mut raw = header;
            raw[at] = value;
            let mut input = raw.as_slice();
            let mut decoder = StreamDecoder::default();
            assert_eq!(decoder.next(&mut input), Err(err));
            assert_eq!(input.len(), 1);
            assert_eq!(decoder.packet.capacity(), 0);
            decoder.finish().unwrap();
        }
    }

    #[test]
    fn decoder_can_read_a_new_record_after_prefix_or_payload_error() {
        let packet = Record {
            lane: 1,
            epoch: 1,
            payload: Payload::Timing {
                detector_period_us: 1,
                analysis_delay_us: 2,
            },
        }
        .encode()
        .unwrap();
        let mut bad = packet.to_vec();
        bad[15] = 0;
        let mut decoder = StreamDecoder::default();
        for malformed in [&[0xff; 4][..], bad.as_slice()] {
            assert!(decoder.next(&mut &malformed[..]).is_err());
            assert!(decoder.next(&mut &packet[..]).unwrap().is_some());
        }
    }
}
