//! Decoding on the processor, for a machine without a usable graphics card and for the streams a card refuses.
//!
//! Both decoders are in Rust and were not written for this server alone, so a panic in one is taken as a unit that
//! cannot be decoded: it costs the camera its pictures until the next key, not its analysis.

use super::nv12::{Nv12, Scaler};
use super::{Decoded, DecodesOn, Decoding, Engine, Fail};
use kodecs_h264::{Error, Sps, split_annex_b};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use sw_media::{Codec, Parameters};

/// The start of an HEVC slice with nothing after `first_slice_segment_in_pic_flag`. The decoder finishes a picture only
/// when it sees the next one start, which is a unit late: this makes it see that now, and then refuses the rest.
const END_OF_PICTURE: [u8; 3] = [1 << 1, 1, 0x80];

/// A software decoder for one stream.
pub(super) struct Software {
    codec: Stream,
    ready: VecDeque<(u64, Decoded)>,
    scaler: Scaler,
    on: Decoding,
}

// One for each camera, so the space the smaller one leaves unused does not matter.
#[allow(clippy::large_enum_variant)]
enum Stream {
    H264(kodecs_h264::Decoder),
    H265(rusty_h265::Decoder),
}

/// Opens the software decoder for `parameters`' codec.
pub(super) fn open(parameters: &Parameters) -> Result<Box<dyn Engine>, String> {
    let codec = match parameters.codec {
        Codec::H264 => Stream::H264(kodecs_h264::Decoder::new()),
        Codec::H265 => {
            let mut decoder = rusty_h265::Decoder::new();
            let (width, height) = super::largest(parameters);
            decoder.max_luma_samples = u64::from(width) * u64::from(height);
            Stream::H265(decoder)
        }
    };
    Ok(Box::new(Software {
        codec,
        ready: VecDeque::new(),
        scaler: Scaler::new(),
        on: Decoding {
            on: DecodesOn::Processor,
            because: None,
        },
    }))
}

impl Software {
    fn push(&mut self, unit: &[u8], stamp: u64) -> Result<(), Fail> {
        match &mut self.codec {
            Stream::H264(decoder) => {
                let mut rest = unit;
                while let Ok(Some(nal)) = split_annex_b(&mut rest, unit.len()) {
                    let done = decoder.unit(stamp).finish_with(nal);
                    // Slices and parameter sets (types 1 to 5, 7 and 8) are needed; what else a camera sends is not.
                    if matches!(nal.first().map(|h| h & 0x1f), Some(1..=5 | 7 | 8)) {
                        done.map_err(|e| h264_fail(e, unit))?;
                    }
                }
                self.collect();
            }
            Stream::H265(decoder) => {
                let made_up = decoder.stats.generated_refs;
                let mut stamp =
                    Some(i64::try_from(stamp).map_err(|_| undecoded("stamp too large"))?);
                for nal in rusty_h265::nal::split_annex_b(unit) {
                    let kind = nal.first().map_or(0, |h| h >> 1 & 0x3f);
                    // A video parameter set holds nothing that decoding needs, and some cameras' are out of order.
                    if kind == 32 {
                        continue;
                    }
                    // Types below 32 are slices; the time goes with the first of them.
                    let stamp = if kind < 32 { stamp.take() } else { None };
                    decoder.push_nal(nal, stamp).map_err(undecoded)?;
                }
                let _ = decoder.push_nal(&END_OF_PICTURE, None);
                if decoder.stats.generated_refs != made_up {
                    return Err(undecoded(LOST));
                }
                self.collect();
            }
        }
        Ok(())
    }

    /// Takes the pictures that are due, each with the stamp of the unit it came in.
    fn collect(&mut self) {
        match &mut self.codec {
            Stream::H264(decoder) => {
                while let Some(picture) = decoder.next_picture() {
                    self.ready
                        .push_back((picture.tag(), Decoded::Memory(from_h264(picture))));
                }
            }
            Stream::H265(decoder) => {
                while let Ok(frame) = decoder.next_frame() {
                    if let Some(stamp) = frame.pts.and_then(|p| u64::try_from(p).ok()) {
                        self.ready.push_back((stamp, Decoded::H265(frame)));
                    }
                }
            }
        }
    }
}

/// What a unit that refers to a picture lost on the way fails with.
const LOST: &str = "a picture this one refers to is missing";

fn undecoded(reason: impl std::fmt::Display) -> Fail {
    Fail::Stream(format!("could not decode the unit: {reason}"))
}

/// Why the H.264 decoder does not take a key unit, from the parameter set in front of it.
fn h264_fail(e: Error, unit: &[u8]) -> Fail {
    match e {
        Error::Reference => return undecoded(LOST),
        Error::Unsupported => {}
        _ => return undecoded(e),
    }
    let mut rest = unit;
    let sps = std::iter::from_fn(|| split_annex_b(&mut rest, unit.len()).ok().flatten())
        .find_map(|nal| Sps::parse(nal, nal.len()).ok());
    let what = match sps {
        Some(sps) if !sps.frame_mbs_only => "interlaced H.264 video",
        Some(sps) if sps.chroma_format_idc != 1 => "H.264 video that is not 4:2:0",
        Some(sps) if sps.bit_depth_luma > 8 || sps.bit_depth_chroma > 8 => {
            "H.264 video of more than 8 bits"
        }
        _ => "H.264 video of this profile",
    };
    Fail::Unsupported(what.to_string())
}

impl Engine for Software {
    fn on(&self) -> &Decoding {
        &self.on
    }

    fn submit(&mut self, unit: &[u8], stamp: u64) -> Result<(), Fail> {
        catch_unwind(AssertUnwindSafe(|| self.push(unit, stamp)))
            .unwrap_or_else(|_| Err(undecoded("the decoder panicked")))
    }

    fn next(&mut self) -> Result<Option<(u64, Decoded)>, Fail> {
        Ok(self.ready.pop_front())
    }

    fn flush(&mut self) {
        match &mut self.codec {
            // Its error is a last picture with slices missing, which then does not come out.
            Stream::H264(decoder) => drop(decoder.flush()),
            Stream::H265(decoder) => decoder.flush(),
        }
        self.collect();
    }

    fn scale(&mut self, full: &Decoded, to: (usize, usize)) -> Result<Nv12, Fail> {
        let full = full.read()?;
        if (full.width, full.height) == to {
            return Ok(full.into_owned());
        }
        self.scaler.scale(&full, to).map_err(Fail::Stream)
    }
}

/// A picture from the H.264 decoder, which is always 8-bit 4:2:0. Copied at once: the decoder keeps its own to predict
/// from.
fn from_h264(picture: &kodecs_h264::Picture) -> Nv12 {
    let (width, height) = (picture.width(), picture.height());
    let rows = |i: usize| {
        let plane = picture.plane(i);
        plane
            .data
            .chunks(plane.stride)
            .map(move |row| &row[..plane.width])
    };
    let mut out = Nv12 {
        width,
        height,
        y: Vec::with_capacity(width * height),
        uv: Vec::with_capacity(width * height / 2),
    };
    rows(0).for_each(|row| out.y.extend_from_slice(row));
    for (u, v) in rows(1).zip(rows(2)) {
        out.uv.extend(u.iter().zip(v).flat_map(|(&u, &v)| [u, v]));
    }
    out
}

/// The cropped planes of a picture from the HEVC decoder, which keeps every depth in 16-bit samples: deeper ones are
/// rounded to 8 bits. `None` for a picture that is not 4:2:0 or grey.
pub(super) fn from_h265(f: &rusty_h265::Frame) -> Option<Nv12> {
    let p = &f.picture;
    let (left, top, w, h) = p.crop;
    if ![left, top, w, h].iter().all(|v| v.is_multiple_of(2)) {
        return None;
    }
    let mut out = Nv12 {
        width: w,
        height: h,
        y: Vec::with_capacity(w.checked_mul(h)?),
        uv: Vec::with_capacity(w.checked_mul(h)? / 2),
    };
    let [y, u, v] = &p.planes;
    let extra = u32::from(p.bit_depth_luma.checked_sub(8)?);
    for row in top..top + h {
        let at = row.checked_mul(y.stride)?.checked_add(left)?;
        let line = y.data.get(at..at.checked_add(w)?)?;
        out.y.extend(line.iter().map(|&s| eight(s, extra)));
    }
    match p.chroma_format_idc {
        0 => out.uv.resize(w * h / 2, 128),
        1 => {
            let extra = u32::from(p.bit_depth_chroma.checked_sub(8)?);
            for row in top / 2..(top + h) / 2 {
                let at = row.checked_mul(u.stride)?.checked_add(left / 2)?;
                let line = at..at.checked_add(w / 2)?;
                let (u, v) = (u.data.get(line.clone())?, v.data.get(line)?);
                out.uv.extend(
                    u.iter()
                        .zip(v)
                        .flat_map(|(&u, &v)| [eight(u, extra), eight(v, extra)]),
                );
            }
        }
        _ => return None,
    }
    Some(out)
}

/// A sample with `extra` bits more than 8, rounded.
fn eight(sample: u16, extra: u32) -> u8 {
    let half = (1u32 << extra) >> 1;
    ((u32::from(sample) + half) >> extra).min(255) as u8
}
