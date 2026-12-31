use super::{Invalid, MAX_TRACKS, Payload, clock};
use bytes::{Buf, BufMut, Bytes, BytesMut};

/// A normalized axis-aligned box and its classification, in units of 1/65535.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxSample {
    /// Class code; unrecognized codes retain their identity.
    pub class: u16,
    /// Confidence fraction.
    pub confidence: u16,
    /// Left edge.
    pub x: u16,
    /// Top edge.
    pub y: u16,
    /// Nonzero horizontal extent.
    pub width: u16,
    /// Nonzero vertical extent.
    pub height: u16,
}

/// A measured/predicted sample or an explicit lifecycle operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackOp {
    /// Detection at this picture.
    Measured(BoxSample),
    /// Tentative detection, before durable confirmation.
    Tentative(BoxSample),
    /// Tracker prediction for this picture.
    Predicted(BoxSample),
    /// Terminal observation with no successor.
    End,
    /// End this track and continue under the supplied ID.
    Handover([u8; 16]),
    /// The track was still at its sample just before in this record (a recorded lane that negotiated it).
    Still,
}

/// Operation for one durable track ID, in UUID network order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// Track identity.
    pub id: [u8; 16],
    /// Sample or lifecycle transition.
    pub op: TrackOp,
}

impl Track {
    fn checked_len(&self) -> Result<usize, Invalid> {
        match &self.op {
            TrackOp::Tentative(s) | TrackOp::Measured(s) | TrackOp::Predicted(s) => {
                if s.width == 0
                    || s.height == 0
                    || s.x.checked_add(s.width).is_none()
                    || s.y.checked_add(s.height).is_none()
                {
                    return Err(Invalid::Value);
                }
                Ok(29)
            }
            TrackOp::End | TrackOp::Still => Ok(17),
            TrackOp::Handover(next) if next != &self.id => Ok(33),
            TrackOp::Handover(_) => Err(Invalid::Value),
        }
    }
}

pub(super) fn checked_len(time: i64, entries: &[Track]) -> Result<usize, Invalid> {
    if !clock(time) {
        return Err(Invalid::Value);
    }
    if !(1..=MAX_TRACKS).contains(&entries.len()) {
        return Err(Invalid::Length);
    }
    entries
        .iter()
        .try_fold(10, |sum, t| Ok(sum + t.checked_len()?))
}

pub(super) fn write(time: i64, entries: &[Track], b: &mut BytesMut) {
    b.put_i64(time);
    b.put_u16(entries.len() as u16);
    for track in entries {
        let kind = match track.op {
            TrackOp::Tentative(_) => 5,
            TrackOp::Measured(_) => 1,
            TrackOp::Predicted(_) => 2,
            TrackOp::End => 3,
            TrackOp::Handover(_) => 4,
            TrackOp::Still => 6,
        };
        b.put_u8(kind);
        b.extend_from_slice(&track.id);
        match &track.op {
            TrackOp::Tentative(s) | TrackOp::Measured(s) | TrackOp::Predicted(s) => {
                for field in [s.class, s.confidence, s.x, s.y, s.width, s.height] {
                    b.put_u16(field);
                }
            }
            TrackOp::Handover(next) => b.extend_from_slice(next),
            TrackOp::End | TrackOp::Still => {}
        }
    }
}

pub(super) fn read(mut b: Bytes) -> Result<Payload, Invalid> {
    if b.len() < 10 {
        return Err(Invalid::Length);
    }
    let sample_us = b.get_i64();
    if !clock(sample_us) {
        return Err(Invalid::Value);
    }
    let n = b.get_u16() as usize;
    if !(1..=MAX_TRACKS).contains(&n) || n * 17 > b.len() {
        return Err(Invalid::Length);
    }
    let mut entries = Vec::with_capacity(n);
    for _ in 0..n {
        if b.len() < 17 {
            return Err(Invalid::Length);
        }
        let kind = b.get_u8();
        let mut id = [0; 16];
        b.copy_to_slice(&mut id);
        let op = match kind {
            1 | 2 | 5 => {
                if b.len() < 12 {
                    return Err(Invalid::Length);
                }
                let s = BoxSample {
                    class: b.get_u16(),
                    confidence: b.get_u16(),
                    x: b.get_u16(),
                    y: b.get_u16(),
                    width: b.get_u16(),
                    height: b.get_u16(),
                };
                if kind == 5 {
                    TrackOp::Tentative(s)
                } else if kind == 1 {
                    TrackOp::Measured(s)
                } else {
                    TrackOp::Predicted(s)
                }
            }
            3 => TrackOp::End,
            6 => TrackOp::Still,
            4 => {
                if b.len() < 16 {
                    return Err(Invalid::Length);
                }
                let mut next = [0; 16];
                b.copy_to_slice(&mut next);
                TrackOp::Handover(next)
            }
            _ => return Err(Invalid::Kind),
        };
        let entry = Track { id, op };
        entry.checked_len()?;
        entries.push(entry);
    }
    if !b.is_empty() {
        return Err(Invalid::Length);
    }
    Ok(Payload::Tracks { sample_us, entries })
}
