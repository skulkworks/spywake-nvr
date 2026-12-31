//! Single-track, 90 kHz fragmented MP4 framing and recovery.
use mp4_atom::*;
use std::io::{Read, Seek, SeekFrom};
use thiserror::Error;

/// Invalid media, malformed boxes or an I/O failure.
#[derive(Debug, Error)]
pub enum MuxError {
    /// Invalid or unsupported MP4 box.
    #[error(transparent)]
    Atom(#[from] mp4_atom::Error),
    /// File or stream I/O failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Data violates the recorder profile.
    #[error("unsupported or damaged recording: {0}")]
    Invalid(&'static str),
}
type Result<T> = std::result::Result<T, MuxError>;
pub const RATE: u32 = 90_000;
fn display_width(width: u16, pasp: Option<&Pasp>) -> Result<FixedPoint<u16>> {
    let (h, v) = pasp.map_or((1, 1), |p| (p.h_spacing, p.v_spacing));
    if v == 0 || h == 0 {
        return Err(MuxError::Invalid("invalid pixel aspect"));
    }
    let fixed = (u64::from(width) * 65536 * u64::from(h) + u64::from(v) / 2) / u64::from(v);
    Ok(FixedPoint::new(
        (fixed >> 16)
            .try_into()
            .map_err(|_| MuxError::Invalid("display width overflow"))?,
        fixed as u16,
    ))
}
pub fn init(entry: &[u8], width: u16, height: u16) -> Result<Vec<u8>> {
    let codec = Codec::decode(&mut &entry[..])?;
    let mut track = Trak {
        tkhd: Tkhd {
            track_id: 1,
            enabled: true,
            in_movie: true,
            width: display_width(
                width,
                match &codec {
                    Codec::Avc1(c) => c.pasp.as_ref(),
                    Codec::Hvc1(c) => c.pasp.as_ref(),
                    _ => None,
                },
            )?,
            height: FixedPoint::new(height, 0),
            ..Default::default()
        },
        ..Default::default()
    };
    track.mdia.mdhd.timescale = RATE;
    track.mdia.mdhd.language = "und".into();
    track.mdia.hdlr.handler = b"vide".into();
    track.mdia.minf.vmhd = Some(Vmhd::default());
    track
        .mdia
        .minf
        .dinf
        .dref
        .entries
        .push(DrefEntry::Url(Url::default()));
    track.mdia.minf.stbl.stsd.codecs.push(codec);
    track.mdia.minf.stbl.stco = Some(Stco::default());
    let mut moov = Moov::default();
    moov.mvhd.rate = FixedPoint::new(1, 0);
    moov.mvhd.next_track_id = 2;
    moov.trak.push(track);
    moov.mvex = Some(Mvex {
        mehd: None,
        trex: vec![Trex {
            track_id: 1,
            default_sample_description_index: 1,
            ..Default::default()
        }],
    });
    let mut buf = Vec::new();
    Ftyp {
        major_brand: b"iso6".into(),
        minor_version: 1,
        compatible_brands: vec![b"iso6".into(), b"mp41".into()],
    }
    .encode(&mut buf)?;
    moov.encode(&mut buf)?;
    Ok(buf)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub size: u32,
    pub duration: u32,
    pub key: bool,
}
/// Returns moof and the mdat header. Callers stream sample payloads separately.
pub fn fragment(seq: u32, start: u64, samples: &[Sample]) -> Result<Vec<u8>> {
    if samples.len() > 65536 {
        return Err(MuxError::Invalid("too many samples"));
    }
    let size = samples
        .iter()
        .try_fold(8u32, |n, s| n.checked_add(s.size))
        .ok_or(MuxError::Invalid("fragment too large"))?;
    let entries = samples
        .iter()
        .map(|s| TrunEntry {
            size: Some(s.size),
            duration: Some(s.duration),
            flags: Some(if s.key { 0x02000000 } else { 0x01010000 }),
            cts: None,
        })
        .collect::<Vec<_>>();
    let moof = Moof {
        mfhd: Mfhd {
            sequence_number: seq,
        },
        traf: vec![Traf {
            tfhd: Tfhd {
                track_id: 1,
                default_base_is_moof: true,
                ..Default::default()
            },
            tfdt: Some(Tfdt {
                base_media_decode_time: start,
            }),
            trun: vec![Trun {
                data_offset: Some(0),
                samples: entries.into(),
            }],
            ..Default::default()
        }],
    };
    let mut out = Vec::new();
    moof.encode(&mut out)?;
    // The trun data offset is the first optional field after full-box flags and sample count.
    fn child(bytes: &[u8], parent: usize, kind: &[u8; 4]) -> Result<usize> {
        let mut pos = parent + 8;
        while pos + 8 <= bytes.len() {
            let n = u32::from_be_bytes(
                bytes[pos..pos + 4]
                    .try_into()
                    .map_err(|_| MuxError::Invalid("box size"))?,
            ) as usize;
            if n < 8 || n > bytes.len() - pos {
                break;
            }
            if &bytes[pos + 4..pos + 8] == kind {
                return Ok(pos);
            }
            pos += n;
        }
        Err(MuxError::Invalid("missing generated box"))
    }
    let trun = child(&out, child(&out, 0, b"traf")?, b"trun")?;
    let offset = (out.len() + 8) as i32;
    out[trun + 16..trun + 20].copy_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(b"mdat");
    Ok(out)
}

fn header<R: Read + Seek>(r: &mut R, end: u64) -> Result<Option<([u8; 4], u32)>> {
    if end.saturating_sub(r.stream_position()?) < 8 {
        return Ok(None);
    }
    let mut size = [0; 4];
    let mut kind = [0; 4];
    r.read_exact(&mut size)?;
    r.read_exact(&mut kind)?;
    let size = u32::from_be_bytes(size);
    if size < 8 {
        return Err(MuxError::Invalid("invalid atom length"));
    }
    if u64::from(size - 8) > end - r.stream_position()? {
        return Ok(None);
    }
    Ok(Some((kind, size)))
}
fn body<R: Read>(r: &mut R, size: u32) -> Result<Vec<u8>> {
    if size > 4_194_304 {
        return Err(MuxError::Invalid("oversized metadata"));
    }
    let mut buf = vec![0; size as usize - 8];
    r.read_exact(&mut buf)?;
    Ok(buf)
}
/// Returns the byte after the last complete moof/mdat pair, or zero for an incomplete init.
#[cfg(test)]
pub fn scan<R: Read + Seek>(r: &mut R, mut visit: impl FnMut(u64, u64, Sample)) -> Result<u64> {
    scan_timed(r, |off, tick, s, _| visit(off, tick, s))
}
/// Wall times are optional for files written by the first prototype.
#[cfg(test)]
pub fn scan_timed<R: Read + Seek>(
    r: &mut R,
    visit: impl FnMut(u64, u64, Sample, Option<i64>),
) -> Result<u64> {
    scan_timed_until(r, visit, || false)
}

pub fn scan_timed_until<R: Read + Seek>(
    r: &mut R,
    mut visit: impl FnMut(u64, u64, Sample, Option<i64>),
    stopped: impl Fn() -> bool,
) -> Result<u64> {
    let end = r.seek(SeekFrom::End(0))?;
    r.rewind()?;
    for expected in [*b"ftyp", *b"moov"] {
        let Some((kind, n)) = header(r, end)? else {
            return Ok(0);
        };
        if kind != expected {
            return Err(MuxError::Invalid("unexpected init atom"));
        }
        let mut atom = n.to_be_bytes().to_vec();
        atom.extend(kind);
        atom.extend(body(r, n)?);
        if kind == *b"ftyp" {
            Ftyp::decode(&mut &atom[..])?;
        } else {
            let moov = Moov::decode(&mut &atom[..])?;
            if moov.trak.len() != 1 || moov.mvex.is_none() {
                return Err(MuxError::Invalid("invalid recording track"));
            }
        }
    }
    let mut valid = r.stream_position()?;
    loop {
        if stopped() {
            return Err(std::io::Error::other("archive scan interrupted").into());
        }
        let mut pending = Vec::new();
        let outcome = (|| -> Result<Option<u64>> {
            let Some((kind, n)) = header(r, end)? else {
                return Ok(None);
            };
            let mut walls = Vec::new();
            let (kind, n) = if &kind == b"swwc" || &kind == b"free" {
                let payload = body(r, n)?;
                let data = if &kind == b"free" {
                    payload
                        .strip_prefix(b"swwc")
                        .ok_or(MuxError::Invalid("missing wall magic"))?
                } else {
                    &payload
                };
                if data.len() % 8 != 0 {
                    return Err(MuxError::Invalid("bad wall times"));
                }
                for v in data.as_chunks::<8>().0 {
                    walls.push(i64::from_be_bytes(*v));
                }
                let Some(h) = header(r, end)? else {
                    return Ok(None);
                };
                h
            } else {
                (kind, n)
            };
            if &kind != b"moof" {
                return Err(MuxError::Invalid("expected moof"));
            }
            let mut encoded = n.to_be_bytes().to_vec();
            encoded.extend_from_slice(&kind);
            encoded.extend(body(r, n)?);
            let moof = Moof::decode(&mut &encoded[..])?;
            let Some((kind, size)) = header(r, end)? else {
                return Ok(None);
            };
            if &kind != b"mdat" {
                return Err(MuxError::Invalid("expected mdat"));
            }
            let mut offset = r.stream_position()?;
            let next = offset + u64::from(size - 8);
            let traf = moof.traf.first().ok_or(MuxError::Invalid("missing traf"))?;
            let mut tick = traf
                .tfdt
                .as_ref()
                .ok_or(MuxError::Invalid("missing tfdt"))?
                .base_media_decode_time;
            let run = traf.trun.first().ok_or(MuxError::Invalid("missing trun"))?;
            if run.data_offset != Some(n as i32 + 8) || run.samples.len() > 65536 {
                return Err(MuxError::Invalid("invalid run"));
            }
            if !walls.is_empty() && walls.len() != run.samples.len() {
                return Err(MuxError::Invalid("wall count"));
            }
            for (i, entry) in run.samples.iter().enumerate() {
                let sample = Sample {
                    duration: entry
                        .duration
                        .ok_or(MuxError::Invalid("missing duration"))?,
                    size: entry.size.ok_or(MuxError::Invalid("missing size"))?,
                    key: entry.flags.ok_or(MuxError::Invalid("missing flags"))? & 0x10000 == 0,
                };
                pending.push((offset, tick, sample, walls.get(i).copied()));
                offset += u64::from(sample.size);
                tick = tick
                    .checked_add(u64::from(sample.duration))
                    .ok_or(MuxError::Invalid("timestamp overflow"))?;
            }
            if offset != next {
                return Err(MuxError::Invalid("mdat and trun disagree"));
            }
            r.seek(SeekFrom::Start(next))?;
            Ok(Some(next))
        })();
        match outcome {
            Ok(Some(next)) => {
                for (off, tick, sample, wall) in pending {
                    visit(off, tick, sample, wall);
                }
                valid = next;
            }
            Err(MuxError::Io(e)) => return Err(e.into()),
            Ok(None) | Err(_) => break,
        }
    }
    Ok(valid)
}
pub fn read_init<R: Read + Seek>(r: &mut R) -> Result<Vec<u8>> {
    r.rewind()?;
    let mut bytes = Vec::new();
    for expected in [*b"ftyp", *b"moov"] {
        let (kind, n) = header(r, u64::MAX)?.ok_or(MuxError::Invalid("missing init"))?;
        if kind != expected {
            return Err(MuxError::Invalid("unexpected init atom"));
        }
        bytes.extend_from_slice(&n.to_be_bytes());
        bytes.extend(kind);
        bytes.extend(body(r, n)?);
    }
    Ok(bytes)
}

pub(crate) fn parameters(init: &[u8]) -> Result<sw_media::Parameters> {
    let mut r = init;
    Ftyp::decode(&mut r)?;
    let moov = Moov::decode(&mut r)?;
    let entry = moov
        .trak
        .first()
        .and_then(|t| t.mdia.minf.stbl.stsd.codecs.first())
        .ok_or(MuxError::Invalid("missing video configuration"))?;
    let codec = match entry {
        Codec::Avc1(_) => sw_media::Codec::H264,
        Codec::Hvc1(_) => sw_media::Codec::H265,
        _ => return Err(MuxError::Invalid("unsupported video configuration")),
    };
    let mut bytes = Vec::new();
    entry.encode(&mut bytes)?;
    let dimensions = bytes
        .get(32..36)
        .ok_or(MuxError::Invalid("short visual sample entry"))?;
    let width = u16::from_be_bytes([dimensions[0], dimensions[1]]);
    let height = u16::from_be_bytes([dimensions[2], dimensions[3]]);
    Ok(sw_media::Parameters {
        codec,
        width,
        height,
        sample_entry: bytes.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anamorphic_track_display_width() {
        assert_eq!(
            display_width(
                704,
                Some(&Pasp {
                    h_spacing: 10,
                    v_spacing: 11
                })
            )
            .unwrap(),
            FixedPoint::new(640, 0)
        );
    }
    #[test]
    fn incomplete_payload_is_never_indexed() {
        let prefix = include_bytes!("../tests/synthetic-avc.init");
        let samples = [
            Sample {
                size: 4,
                duration: 4500,
                key: true,
            },
            Sample {
                size: 3,
                duration: 4500,
                key: false,
            },
        ];
        let mut file = prefix.to_vec();
        file.extend(fragment(1, 0, &samples).unwrap());
        file.extend(b"abcdefg");
        for n in prefix.len()..file.len() {
            assert_eq!(
                scan(&mut std::io::Cursor::new(&file[..n]), |_, _, _| panic!()).unwrap(),
                prefix.len() as u64
            );
        }
        let mut found = vec![];
        assert_eq!(
            scan(&mut std::io::Cursor::new(&file), |offset, tick, s| found
                .push((offset, tick, s)))
            .unwrap(),
            file.len() as u64
        );
        assert_eq!(found[1], (file.len() as u64 - 3, 4500, samples[1]));
    }
}
