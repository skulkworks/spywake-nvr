use super::{EXACT, Invalid, MAX_BODY, MAX_CONFIG, clock};
use bytes::{Buf, BufMut, Bytes, BytesMut};

pub(super) const FIXED: usize = 58;
const KEY: u8 = 1;
const RESET: u8 = 2;
const STILL: u8 = 4;
const LIVE: u8 = 8;
const CAPTURE: u8 = 16;

/// Encoding of the compressed sample.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    /// H.264 with avcC configuration.
    Avc = 1,
    /// H.265 with hvcC configuration.
    Hevc = 2,
}

/// One decoder input with separate presentation and decode timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// Source sequence in decode order.
    pub sequence: u64,
    /// Server presentation time.
    pub pts_us: i64,
    /// Server decode time.
    pub dts_us: i64,
    /// Server ingress time.
    pub arrival_us: i64,
    /// Stable camera sender time, when available.
    pub capture_us: Option<i64>,
    /// Age of the picture when sent by the server.
    pub age_us: u64,
    /// Random access point.
    pub key: bool,
    /// Discard the decoder and overlay history.
    pub reset: bool,
    /// Single retained key from a truncated ring.
    pub still: bool,
    /// Picture arrived after the live subscription.
    pub live_edge: bool,
    /// Video codec.
    pub codec: Codec,
    /// Coded width.
    pub width: u16,
    /// Coded height.
    pub height: u16,
    /// Decoder configuration on a key, otherwise empty.
    pub config: Bytes,
    /// One length-prefixed access unit, retained without copying on decode.
    pub data: Bytes,
}

impl Picture {
    pub(super) fn checked_len(&self) -> Result<usize, Invalid> {
        if self.config.len() > MAX_CONFIG || self.data.is_empty() || self.data.len() > MAX_BODY {
            return Err(Invalid::Length);
        }
        if ![self.pts_us, self.dts_us, self.arrival_us]
            .into_iter()
            .all(clock)
            || self.capture_us.is_some_and(|t| !clock(t))
            || self.sequence > EXACT as u64
            || self.age_us > EXACT as u64
            || self.width == 0
            || self.height == 0
            || (!self.key && !self.config.is_empty())
            || ((self.reset || self.still) && (!self.key || self.config.is_empty()))
            || (self.still && self.live_edge)
        {
            return Err(Invalid::Value);
        }
        Ok(FIXED + self.config.len() + self.data.len())
    }

    pub(super) fn write(&self, b: &mut BytesMut) {
        b.put_u64(self.sequence);
        b.put_i64(self.pts_us);
        b.put_i64(self.dts_us);
        b.put_i64(self.arrival_us);
        b.put_i64(self.capture_us.unwrap_or_default());
        b.put_u64(self.age_us);
        let flags = u8::from(self.key)
            | u8::from(self.reset) << 1
            | u8::from(self.still) << 2
            | u8::from(self.live_edge) << 3
            | u8::from(self.capture_us.is_some()) << 4;
        b.put_u8(flags);
        b.put_u8(self.codec as u8);
        b.put_u16(self.width);
        b.put_u16(self.height);
        b.put_u32(self.config.len() as u32);
        b.extend_from_slice(&self.config);
        b.extend_from_slice(&self.data);
    }

    pub(super) fn read(mut b: Bytes) -> Result<Self, Invalid> {
        if b.len() < FIXED {
            return Err(Invalid::Length);
        }
        let sequence = b.get_u64();
        let pts_us = b.get_i64();
        let dts_us = b.get_i64();
        let arrival_us = b.get_i64();
        let capture = b.get_i64();
        let age_us = b.get_u64();
        let flags = b.get_u8();
        if flags & !31 != 0 || (flags & CAPTURE == 0 && capture != 0) {
            return Err(Invalid::Value);
        }
        let codec = match b.get_u8() {
            1 => Codec::Avc,
            2 => Codec::Hevc,
            _ => return Err(Invalid::Kind),
        };
        let width = b.get_u16();
        let height = b.get_u16();
        let n = b.get_u32() as usize;
        if n > MAX_CONFIG || n >= b.len() {
            return Err(Invalid::Length);
        }
        let picture = Self {
            sequence,
            pts_us,
            dts_us,
            arrival_us,
            capture_us: (flags & CAPTURE != 0).then_some(capture),
            age_us,
            key: flags & KEY != 0,
            reset: flags & RESET != 0,
            still: flags & STILL != 0,
            live_edge: flags & LIVE != 0,
            codec,
            width,
            height,
            config: b.split_to(n),
            data: b,
        };
        picture.checked_len()?;
        Ok(picture)
    }
}
