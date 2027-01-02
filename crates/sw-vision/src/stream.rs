//! Checks on the sample entry and access unit bytes, made before anything reaches a decoder (`apple`, `linux`).
//!
//! Everything here is plain safe parsing. It finds the decoder configuration record, the NAL length size, whether an
//! HEVC stream may reorder pictures (from its SPS), and whether an H.264 picture is a B picture (from its first slice
//! header), and it rejects access units whose length prefixes do not add up.

use sw_media::{Codec, Parameters};

/// Length of the box header plus the fixed fields of a `VisualSampleEntry`; child boxes start here.
const CHILDREN_AT: usize = 86;

/// What the decoder needs from a stream's sample entry.
#[derive(Debug, PartialEq)]
pub(crate) struct StreamConfig<'a> {
    /// The `avcC` or `hvcC` payload, without its box header.
    pub record: &'a [u8],
    /// Bytes in each NAL unit's length prefix: 1, 2 or 4.
    pub nal_len: usize,
    /// For HEVC, whether the SPS allows reordering. H.264 is judged picture by picture instead.
    pub reorders: bool,
}

/// Finds the configuration record in `parameters.sample_entry` and reads what the decoder needs from it.
pub(crate) fn stream_config(parameters: &Parameters) -> Result<StreamConfig<'_>, &'static str> {
    if parameters.width == 0 || parameters.height == 0 {
        return Err("zero coded size");
    }
    let entry: &[u8] = &parameters.sample_entry;
    let (kind, config) = match parameters.codec {
        Codec::H264 => (b"avc1", b"avcC"),
        Codec::H265 => (b"hvc1", b"hvcC"),
    };
    let size = be(entry.get(0..4).ok_or("sample entry too short")?);
    let size = usize::try_from(size).map_err(|_| "sample entry too long")?;
    if size < CHILDREN_AT || size > entry.len() {
        return Err("sample entry size does not match its bytes");
    }
    if entry.get(4..8) != Some(kind.as_slice()) {
        return Err("sample entry type does not match the codec");
    }
    let record = child(
        entry
            .get(CHILDREN_AT..size)
            .ok_or("sample entry too short")?,
        config,
    )
    .ok_or("sample entry has no decoder configuration")?;
    match parameters.codec {
        Codec::H264 => avc_config(record),
        Codec::H265 => hevc_config(record),
    }
}

/// Builds an `avc1` or `hvc1` sample entry around a decoder configuration record, as an MP4 muxer would, with `more` whole boxes
/// after it.
#[cfg(target_os = "macos")]
pub(crate) fn sample_entry(
    codec: Codec,
    width: u16,
    height: u16,
    record: &[u8],
    more: &[u8],
) -> Vec<u8> {
    let (kind, config) = match codec {
        Codec::H264 => (b"avc1", b"avcC"),
        Codec::H265 => (b"hvc1", b"hvcC"),
    };
    let mut e = Vec::with_capacity(CHILDREN_AT + 8 + record.len() + more.len());
    e.extend_from_slice(&((CHILDREN_AT + 8 + record.len() + more.len()) as u32).to_be_bytes());
    e.extend_from_slice(kind);
    e.extend_from_slice(&[0; 6]);
    e.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    e.extend_from_slice(&[0; 16]);
    e.extend_from_slice(&width.to_be_bytes());
    e.extend_from_slice(&height.to_be_bytes());
    e.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    e.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    e.extend_from_slice(&[0; 4]);
    e.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    e.extend_from_slice(&[0; 32]); // compressorname
    e.extend_from_slice(&0x0018u16.to_be_bytes());
    e.extend_from_slice(&(-1i16).to_be_bytes());
    debug_assert_eq!(e.len(), CHILDREN_AT);
    e.extend_from_slice(&((8 + record.len()) as u32).to_be_bytes());
    e.extend_from_slice(config);
    e.extend_from_slice(record);
    e.extend_from_slice(more);
    e
}

/// The pixels' aspect (across, down) a sample entry's `pasp` box gives.
#[cfg(target_os = "macos")]
pub(crate) fn pixel_aspect(parameters: &Parameters) -> Option<(u32, u32)> {
    let pasp = child(parameters.sample_entry.get(CHILDREN_AT..)?, b"pasp")?;
    Some((be(pasp.get(..4)?), be(pasp.get(4..8)?)))
}

/// Returns the payload of the first child box of type `kind`.
fn child<'a>(mut boxes: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    while boxes.len() >= 8 {
        let len = usize::try_from(be(boxes.get(0..4)?)).ok()?;
        if len < 8 || len > boxes.len() {
            return None;
        }
        if boxes.get(4..8)? == kind.as_slice() {
            return boxes.get(8..len);
        }
        boxes = boxes.get(len..)?;
    }
    None
}

fn avc_config(record: &[u8]) -> Result<StreamConfig<'_>, &'static str> {
    let (&version, &len_byte) = record.first().zip(record.get(4)).ok_or("avcC too short")?;
    if version != 1 {
        return Err("avcC is not version 1");
    }
    if record.len() < 7 {
        return Err("avcC too short");
    }
    Ok(StreamConfig {
        record,
        nal_len: nal_len(len_byte)?,
        reorders: false,
    })
}

fn hevc_config(record: &[u8]) -> Result<StreamConfig<'_>, &'static str> {
    let (&version, &len_byte) = record.first().zip(record.get(21)).ok_or("hvcC too short")?;
    if version != 1 {
        return Err("hvcC is not version 1");
    }
    let all = hevc_sps(record)
        .filter(|all| !all.is_empty())
        .ok_or("hvcC has no readable SPS")?;
    // Every SPS is read; the stream may reorder if any of them allows it.
    let mut reorders = false;
    for sps in all {
        reorders |= hevc_sps_reorders(sps).ok_or("hvcC SPS is unreadable")?;
    }
    Ok(StreamConfig {
        record,
        nal_len: nal_len(len_byte)?,
        reorders,
    })
}

fn nal_len(byte: u8) -> Result<usize, &'static str> {
    match byte & 3 {
        0 => Ok(1),
        1 => Ok(2),
        3 => Ok(4),
        _ => Err("NAL length size of 3 bytes"),
    }
}

/// Returns every SPS (NAL type 33) in the arrays of an `hvcC` record, or `None` if the arrays run past its end.
fn hevc_sps(record: &[u8]) -> Option<Vec<&[u8]>> {
    hevc_nals(record, 33..=33)
}

/// Returns every NAL unit of these types in the arrays of an `hvcC` record, or `None` if the arrays run past its end.
fn hevc_nals(record: &[u8], types: std::ops::RangeInclusive<u8>) -> Option<Vec<&[u8]>> {
    let count = *record.get(22)?;
    let mut at = 23usize;
    let mut all = Vec::new();
    for _ in 0..count {
        let nal_type = record.get(at)? & 0x3f;
        let units = u16::from_be_bytes([
            *record.get(at.checked_add(1)?)?,
            *record.get(at.checked_add(2)?)?,
        ]);
        at = at.checked_add(3)?;
        for _ in 0..units {
            let len = usize::from(u16::from_be_bytes([
                *record.get(at)?,
                *record.get(at.checked_add(1)?)?,
            ]));
            let start = at.checked_add(2)?;
            let end = start.checked_add(len)?;
            let nal = record.get(start..end)?;
            if types.contains(&nal_type) {
                all.push(nal);
            }
            at = end;
        }
    }
    Some(all)
}

/// The parameter sets of an `avcC` or `hvcC` record that a picture's decoding starts from: H.264's first SPS and PPS, or HEVC's
/// VPS, SPS and PPS. `None` when the record is cut short or has none.
#[cfg(target_os = "macos")]
pub(crate) fn parameter_sets(record: &[u8], codec: Codec) -> Option<Vec<&[u8]>> {
    match codec {
        Codec::H264 => {
            let next = |at: usize| {
                let len = be(record.get(at..at.checked_add(2)?)?) as usize;
                record.get(at + 2..(at + 2).checked_add(len)?)
            };
            if record.get(5)? & 0x1f == 0 {
                return None;
            }
            let sps = next(6)?;
            // The other SPS, if any, then the number of PPS.
            let mut at = 6;
            for _ in 0..record.get(5)? & 0x1f {
                at += 2 + next(at)?.len();
            }
            (*record.get(at)? > 0).then_some(())?;
            Some(vec![sps, next(at + 1)?])
        }
        Codec::H265 => {
            let all = hevc_nals(record, 32..=34)?;
            (!all.is_empty()).then_some(all)
        }
    }
}

/// Reads `sps_max_num_reorder_pics` of an HEVC SPS NAL unit (H.265 7.3.2.2) and reports whether it is above 0 for
/// any sub-layer present.
///
/// The field is mandatory, so for HEVC the parameter sets settle whether the stream may reorder.
fn hevc_sps_reorders(nal: &[u8]) -> Option<bool> {
    let rbsp = rbsp(nal.get(2..)?, 512);
    let mut b = Bits::new(&rbsp);
    b.skip(4)?; // sps_video_parameter_set_id
    let max_sub = b.read(3)?; // sps_max_sub_layers_minus1
    b.skip(1)?; // sps_temporal_id_nesting_flag
    // profile_tier_level(1, sps_max_sub_layers_minus1)
    b.skip(88 + 8)?; // general profile fields, general_level_idc
    let present: Vec<(bool, bool)> = (0..max_sub)
        .map(|_| Some((b.flag()?, b.flag()?)))
        .collect::<Option<_>>()?;
    if max_sub > 0 {
        for _ in max_sub..8 {
            b.skip(2)?; // reserved_zero_2bits
        }
    }
    for (profile, level) in present {
        if profile {
            b.skip(88)?;
        }
        if level {
            b.skip(8)?;
        }
    }
    b.ue()?; // sps_seq_parameter_set_id
    if b.ue()? == 3 {
        b.skip(1)?; // separate_colour_plane_flag
    }
    b.ue()?; // pic_width_in_luma_samples
    b.ue()?; // pic_height_in_luma_samples
    if b.flag()? {
        for _ in 0..4 {
            b.ue()?; // conformance window offsets
        }
    }
    b.ue()?; // bit_depth_luma_minus8
    b.ue()?; // bit_depth_chroma_minus8
    b.ue()?; // log2_max_pic_order_cnt_lsb_minus4
    let first = if b.flag()? { 0 } else { max_sub };
    let mut reorder = 0;
    for _ in first..=max_sub {
        b.ue()?; // sps_max_dec_pic_buffering_minus1
        reorder = reorder.max(b.ue()?); // sps_max_num_reorder_pics
        b.ue()?; // sps_max_latency_increase_plus1
    }
    Some(reorder > 0)
}

/// Checks the length prefixes of an access unit and, for H.264, reports whether any of its slices is a B slice.
///
/// Every NAL unit must have a non-zero length and the lengths must end exactly at the end of `data`.
pub(crate) fn scan_unit(data: &[u8], nal_len: usize, codec: Codec) -> Result<bool, &'static str> {
    if data.is_empty() {
        return Err("empty access unit");
    }
    let mut rest = data;
    let mut b_slice = false;
    while !rest.is_empty() {
        let prefix = rest
            .get(..nal_len)
            .ok_or("access unit ends inside a length prefix")?;
        let len = usize::try_from(be(prefix)).map_err(|_| "NAL unit too long")?;
        if len == 0 {
            return Err("zero-length NAL unit");
        }
        let end = nal_len.checked_add(len).ok_or("NAL unit too long")?;
        let nal = rest
            .get(nal_len..end)
            .ok_or("NAL unit runs past the end of the access unit")?;
        // A picture may carry several slices of different types: each is looked at until a B slice is found.
        if codec == Codec::H264 && !b_slice {
            match nal.first().map(|h| h & 0x1f) {
                // A non-IDR slice, or partition A of one, which carries the slice header.
                Some(1 | 2) => b_slice = matches!(h264_slice_type(nal)?, 1 | 6),
                // An IDR picture is intra coded: only I and SI slices are allowed, never a B slice.
                Some(5) if !matches!(h264_slice_type(nal)?, 2 | 4 | 7 | 9) => {
                    return Err("IDR slice that is not intra");
                }
                _ => {}
            }
        }
        rest = rest.get(end..).unwrap_or_default();
    }
    Ok(b_slice)
}

/// Reads `slice_type` from an H.264 slice NAL unit (H.264 7.3.3). Table 7-6 defines 0 to 9 (1 and 6 are B slices);
/// a value above 9, or a header too short to hold one, is an unreadable slice header.
fn h264_slice_type(nal: &[u8]) -> Result<u32, &'static str> {
    const UNREADABLE: &str = "unreadable slice header";
    let rbsp = rbsp(nal.get(1..).ok_or(UNREADABLE)?, 16);
    let mut b = Bits::new(&rbsp);
    b.ue().ok_or(UNREADABLE)?; // first_mb_in_slice
    b.ue().filter(|&t| t <= 9).ok_or(UNREADABLE)
}

/// Big-endian unsigned value of up to four bytes.
fn be(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |v, &b| (v << 8) | u32::from(b))
}

/// Removes emulation prevention bytes (`00 00 03`) from at most `max` bytes of a NAL unit payload.
fn rbsp(payload: &[u8], max: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len().min(max));
    let mut zeros = 0;
    for &byte in payload.iter().take(max) {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// A big-endian bit reader; every read returns `None` past the end.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn flag(&mut self) -> Option<bool> {
        let byte = self.data.get(self.at / 8)?;
        let bit = (byte >> (7 - (self.at % 8))) & 1;
        self.at += 1;
        Some(bit == 1)
    }

    fn read(&mut self, bits: u32) -> Option<u32> {
        (0..bits).try_fold(0u32, |v, _| Some((v << 1) | u32::from(self.flag()?)))
    }

    fn skip(&mut self, bits: usize) -> Option<()> {
        let end = self.at.checked_add(bits)?;
        if end > self.data.len().checked_mul(8)? {
            return None;
        }
        self.at = end;
        Some(())
    }

    /// Unsigned Exp-Golomb value; codes longer than 31 leading zeros are refused.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = u64::from(self.read(zeros)?);
        u32::try_from((1u64 << zeros) - 1 + rest).ok()
    }
}

/// Test-only: hand-built HEVC sequence parameter sets and `hvcC` records, so reordering can be tested without an
/// encoder.
#[cfg(test)]
pub(crate) mod synthetic {
    /// The fields of a synthetic SPS that matter to `hevc_sps_reorders`.
    #[derive(Clone)]
    pub(crate) struct Sps {
        /// `sps_max_sub_layers_minus1`, 0 to 6.
        pub max_sub: u32,
        /// `sps_sub_layer_ordering_info_present_flag`.
        pub ordering: bool,
        /// `sps_max_num_reorder_pics` for each sub-layer written: `max_sub + 1` values with ordering information,
        /// one without.
        pub reorders: Vec<u32>,
        /// `sub_layer_profile_present_flag` and `sub_layer_level_present_flag` for each sub-layer below the highest.
        pub sub_flags: Vec<(bool, bool)>,
        pub conformance_window: bool,
        pub chroma_format_idc: u32,
    }

    impl Sps {
        pub(crate) fn simple(reorder: u32) -> Self {
            Self {
                max_sub: 0,
                ordering: true,
                reorders: vec![reorder],
                sub_flags: vec![],
                conformance_window: false,
                chroma_format_idc: 1,
            }
        }
    }

    #[derive(Default)]
    struct Writer {
        bytes: Vec<u8>,
        used: u32,
    }

    impl Writer {
        fn bit(&mut self, one: bool) {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if one {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.used % 8);
            }
            self.used += 1;
        }
        fn u(&mut self, bits: u32, value: u64) {
            for i in (0..bits).rev() {
                self.bit((value >> i) & 1 == 1);
            }
        }
        fn ue(&mut self, value: u32) {
            let code = u64::from(value) + 1;
            let len = 64 - code.leading_zeros();
            self.u(len - 1, 0);
            self.u(len, code);
        }
    }

    /// The SPS NAL unit, with its two-byte header and emulation prevention bytes.
    pub(crate) fn sps_nal(sps: &Sps) -> Vec<u8> {
        let mut w = Writer::default();
        w.u(4, 0); // sps_video_parameter_set_id
        w.u(3, u64::from(sps.max_sub));
        w.u(1, 1); // sps_temporal_id_nesting_flag
        // general profile: space, tier, idc 1 (Main), compatibility flags, 4 source flags, 43 + 1 bits
        w.u(2, 0);
        w.u(1, 0);
        w.u(5, 1);
        w.u(32, 0x6000_0000);
        w.u(4, 0b1001);
        w.u(44, 0);
        w.u(8, 93); // general_level_idc
        for &(profile, level) in &sps.sub_flags {
            w.u(1, u64::from(profile));
            w.u(1, u64::from(level));
        }
        if sps.max_sub > 0 {
            for _ in sps.max_sub..8 {
                w.u(2, 0);
            }
        }
        for &(profile, level) in &sps.sub_flags {
            if profile {
                w.u(44, 0x0016_0000_0000);
                w.u(44, 0x0900_0000_0000);
            }
            if level {
                w.u(8, 90);
            }
        }
        w.ue(0); // sps_seq_parameter_set_id
        w.ue(sps.chroma_format_idc);
        if sps.chroma_format_idc == 3 {
            w.u(1, 0); // separate_colour_plane_flag
        }
        w.ue(640);
        w.ue(368);
        w.u(1, u64::from(sps.conformance_window));
        if sps.conformance_window {
            for offset in [0, 0, 0, 4] {
                w.ue(offset);
            }
        }
        w.ue(0); // bit_depth_luma_minus8
        w.ue(0); // bit_depth_chroma_minus8
        w.ue(4); // log2_max_pic_order_cnt_lsb_minus4
        w.u(1, u64::from(sps.ordering));
        for &reorder in &sps.reorders {
            w.ue(reorder.max(1) + 1); // sps_max_dec_pic_buffering_minus1
            w.ue(reorder);
            w.ue(0); // sps_max_latency_increase_plus1
        }
        w.ue(0); // log2_min_luma_coding_block_size_minus3, and more fields the reader does not reach
        w.ue(3);
        w.u(1, 1); // rbsp_stop_one_bit
        while !w.used.is_multiple_of(8) {
            w.bit(false);
        }
        let mut nal = vec![0x42, 0x01];
        let mut zeros = 0;
        for byte in w.bytes {
            if zeros >= 2 && byte <= 3 {
                nal.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            nal.push(byte);
        }
        nal
    }

    /// An `hvcC` record with 4-byte NAL lengths holding the given SPS NAL units in one array.
    pub(crate) fn hvcc(sps: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![
            1, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 93, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0,
            0x0f,
        ];
        r.push(1); // numOfArrays
        r.push(0x80 | 33);
        r.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        for nal in sps {
            r.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            r.extend_from_slice(nal);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn params(codec: Codec, entry: Vec<u8>) -> Arc<Parameters> {
        Arc::new(Parameters {
            codec,
            sample_entry: entry.into(),
            width: 64,
            height: 64,
        })
    }

    fn entry(kind: &[u8; 4], config: &[u8; 4], record: &[u8]) -> Vec<u8> {
        let size = CHILDREN_AT + 8 + record.len();
        let mut out = Vec::new();
        out.extend_from_slice(&(size as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.resize(CHILDREN_AT, 0);
        out.extend_from_slice(&((8 + record.len()) as u32).to_be_bytes());
        out.extend_from_slice(config);
        out.extend_from_slice(record);
        out
    }

    #[test]
    fn exp_golomb_and_emulation_prevention() {
        // 1 -> 0, 010 -> 1, 011 -> 2, 00100 -> 3
        let data = [0b1010_0110, 0b0100_0000];
        let mut b = Bits::new(&data);
        assert_eq!(
            (b.ue(), b.ue(), b.ue(), b.ue()),
            (Some(0), Some(1), Some(2), Some(3))
        );
        assert_eq!(rbsp(&[0, 0, 3, 1, 0, 0, 3], 64), vec![0, 0, 1, 0, 0]);
        assert_eq!(Bits::new(&[0, 0, 0, 0, 0]).ue(), None);
        assert_eq!(Bits::new(&[]).flag(), None);
    }

    #[test]
    fn scan_checks_length_prefixes() {
        assert_eq!(scan_unit(&[], 4, Codec::H265), Err("empty access unit"));
        assert_eq!(
            scan_unit(&[0, 0, 0, 0], 4, Codec::H265),
            Err("zero-length NAL unit")
        );
        assert!(scan_unit(&[0, 0, 0, 9, 1], 4, Codec::H265).is_err());
        assert!(scan_unit(&[0, 0], 4, Codec::H265).is_err());
        assert!(scan_unit(&[0, 0, 0, 1, 0x26, 0, 0], 4, Codec::H265).is_err());
        assert_eq!(scan_unit(&[0, 0, 0, 2, 0x26, 1], 4, Codec::H265), Ok(false));
        // H.264 slices: P (slice_type 0 coded as ue "1"), B (slice_type 1, ue "010"), I (slice_type 7)
        assert_eq!(
            scan_unit(&[2, 0x41, 0b1100_0000], 1, Codec::H264),
            Ok(false)
        );
        assert_eq!(scan_unit(&[2, 0x01, 0b1010_0000], 1, Codec::H264), Ok(true));
        assert_eq!(
            scan_unit(&[2, 0x65, 0b1000_1000], 1, Codec::H264),
            Ok(false)
        );
        // A slice NAL unit with no header bits left is refused rather than guessed.
        assert!(scan_unit(&[1, 0x41], 1, Codec::H264).is_err());
        // slice_type 11 is not defined (Table 7-6 stops at 9): unreadable, not a B slice, in either kind of slice.
        let unreadable = Err("unreadable slice header");
        assert_eq!(
            scan_unit(&[0, 0, 0, 3, 0x41, 0x8c, 0x00], 4, Codec::H264),
            unreadable
        );
        assert_eq!(
            scan_unit(&[0, 0, 0, 3, 0x65, 0x8c, 0x00], 4, Codec::H264),
            unreadable
        );
        // slice_type 6 (B, ue "00111") is a B slice; in an IDR slice it is refused, as is a P slice (type 5).
        assert_eq!(scan_unit(&[2, 0x41, 0b1001_1100], 1, Codec::H264), Ok(true));
        assert_eq!(
            scan_unit(&[2, 0x65, 0b1001_1100], 1, Codec::H264),
            Err("IDR slice that is not intra")
        );
        assert_eq!(
            scan_unit(&[2, 0x65, 0b1001_1000], 1, Codec::H264),
            Err("IDR slice that is not intra")
        );
        // A P slice then a B slice in one picture: the second slice decides.
        assert_eq!(
            scan_unit(
                &[2, 0x41, 0b1100_0000, 2, 0x01, 0b1010_0000],
                1,
                Codec::H264
            ),
            Ok(true)
        );
        // Partition A of a B slice (unit type 2) is a B slice too.
        assert_eq!(scan_unit(&[2, 0x02, 0b1010_0000], 1, Codec::H264), Ok(true));
    }

    #[test]
    fn hevc_sps_reorder_count() {
        use synthetic::{Sps, sps_nal};
        assert_eq!(hevc_sps_reorders(&sps_nal(&Sps::simple(0))), Some(false));
        assert_eq!(hevc_sps_reorders(&sps_nal(&Sps::simple(2))), Some(true));
        // Sub-layers with ordering information for each, and profile and level flags in every combination.
        let layered = |reorders: Vec<u32>| Sps {
            max_sub: 3,
            ordering: true,
            reorders,
            sub_flags: vec![(true, true), (false, true), (true, false)],
            ..Sps::simple(0)
        };
        assert_eq!(
            hevc_sps_reorders(&sps_nal(&layered(vec![0, 0, 0, 0]))),
            Some(false)
        );
        assert_eq!(
            hevc_sps_reorders(&sps_nal(&layered(vec![1, 1, 2, 2]))),
            Some(true)
        );
        // The largest count of the sub-layers present decides, not the highest sub-layer's.
        assert_eq!(
            hevc_sps_reorders(&sps_nal(&layered(vec![0, 2, 0, 0]))),
            Some(true)
        );
        // Sub-layers without ordering information: one set of values, for the highest.
        let single = |reorder| Sps {
            max_sub: 2,
            ordering: false,
            reorders: vec![reorder],
            sub_flags: vec![(false, false), (true, true)],
            ..Sps::simple(0)
        };
        assert_eq!(hevc_sps_reorders(&sps_nal(&single(0))), Some(false));
        assert_eq!(hevc_sps_reorders(&sps_nal(&single(1))), Some(true));
        // A conformance window and 4:4:4 chroma (with separate_colour_plane_flag) move the fields after them.
        for reorder in [0, 3] {
            let sps = Sps {
                conformance_window: true,
                chroma_format_idc: 3,
                ..Sps::simple(reorder)
            };
            assert_eq!(hevc_sps_reorders(&sps_nal(&sps)), Some(reorder > 0));
        }
    }

    #[test]
    fn every_sps_in_hvcc_is_read() {
        use synthetic::{Sps, hvcc, sps_nal};
        let still = sps_nal(&Sps::simple(0));
        let moving = sps_nal(&Sps::simple(1));
        let reorders = |sps: &[Vec<u8>]| hevc_config(&hvcc(sps)).map(|c| c.reorders);
        assert_eq!(reorders(std::slice::from_ref(&still)), Ok(false));
        assert_eq!(reorders(&[still.clone(), moving.clone()]), Ok(true));
        assert_eq!(reorders(&[moving, still.clone()]), Ok(true));
        assert_eq!(reorders(&[]), Err("hvcC has no readable SPS"));
        assert_eq!(
            reorders(&[still, vec![0x42, 0x01]]),
            Err("hvcC SPS is unreadable")
        );
    }

    #[test]
    fn hevc_sps_cut_short_never_panics() {
        use synthetic::{Sps, sps_nal};
        let all = [
            Sps::simple(1),
            Sps {
                max_sub: 6,
                ordering: true,
                reorders: vec![0, 0, 0, 0, 0, 0, 1],
                sub_flags: vec![(true, true); 6],
                conformance_window: true,
                chroma_format_idc: 3,
            },
        ];
        for sps in all {
            let nal = sps_nal(&sps);
            assert_eq!(hevc_sps_reorders(&nal), Some(true));
            for len in 0..nal.len() {
                // Whatever a cut-short SPS gives, it does not panic, and the hvcC around it is refused or read.
                let _ = hevc_sps_reorders(&nal[..len]);
                let record = synthetic::hvcc(&[nal[..len].to_vec()]);
                let _ = hevc_config(&record);
                let _ = hevc_config(&record[..record.len().min(len)]);
            }
        }
    }

    #[test]
    fn short_avcc_says_it_is_short() {
        assert_eq!(
            avc_config(&[1, 0x64, 0, 0x1f, 0xff]).err(),
            Some("avcC too short")
        );
        assert_eq!(
            avc_config(&[1, 0x64, 0, 0x1f, 0xff, 0xe0]).err(),
            Some("avcC too short")
        );
        assert_eq!(avc_config(&[1, 2]).err(), Some("avcC too short"));
        assert_eq!(
            avc_config(&[2, 0x64, 0, 0x1f, 0xff, 0xe0, 0]).err(),
            Some("avcC is not version 1")
        );
    }

    #[test]
    fn sample_entry_is_validated() {
        let avc = [1, 0x64, 0, 0x1f, 0xff, 0xe0, 0];
        let good = params(Codec::H264, entry(b"avc1", b"avcC", &avc));
        let config = stream_config(&good).unwrap();
        assert_eq!(
            (config.record, config.nal_len, config.reorders),
            (&avc[..], 4, false)
        );

        for (codec, bytes) in [
            (Codec::H264, vec![]),
            (Codec::H264, vec![0; 3]),
            (Codec::H264, entry(b"hvc1", b"avcC", &avc)),
            (Codec::H265, entry(b"avc1", b"avcC", &avc)),
            (Codec::H264, entry(b"avc1", b"hvcC", &avc)),
            (Codec::H264, entry(b"avc1", b"avcC", &[1, 2])),
            (
                Codec::H264,
                entry(b"avc1", b"avcC", &[1, 0x64, 0, 0x1f, 0xff]),
            ),
            (
                Codec::H264,
                entry(b"avc1", b"avcC", &[1, 0x64, 0, 0x1f, 0xfe, 0xe0, 0]),
            ),
            (Codec::H265, entry(b"hvc1", b"hvcC", &[1; 23])),
            (Codec::H265, entry(b"hvc1", b"hvcC", &[1; 40])),
        ] {
            assert!(stream_config(&params(codec, bytes)).is_err());
        }
        let mut short = entry(b"avc1", b"avcC", &avc);
        short.truncate(90);
        assert!(stream_config(&params(Codec::H264, short)).is_err());
        let mut zero = (*good).clone();
        zero.width = 0;
        assert_eq!(stream_config(&zero), Err("zero coded size"));
    }
}
