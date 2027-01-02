//! The header of a file of sound, and how the index keeps the blocks of one of its fragments. The fragments themselves are
//! those of a recording ([`crate::mp4::fragment`]), timed in samples, with each block's server time before them.
use crate::{
    Error, Result,
    mp4::{MuxError, Sample},
};
use bytes::Bytes;
use sw_media::{SoundCodec, SoundFormat};

fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let n: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = ((n + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}

/// A descriptor of an MPEG-4 elementary stream. None of ours is longer than one length byte can say.
fn descriptor(tag: u8, parts: &[&[u8]]) -> Option<Vec<u8>> {
    let n: usize = parts.iter().map(|p| p.len()).sum();
    let n = u8::try_from(n).ok().filter(|n| *n < 0x80)?;
    let mut out = vec![tag, n];
    parts.iter().for_each(|p| out.extend_from_slice(p));
    Some(out)
}

fn sample_entry(f: &SoundFormat) -> Option<Vec<u8>> {
    let (kind, extra) = match f.codec {
        SoundCodec::Ulaw => (b"ulaw", vec![]),
        SoundCodec::Alaw => (b"alaw", vec![]),
        SoundCodec::Opus => {
            let mut d = vec![0, f.channels, 0, 0];
            d.extend(f.rate.to_be_bytes());
            d.extend([0, 0, 0]);
            (b"Opus", boxed(b"dOps", &[&d]))
        }
        SoundCodec::Aac => {
            let specific = descriptor(5, &[&f.config])?;
            // AAC, sound, no buffer size or rates said.
            let mut decoder = vec![0x40, 0x15];
            decoder.extend([0; 11]);
            let decoder = descriptor(4, &[&decoder, &specific])?;
            let stream = descriptor(3, &[&[0, 1, 0], &decoder, &descriptor(6, &[&[2]])?])?;
            (b"mp4a", boxed(b"esds", &[&[0; 4], &stream]))
        }
    };
    let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 1];
    entry.extend([0; 8]);
    entry.extend([0, f.channels, 0, 16, 0, 0, 0, 0]);
    // 16.16: what doesn't fit is said by the track's own rate alone.
    entry.extend(u16::try_from(f.rate).unwrap_or(0).to_be_bytes());
    entry.extend([0, 0]);
    Some(boxed(kind, &[&entry, &extra]))
}

/// A file's header for sound of this format, None for a format no header can be written for.
pub(crate) fn init(f: &SoundFormat) -> Option<Vec<u8>> {
    let entry = sample_entry(f)?;
    let matrix: Vec<u8> = [0x10000u32, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000]
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    let mut movie = vec![0; 12];
    movie.extend(1000u32.to_be_bytes());
    movie.extend([0, 0, 0, 0, 0, 1, 0, 0, 1, 0]);
    movie.extend([0; 10]);
    movie.extend(&matrix);
    movie.extend([0; 24]);
    movie.extend(2u32.to_be_bytes());
    let mut track = vec![0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    track.extend([0; 20]);
    track.extend([1, 0, 0, 0]);
    track.extend(&matrix);
    track.extend([0; 8]);
    let mut media = vec![0; 12];
    media.extend(f.rate.to_be_bytes());
    media.extend([0, 0, 0, 0, 0x55, 0xc4, 0, 0]);
    let mut handler = vec![0; 8];
    handler.extend(b"soun");
    handler.extend([0; 13]);
    let one = [0, 0, 0, 0, 0, 0, 0, 1];
    let dref = boxed(b"dref", &[&one, &boxed(b"url ", &[&[0, 0, 0, 1]])]);
    let stbl = boxed(
        b"stbl",
        &[
            &boxed(b"stsd", &[&one, &entry]),
            &boxed(b"stts", &[&[0; 8]]),
            &boxed(b"stsc", &[&[0; 8]]),
            &boxed(b"stsz", &[&[0; 12]]),
            &boxed(b"stco", &[&[0; 8]]),
        ],
    );
    let minf = boxed(
        b"minf",
        &[
            &boxed(b"smhd", &[&[0; 8]]),
            &boxed(b"dinf", &[&dref]),
            &stbl,
        ],
    );
    let mdia = boxed(
        b"mdia",
        &[
            &boxed(b"mdhd", &[&media]),
            &boxed(b"hdlr", &[&handler]),
            &minf,
        ],
    );
    let trak = boxed(b"trak", &[&boxed(b"tkhd", &[&track]), &mdia]);
    let trex = boxed(
        b"trex",
        &[&[
            0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]],
    );
    let mut out = boxed(b"ftyp", &[b"iso6\0\0\0\x01iso6mp41"]);
    out.extend(boxed(
        b"moov",
        &[&boxed(b"mvhd", &[&movie]), &trak, &boxed(b"mvex", &[&trex])],
    ));
    Some(out)
}

/// The sound a header of ours is for. None for any other header: what comes out, written again, is the same header.
pub(crate) fn format(header: &[u8]) -> Option<SoundFormat> {
    let after = |kind: &[u8]| {
        let at = header.windows(kind.len()).position(|w| w == kind)?;
        header.get(at + kind.len()..)
    };
    // The media header's rate comes after its version and two times; the entry starts after the count of entries.
    let rate = u32::from_be_bytes(after(b"mdhd")?.get(12..16)?.try_into().ok()?);
    let entry = after(b"stsd")?.get(12..)?;
    let codec = match entry.get(..4)? {
        b"mp4a" => SoundCodec::Aac,
        b"ulaw" => SoundCodec::Ulaw,
        b"alaw" => SoundCodec::Alaw,
        b"Opus" => SoundCodec::Opus,
        _ => return None,
    };
    let config = match codec {
        // After its version come three descriptors, one in the other, of 2 + 3, 2 + 13 and 2 bytes before the last one's.
        SoundCodec::Aac => {
            let inner = after(b"esds")?.get(4 + 5 + 15..)?;
            let n = usize::from(*inner.get(1)?);
            Bytes::copy_from_slice(inner.get(2..2 + n)?)
        }
        _ => Bytes::new(),
    };
    let found = SoundFormat {
        codec,
        rate,
        channels: *entry.get(21)?,
        config,
    };
    (init(&found).as_deref() == Some(header)).then_some(found)
}

/// A duration in samples, and back. What the files keep is whole samples, so what is read is what was written.
pub(crate) fn samples(us: u32, rate: u32) -> u32 {
    let n = (u64::from(us) * u64::from(rate) + 500_000) / 1_000_000;
    u32::try_from(n).unwrap_or(u32::MAX).max(1)
}
pub(crate) fn micros(samples: u32, rate: u32) -> u32 {
    u32::try_from(u64::from(samples) * 1_000_000 / u64::from(rate.max(1))).unwrap_or(u32::MAX)
}

/// One block of a file, as the index keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub wall: i64,
    /// In samples.
    pub length: u32,
    pub size: u32,
}
impl Block {
    pub fn sample(&self) -> Sample {
        Sample {
            size: self.size,
            duration: self.length,
            key: true,
        }
    }
}

fn put(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}
fn put_signed(out: &mut Vec<u8>, value: i64) {
    put(out, ((value << 1) ^ (value >> 63)) as u64);
}
fn get(from: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = from.split_first()?;
        *from = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}
fn get_signed(from: &mut &[u8]) -> Option<i64> {
    get(from).map(|v| (v >> 1) as i64 ^ -((v & 1) as i64))
}

/// The blocks of one fragment in a few bytes each: most last as long as the one before and follow it at once.
pub(crate) fn pack(blocks: &[Block], rate: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(blocks.len() * 4);
    let (mut next, mut length) = (blocks.first().map_or(0, |b| b.wall), 0);
    for b in blocks {
        put(&mut out, b.size.into());
        put_signed(&mut out, i64::from(b.length) - length);
        put_signed(&mut out, b.wall - next);
        next = b.wall + i64::from(micros(b.length, rate));
        length = b.length.into();
    }
    out
}
/// What [`pack`] made, of a fragment whose first block starts at `wall`.
pub(crate) fn unpack(mut packed: &[u8], wall: i64, rate: u32) -> Result<Vec<Block>> {
    let mut blocks = vec![];
    let (mut next, mut length) = (wall, 0i64);
    while !packed.is_empty() {
        let block = (|| {
            let size = u32::try_from(get(&mut packed)?).ok()?;
            length = length.checked_add(get_signed(&mut packed)?)?;
            let wall = next.checked_add(get_signed(&mut packed)?)?;
            let length = u32::try_from(length).ok()?;
            next = wall.checked_add(micros(length, rate).into())?;
            Some(Block { wall, length, size })
        })();
        blocks.push(block.ok_or(Error::Media(MuxError::Invalid("sound index")))?);
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formats() -> Vec<SoundFormat> {
        let of = |codec, rate, channels, config: &'static [u8]| SoundFormat {
            codec,
            rate,
            channels,
            config: Bytes::from_static(config),
        };
        vec![
            of(SoundCodec::Aac, 16_000, 1, &[0x14, 0x08]),
            of(SoundCodec::Aac, 96_000, 2, &[0x10, 0x10, 0x56, 0xe5, 0]),
            of(SoundCodec::Ulaw, 8_000, 1, &[]),
            of(SoundCodec::Alaw, 16_000, 2, &[]),
            of(SoundCodec::Opus, 48_000, 2, &[]),
        ]
    }

    #[test]
    fn a_header_says_its_format_again_and_passes_for_a_recording_of_one_track() {
        for format in formats() {
            let header = init(&format).unwrap();
            assert_eq!(super::format(&header), Some(format.clone()));
            let mut file = std::io::Cursor::new(&header);
            let whole = crate::mp4::scan(&mut file, |_, _, _| {}).unwrap();
            assert_eq!(whole, header.len() as u64, "{format:?}");
        }
        assert_eq!(
            super::format(include_bytes!("../tests/synthetic-avc.init")),
            None
        );
    }

    #[test]
    fn blocks_come_out_of_the_index_as_they_went_in() {
        let start = 1_798_000_000_000_000;
        let mut blocks: Vec<Block> = (0..16)
            .map(|n| Block {
                wall: start + n * 64_000,
                length: 1024,
                size: 200 + n as u32 * 7,
            })
            .collect();
        let even = pack(&blocks, 16_000);
        assert!(even.len() <= 16 * 5, "{} bytes", even.len());
        // Late, early, short and long ones.
        blocks[3].wall += 900;
        blocks[9].wall -= 40_000;
        blocks[12].length = 17;
        blocks[13].size = 60_000;
        let packed = pack(&blocks, 16_000);
        assert_eq!(unpack(&packed, start, 16_000).unwrap(), blocks);
        assert!(unpack(&packed[..packed.len() - 1], start, 16_000).is_err());
        assert!(unpack(&[], start, 16_000).unwrap().is_empty());
    }
}
