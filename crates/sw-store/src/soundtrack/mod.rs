//! The second track of a file that is handed out: sound beside the pictures.
//!
//! What players do with such a track was tried in Chrome, Firefox, Safari's engine and macOS's own player
//! (`crates/sw-server/tests/clip_sound`), and the track is made the way all of them get right:
//!
//! - **The camera's bytes, as sent.** AAC and Opus go in as they are. G.711 becomes FLAC ([`flac`]), as Firefox plays no G.711
//!   in an MP4.
//! - **Players count samples.** Once sound plays, its blocks follow each other, whatever times the file gives them. So there
//!   are no holes: where there is no sound, silence of the same kind stands in its place. And each block's time in the file is
//!   the number of samples before it, and nothing else.
//! - **The track begins with the first picture.** macOS takes no notice of a track that begins later.
//! - **AAC is heard as it stands.** macOS and Safari leave out the first 2,112 samples of a file with AAC, as iTunes' encoder
//!   puts that many before the sound, unless the file has an edit list and says from which block on a decoder is ready.
pub(crate) mod flac;

use crate::mp4::{self, MuxError, Sample};
use bytes::Bytes;
use flac::Law;
use mp4_atom::{
    AnySampleGroupEntry, Audio, Codec, Decode, Dfla, Dops, Edts, Elst, ElstEntry, Encode,
    FixedPoint, Flac, FlacMetadataBlock, Ftyp, Moov, Mp4a, Opus, Sbgp, SbgpEntry, Sgpd, SgpdEntry,
    Smhd, Trak, Trex, esds,
};
use sw_media::{SoundCodec, SoundFormat, SoundSample, SoundTrack};

type Result<T> = std::result::Result<T, MuxError>;

/// The samples of an AAC block.
const AAC: u32 = 1024;
/// The shortest Opus packet, 2.5 ms, and the longest, 120 ms.
const OPUS: u32 = 120;
const LONGEST_OPUS: u32 = 5_760;

/// How a camera's sound goes into the file.
#[derive(Clone, Debug)]
pub(crate) struct Coding {
    codec: SoundCodec,
    pub rate: u32,
    pub channels: u8,
}

impl Coding {
    /// The way for a format, and the track it makes.
    pub fn of(format: &SoundFormat) -> Result<(Self, SoundTrack)> {
        let invalid = || MuxError::Invalid("sound format");
        let SoundFormat {
            codec, channels, ..
        } = *format;
        // Opus is always heard at this rate, whatever it was made from.
        let rate = match codec {
            SoundCodec::Opus => 48_000,
            _ => format.rate,
        };
        if !(1..=2).contains(&channels) || !(1..=192_000).contains(&rate) {
            return Err(invalid());
        }
        let audio = Audio {
            data_reference_index: 1,
            channel_count: channels.into(),
            sample_size: 16,
            // A higher rate doesn't fit. Players go by the codec's own description.
            sample_rate: u16::try_from(rate).unwrap_or(0).into(),
        };
        let (entry, name) = match codec {
            SoundCodec::Aac => {
                let (kind, short) = aac(&format.config).ok_or_else(invalid)?;
                // Anything else has blocks of another length than 1,024 samples.
                if kind != 2 || short {
                    return Err(invalid());
                }
                let entry = Mp4a {
                    audio,
                    esds: esds::Esds {
                        es_desc: esds::EsDescriptor {
                            es_id: 2,
                            dec_config: esds::DecoderConfig {
                                object_type_indication: 0x40,
                                stream_type: 5,
                                dec_specific: Some(esds::DecoderSpecific {
                                    profile: 0,
                                    freq_index: 0,
                                    chan_conf: 0,
                                    raw: format.config.to_vec(),
                                }),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    },
                    btrt: None,
                    taic: None,
                };
                (Codec::Mp4a(entry), format!("mp4a.40.{kind}"))
            }
            SoundCodec::Opus => {
                let dops = Dops {
                    output_channel_count: channels,
                    pre_skip: 0,
                    input_sample_rate: format.rate,
                    output_gain: 0,
                    channel_mapping: None,
                };
                let entry = Opus {
                    audio,
                    dops,
                    btrt: None,
                };
                (Codec::Opus(entry), "opus".into())
            }
            SoundCodec::Ulaw | SoundCodec::Alaw => {
                let info = FlacMetadataBlock::StreamInfo {
                    minimum_block_size: (rate / 10) as u16,
                    maximum_block_size: (rate / 10) as u16,
                    minimum_frame_size: [0; 3].into(),
                    maximum_frame_size: [0; 3].into(),
                    sample_rate: rate,
                    num_channels_minus_one: channels - 1,
                    bits_per_sample_minus_one: 15,
                    number_of_interchannel_samples: 0,
                    md5_checksum: vec![0; 16],
                };
                let dfla = Dfla { blocks: vec![info] };
                (Codec::Flac(Flac { audio, dfla }), "flac".into())
            }
        };
        let mut bytes = vec![];
        entry.encode(&mut bytes)?;
        let coding = Self {
            codec,
            rate,
            channels,
        };
        let track = SoundTrack {
            entry: bytes.into(),
            rate,
            codec: name,
        };
        Ok((coding, track))
    }

    /// Microseconds as samples, to the nearest.
    pub fn samples(&self, us: i64) -> i64 {
        let samples = i128::from(us) * i128::from(self.rate) + 500_000;
        samples.div_euclid(1_000_000) as i64
    }
    /// Samples as microseconds, never too few.
    pub fn us(&self, samples: i64) -> i64 {
        let rate = i128::from(self.rate);
        (i128::from(samples) * 1_000_000 + rate - 1).div_euclid(rate) as i64
    }

    pub fn law(&self) -> Option<Law> {
        match self.codec {
            SoundCodec::Ulaw => Some(Law::Mu),
            SoundCodec::Alaw => Some(Law::A),
            SoundCodec::Aac | SoundCodec::Opus => None,
        }
    }

    /// The samples of a camera's block, or None for one that can't be. Players go by the block itself, so a duration that is
    /// off by a hair is none.
    pub fn length(&self, bytes: u32, duration_us: u32) -> Option<u32> {
        let (samples, most) = match self.codec {
            SoundCodec::Aac => (AAC, AAC),
            SoundCodec::Opus => {
                let samples = self.samples(duration_us.into()) as u32;
                ((samples + OPUS / 2) / OPUS * OPUS, LONGEST_OPUS)
            }
            _ => (bytes / u32::from(self.channels), self.rate * 10),
        };
        (bytes > 0 && (1..=most).contains(&samples)).then_some(samples)
    }

    /// The places of the sound of a part of a longer file have so many samples each. Blocks of any usual length fill one
    /// exactly.
    pub fn place(&self) -> u32 {
        match self.codec {
            SoundCodec::Aac => AAC,
            SoundCodec::Opus => LONGEST_OPUS,
            _ => self.rate / 10,
        }
    }

    /// At least what so many samples take as silence, in fragments with `overhead` bytes each. Only Opus can have sound that
    /// is smaller, in blocks that are longer than those of silence.
    pub fn least(&self, samples: u64, overhead: usize) -> usize {
        if self.codec != SoundCodec::Opus {
            return 0;
        }
        // A quarter of a second of silence: twelve blocks of 20 ms and one of 10, each 3 bytes and 12 in the list.
        (samples * (overhead as u64 + 13 * 15)).div_ceil(12_000) as usize
    }

    /// Silence comes in so many samples, or a multiple of it.
    pub fn unit(&self) -> u32 {
        match self.codec {
            SoundCodec::Aac => AAC,
            SoundCodec::Opus => OPUS,
            SoundCodec::Ulaw | SoundCodec::Alaw => 1,
        }
    }

    /// The samples of every block, where the codec is ours to cut.
    pub fn cut(&self) -> Option<u32> {
        self.law().map(|_| self.rate / 10)
    }

    /// A block of FLAC with these samples, or silent. `at` counts the samples before it, which are whole blocks.
    pub fn flac(&self, at: u64, length: u32, sound: Option<&[i16]>) -> Bytes {
        let (number, empty) = (self.number(at, length), self.law().map_or(0, Law::empty));
        match sound {
            Some(sound) => flac::block(number, self.rate, self.channels, empty, sound),
            None => flac::silence(number, self.rate, self.channels, length as u16),
        }
        .into()
    }
    /// How many bytes that is, for one with sound.
    pub fn flac_size(&self, at: u64, length: u32) -> usize {
        let (number, empty) = (self.number(at, length), self.law().map_or(0, Law::empty));
        flac::size(number, self.rate, self.channels, empty, length as u16)
    }
    fn number(&self, at: u64, length: u32) -> u32 {
        (at / u64::from(length.max(1))) as u32 & 0x7fff_ffff
    }

    /// The blocks that `samples` of silence make, a multiple of [`Self::unit`].
    pub fn silent_blocks(&self, mut samples: u32) -> Vec<u32> {
        let lengths: &[u32] = match self.codec {
            SoundCodec::Aac => &[AAC],
            _ => &[960, 480, 240, OPUS],
        };
        let mut blocks = vec![];
        for length in lengths {
            while samples >= *length {
                blocks.push(*length);
                samples -= length;
            }
        }
        blocks
    }

    /// A block of silence, AAC or Opus, as long as one that [`Self::length`] gives.
    pub fn silence(&self, samples: u32) -> Bytes {
        let stereo = self.channels == 2;
        match self.codec {
            // One channel, or a pair without a common window, each without a single band of sound.
            SoundCodec::Aac if stereo => Bytes::from_static(&[0x20, 0, 0, 0, 0, 0, 0x0e]),
            SoundCodec::Aac => Bytes::from_static(&[0, 0, 0, 7]),
            _ => {
                let kinds = [(960, 0xf8), (480, 0xf0), (240, 0xe8)];
                let fits = kinds.into_iter().find(|(n, _)| samples.is_multiple_of(*n));
                let (length, kind) = fits.unwrap_or((OPUS, 0xe0));
                let frames = samples / length;
                let kind = kind | u8::from(stereo) << 2;
                // Each frame has the flag for silence and nothing else.
                let mut packet = match frames {
                    1 => vec![kind],
                    _ => vec![kind | 3, frames as u8],
                };
                packet.extend([0xff, 0xfe].repeat(frames as usize));
                packet.into()
            }
        }
    }
}

/// The kind of AAC, and whether its blocks are the short ones, of 960 samples. None for a description that is cut short.
fn aac(config: &[u8]) -> Option<(u8, bool)> {
    let bits = config.iter().take(8).enumerate();
    let bits = bits.fold(0u64, |all, (n, byte)| {
        all | u64::from(*byte) << (56 - 8 * n)
    });
    let at = |from: u32, count: u32| bits << from >> (64 - count);
    // A rate that is written out takes 24 bits more.
    let behind = if at(5, 4) == 15 { 37 } else { 13 };
    (config.len() * 8 > behind as usize).then_some((at(0, 5) as u8, at(behind, 1) == 1))
}

/// The beginning of a file of pictures alone, with a sound track added to it.
pub(crate) fn init(pictures: &[u8], track: &SoundTrack) -> Result<Vec<u8>> {
    let mut rest = pictures;
    let ftyp = Ftyp::decode(&mut rest)?;
    let mut moov = Moov::decode(&mut rest)?;
    let like = moov.trak.first().ok_or(MuxError::Invalid("no track"))?;
    let mut sound = Trak::default();
    sound.tkhd.track_id = 2;
    sound.tkhd.enabled = true;
    sound.tkhd.in_movie = true;
    sound.tkhd.volume = 1.into();
    sound.mdia.mdhd.timescale = track.rate;
    sound.mdia.mdhd.language = "und".into();
    sound.mdia.hdlr.handler = b"soun".into();
    sound.mdia.minf.smhd = Some(Smhd::default());
    sound.mdia.minf.dinf = like.mdia.minf.dinf.clone();
    sound.mdia.minf.stbl.stco = like.mdia.minf.stbl.stco.clone();
    let entry = Codec::decode(&mut &track.entry[..])?;
    if matches!(entry, Codec::Mp4a(_)) {
        as_it_stands(&mut sound);
    }
    sound.mdia.minf.stbl.stsd.codecs.push(entry);
    moov.trak.push(sound);
    moov.mvhd.next_track_id = 3;
    let mvex = moov.mvex.as_mut().ok_or(MuxError::Invalid("no mvex"))?;
    mvex.trex.push(Trex {
        track_id: 2,
        default_sample_description_index: 1,
        ..Default::default()
    });
    let mut out = vec![];
    ftyp.encode(&mut out)?;
    moov.encode(&mut out)?;
    Ok(out)
}

/// Says that nothing of an AAC track is to be left out: an edit that begins with its first sample, and the group that every
/// block is ready one block after the decoder began. macOS goes by the two together.
fn as_it_stands(track: &mut Trak) {
    track.edts = Some(Edts {
        elst: Some(Elst {
            entries: vec![ElstEntry {
                segment_duration: 0,
                media_time: Some(0),
                media_rate: FixedPoint::new(1, 0),
            }],
        }),
    });
    let kind = b"roll".into();
    let before = (-1i16).to_be_bytes().to_vec();
    track.mdia.minf.stbl.sgpd.push(Sgpd {
        grouping_type: kind,
        default_length: Some(2),
        default_group_description_index: None,
        static_group_description: false,
        static_mapping: false,
        essential: false,
        entries: vec![SgpdEntry {
            description_length: None,
            entry: AnySampleGroupEntry::UnknownGroupingType(kind, before),
        }],
    });
    track.mdia.minf.stbl.sbgp.push(Sbgp {
        grouping_type: kind,
        grouping_type_parameter: None,
        entries: vec![SbgpEntry {
            sample_count: 0,
            group_description_index: 1,
        }],
    });
}

/// What stands before the blocks of a fragment with sound, as long for every number and time.
pub(crate) fn header(seq: u32, tick: u64, samples: &[Sample]) -> Result<Vec<u8>> {
    let mut out = mp4::fragment(seq, u64::MAX, samples)?;
    let missing = MuxError::Invalid("missing generated box");
    let at = |name: &[u8; 4]| out.windows(4).position(|w| w == name);
    let (Some(tfhd), Some(tfdt)) = (at(b"tfhd"), at(b"tfdt")) else {
        return Err(missing);
    };
    // Behind the name and the version, and the time has 8 bytes.
    let (Some(track), Some(1)) = (out.get(tfhd + 8..tfhd + 12), out.get(tfdt + 4)) else {
        return Err(missing);
    };
    debug_assert_eq!(track, [0, 0, 0, 1]);
    out[tfhd + 11] = 2;
    out[tfdt + 8..tfdt + 16].copy_from_slice(&tick.to_be_bytes());
    Ok(out)
}

/// A whole fragment of `blocks`. With `size` it is made exactly that long, by bytes behind the blocks that belong to none.
pub(crate) fn fragment(
    seq: u32,
    tick: u64,
    blocks: &[SoundSample],
    size: Option<usize>,
) -> Result<Vec<u8>> {
    let sample = |block: &SoundSample| {
        let size =
            u32::try_from(block.data.len()).map_err(|_| MuxError::Invalid("block too large"))?;
        Ok(Sample {
            size,
            duration: block.ticks,
            key: true,
        })
    };
    let samples = blocks.iter().map(sample).collect::<Result<Vec<_>>>()?;
    let mut out = header(seq, tick, &samples)?;
    let begins = out.len() - 8;
    for block in blocks {
        out.extend_from_slice(&block.data);
    }
    if let Some(size) = size {
        if size < out.len() {
            return Err(MuxError::Invalid("fragment too large"));
        }
        out.resize(size, 0);
        let whole = u32::try_from(size - begins);
        let whole = whole.map_err(|_| MuxError::Invalid("fragment too large"))?;
        out[begins..begins + 4].copy_from_slice(&whole.to_be_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(codec: SoundCodec, rate: u32) -> SoundFormat {
        SoundFormat {
            codec,
            rate,
            channels: 1,
            config: Bytes::from_static(&[0x14, 0x08]),
        }
    }

    #[test]
    fn silence_has_the_length_it_should() {
        let (aac, _) = Coding::of(&format(SoundCodec::Aac, 16_000)).unwrap();
        assert_eq!(aac.silent_blocks(2048), [1024, 1024]);
        // Whatever is said of its duration, and a hair off for Opus.
        assert_eq!(aac.length(9, 63_000), Some(1024));
        let (opus, _) = Coding::of(&format(SoundCodec::Opus, 48_000)).unwrap();
        assert_eq!(opus.silent_blocks(2_640), [960, 960, 480, 240]);
        // 60 ms in one packet of three frames.
        assert_eq!(opus.silence(2_880)[..2], [0xfb, 3]);
        assert_eq!(opus.silence(600)[..2], [0xe3, 5]);
        assert_eq!(opus.length(9, 59_990), Some(2_880));
        assert!(opus.length(9, 130_000).is_none() && opus.length(0, 20_000).is_none());
        // Blocks of 960 samples, and a description that is cut short.
        for config in [&[0x14, 0x0c][..], &[0x14]] {
            let mut odd = format(SoundCodec::Aac, 16_000);
            odd.config = Bytes::copy_from_slice(config);
            assert!(Coding::of(&odd).is_err());
        }
    }

    #[test]
    fn a_fragment_is_as_long_as_it_was_said_to_be() {
        let block = |data| SoundSample {
            data: Bytes::from_static(data),
            ticks: 1024,
        };
        let blocks = [block(b"one"), block(b"two")];
        let plain = fragment(1, 5, &blocks, None).unwrap();
        assert!(plain.ends_with(b"onetwo"));
        let longer = fragment(1, 5, &blocks, Some(plain.len() + 3)).unwrap();
        assert!(longer.ends_with(b"onetwo\0\0\0") && longer.len() == plain.len() + 3);
        let size = &longer[longer.len() - 17..longer.len() - 13];
        assert_eq!(size, 17u32.to_be_bytes());
        assert!(fragment(1, 5, &blocks, Some(plain.len() - 1)).is_err());
    }
}
