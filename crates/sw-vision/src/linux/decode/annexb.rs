//! Camera units as Annex B: start codes in place of length prefixes, with the parameter sets before every key picture.

use crate::stream::StreamConfig;
use kodecs_h264::{Error, Restriction, Sps, Vui};
use std::borrow::Cow;
use sw_media::{AccessUnit, Codec, Parameters};

const START: [u8; 4] = [0, 0, 0, 1];

/// Rewrites one stream's units. The buffer is kept, so a stream settles into no allocation per picture.
pub(super) struct AnnexB {
    codec: Codec,
    sets: Vec<u8>,
    nal_len: usize,
    in_order: bool,
    full_range: bool,
    out: Vec<u8>,
}

impl AnnexB {
    /// Takes the parameter sets from the stream's configuration record. With `in_order` an H.264 stream's parameter
    /// sets are made to say that it never reorders pictures (see [`in_order`]): for analysis, which refuses a stream
    /// that does, and not for a group, whose pictures may be in any order.
    pub(super) fn new(
        parameters: &Parameters,
        config: &StreamConfig<'_>,
        in_order: bool,
    ) -> Result<Self, &'static str> {
        let sets = match parameters.codec {
            Codec::H264 => avc_sets(config.record),
            Codec::H265 => hevc_sets(config.record),
        }
        .ok_or("the parameter sets run past the configuration record")?;
        if sets.is_empty() {
            return Err("no parameter sets");
        }
        let mut made = Self {
            codec: parameters.codec,
            sets: Vec::new(),
            nal_len: config.nal_len,
            in_order,
            full_range: sets.iter().any(|nal| full_range(parameters.codec, nal)),
            out: Vec::new(),
        };
        for nal in sets {
            made.add(nal);
        }
        made.sets = std::mem::take(&mut made.out);
        Ok(made)
    }

    /// Whether the stream says its samples use all of 0 to 255, and not video range (16 to 235).
    pub(super) fn full_range(&self) -> bool {
        self.full_range
    }

    /// The unit as Annex B, valid until the next call. Its length prefixes were checked by `scan_unit`.
    pub(super) fn unit(&mut self, unit: &AccessUnit) -> &[u8] {
        self.out.clear();
        if unit.key {
            self.out.extend_from_slice(&self.sets);
        }
        for nal in nals(&unit.data, self.nal_len) {
            self.add(nal);
        }
        &self.out
    }

    fn add(&mut self, nal: &[u8]) {
        // Cameras repeat their parameter sets in the stream, and the last one read counts, so those are changed too.
        let sps = self.codec == Codec::H264 && nal.first().is_some_and(|h| h & 0x1f == 7);
        let nal = if sps { true_level(nal) } else { nal.into() };
        if sps
            && self.in_order
            && let Some(sps) = in_order(&nal)
        {
            self.out.extend_from_slice(&sps);
            return;
        }
        self.out.extend_from_slice(&START);
        self.out.extend_from_slice(&nal);
    }
}

/// An H.264 SPS whose level allows what the rest of it says. Some cameras name a level too low for their picture size,
/// and both decoders hold them to it: those get the highest level, 6.2. Nothing else in the stream depends on it.
fn true_level(sps: &[u8]) -> Cow<'_, [u8]> {
    let checked = Sps::parse(sps, sps.len()).and_then(|sps| sps.check_decoder_scope());
    let mut sps = Cow::Borrowed(sps);
    if checked == Err(Error::Level)
        && let Some(level) = sps.to_mut().get_mut(3)
    {
        *level = 62;
    }
    sps
}

/// An H.264 SPS, with its start code, that says pictures are never reordered; `None` if it says so already or cannot be
/// read. Many cameras leave this out, and a decoder must then hold back as many pictures as its buffer takes: 4 on the
/// first ones tried, a fifth of a second. Analysis refuses a stream at its first B slice, so what this says is true.
fn in_order(nal: &[u8]) -> Option<Vec<u8>> {
    let mut sps = Sps::parse(nal, nal.len()).ok()?;
    let vui = sps.vui.get_or_insert(Vui {
        aspect_ratio: None,
        overscan_appropriate: None,
        video_signal: None,
        chroma_loc: None,
        timing: None,
        nal_hrd: None,
        vcl_hrd: None,
        low_delay_hrd: false,
        pic_struct_present: false,
        restriction: None,
    });
    if vui
        .restriction
        .is_some_and(|r| r.max_num_reorder_frames == 0)
    {
        return None;
    }
    // The values E.2.1 infers when the field is absent, but for the reordering.
    vui.restriction = Some(Restriction {
        motion_vectors_over_pic_boundaries: true,
        max_bytes_per_pic_denom: 0,
        max_bits_per_mb_denom: 0,
        log2_max_mv_length_horizontal: 15,
        log2_max_mv_length_vertical: 15,
        max_num_reorder_frames: 0,
        max_dec_frame_buffering: vui
            .restriction
            .map_or(sps.max_num_ref_frames, |r| r.max_dec_frame_buffering),
    });
    let mut out = Vec::new();
    sps.write(nal.first()? >> 5 & 3, &mut out).ok()?;
    Some(out)
}

/// Whether `nal` is an SPS that says its samples are full range. Said nothing, or unreadable: video range.
fn full_range(codec: Codec, nal: &[u8]) -> bool {
    match codec {
        Codec::H264 if nal.first().is_some_and(|h| h & 0x1f == 7) => {
            Sps::parse(&true_level(nal), nal.len())
                .ok()
                .and_then(|sps| sps.vui?.video_signal)
                .is_some_and(|signal| signal.full_range)
        }
        Codec::H265 if nal.first().is_some_and(|h| h >> 1 & 0x3f == 33) => {
            kodecs_h265::Sps::parse(nal, nal.len())
                .is_ok_and(|sps| sps.vui_parameters.video_full_range_flag)
        }
        _ => false,
    }
}

/// The NAL units of length-prefixed `data`, ending at the first prefix that does not fit.
fn nals(data: &[u8], nal_len: usize) -> impl Iterator<Item = &[u8]> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (prefix, after) = rest.split_at_checked(nal_len)?;
        let len = prefix
            .iter()
            .fold(0usize, |v, &b| (v << 8) | usize::from(b));
        let (nal, after) = after.split_at_checked(len)?;
        rest = after;
        Some(nal)
    })
}

/// A two-byte length and that many bytes, from the front of `rest`.
fn take<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, after) = rest.split_first_chunk::<2>()?;
    let (nal, after) = after.split_at_checked(usize::from(u16::from_be_bytes(*len)))?;
    *rest = after;
    Some(nal)
}

fn avc_sets(record: &[u8]) -> Option<Vec<&[u8]>> {
    let mut sets = Vec::new();
    let count = record.get(5)? & 0x1f;
    let mut rest = record.get(6..)?;
    for _ in 0..count {
        sets.push(take(&mut rest)?);
    }
    let (&count, mut rest) = rest.split_first()?;
    for _ in 0..count {
        sets.push(take(&mut rest)?);
    }
    Some(sets)
}

fn hevc_sets(record: &[u8]) -> Option<Vec<&[u8]>> {
    let mut sets = Vec::new();
    let arrays = *record.get(22)?;
    let mut rest = record.get(23..)?;
    for _ in 0..arrays {
        let (head, after) = rest.split_first_chunk::<3>()?;
        rest = after;
        for _ in 0..u16::from_be_bytes([head[1], head[2]]) {
            let nal = take(&mut rest)?;
            // VPS, SPS and PPS; cameras also put SEI here, which decodes nothing.
            if matches!(head[0] & 0x3f, 32..=34) {
                sets.push(nal);
            }
        }
    }
    Some(sets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_key_unit_gets_the_sets_and_every_nal_a_start_code() {
        // One SPS of two bytes and one PPS of one, then a unit with two NAL units.
        let record = [1, 0, 0, 0, 0xff, 0xe1, 0, 2, 0x67, 9, 1, 0, 1, 0x68];
        let config = |record| StreamConfig {
            record,
            nal_len: 4,
            reorders: false,
        };
        let parameters = Arc::new(Parameters {
            codec: Codec::H264,
            sample_entry: Vec::new().into(),
            width: 16,
            height: 16,
        });
        let mut annexb = AnnexB::new(&parameters, &config(&record), true).unwrap();
        let mut unit = AccessUnit {
            data: vec![0, 0, 0, 2, 0x65, 7, 0, 0, 0, 1, 0x65].into(),
            parameters,
            key: true,
            wall_us: 0,
            arrival_us: 0,
            camera_tick: 0,
            sequence: 0,
            nominal_ticks: 0,
        };
        let body = [0, 0, 0, 1, 0x65, 7, 0, 0, 0, 1, 0x65];
        let sets = [0, 0, 0, 1, 0x67, 9, 0, 0, 0, 1, 0x68];
        assert_eq!(annexb.unit(&unit), [sets, body].concat());
        unit.key = false;
        assert_eq!(annexb.unit(&unit), body);
        // A record cut inside a set is refused.
        assert!(AnnexB::new(&unit.parameters, &config(&record[..9]), true).is_err());
    }

    #[test]
    fn an_sps_that_says_nothing_of_reordering_is_made_to_say_none() {
        // High, level 3.0, 640×360, no VUI.
        let mut sps = kodecs_h264::Sps::parse(
            &[
                0x67, 0x64, 0, 0x1e, 0xac, 0xd9, 0x40, 0xa0, 0x2f, 0xf9, 0x50,
            ],
            64,
        )
        .unwrap();
        sps.vui = None;
        let mut plain = Vec::new();
        sps.write(3, &mut plain).unwrap();
        let written = in_order(&plain[4..]).unwrap();
        let again = kodecs_h264::Sps::parse(&written[4..], 256).unwrap();
        let says = again.vui.as_ref().unwrap().restriction.unwrap();
        assert_eq!(says.max_num_reorder_frames, 0);
        assert_eq!(says.max_dec_frame_buffering, sps.max_num_ref_frames);
        // The rest is as it was, and one that says so already is left alone.
        assert_eq!(kodecs_h264::Sps { vui: None, ..again }, sps);
        assert!(in_order(&written[4..]).is_none());
    }

    #[test]
    fn hevc_arrays_give_only_parameter_sets() {
        let mut record = vec![0u8; 22];
        record.extend([
            3, 32, 0, 1, 0, 1, 0x40, 39, 0, 1, 0, 1, 0x4e, 34, 0, 1, 0, 1, 0x44,
        ]);
        assert_eq!(hevc_sets(&record).unwrap(), [[0x40], [0x44]]);
    }
}
