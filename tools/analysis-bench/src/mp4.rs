//! A small reader for the first video track of a plain (not fragmented) MP4, MOV or M4V file: its format, and its
//! access units in decode order with their times. Started from the picture measurements' sample-table reader
//! (`crates/sw-vision/src/test_mp4.rs`), made to return errors rather than panic and to read only what it needs.
//!
//! Error messages never name the file: they end up in `results.json`, which must not carry a path.

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;
use sw_media::{Codec, Parameters};

/// Largest `moov` box read (a 24-hour recording's sample tables fit well inside this).
const MAX_MOOV: u64 = 64 << 20;
/// Largest single sample read.
const MAX_SAMPLE: usize = 16 << 20;
/// Most samples a track may declare (a day at 60 fps is 5.2 million); a larger count is refused before anything
/// is allocated for it.
const MAX_SAMPLES: usize = 10_000_000;

/// The error for a video track in a format `VtDecoder` does not decode (anything but `avc1` and `hvc1`).
#[derive(Debug)]
pub struct CodecNotSupported;

impl std::fmt::Display for CodecNotSupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("codec not supported")
    }
}

impl std::error::Error for CodecNotSupported {}

/// The video track's format.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// H.264 or HEVC.
    pub codec: Codec,
    /// Coded width from the sample entry.
    pub width: u16,
    /// Coded height from the sample entry.
    pub height: u16,
    /// Track duration in seconds (from `mdhd`).
    pub duration_s: f64,
    /// Number of samples in the track.
    pub samples: usize,
}

/// One encoded picture of a clip.
#[derive(Clone, Debug)]
pub struct Unit {
    /// Length-prefixed picture data.
    pub data: Bytes,
    /// True for a sync sample.
    pub key: bool,
    /// Decode time from the start of the track, in microseconds.
    pub at_us: i64,
}

/// A clip's video track read into memory.
pub struct Clip {
    /// Decoder configuration shared by every unit.
    pub parameters: Arc<Parameters>,
    /// Units in decode order.
    pub units: Vec<Unit>,
    /// Time from the first unit to the end of the last, in microseconds.
    pub span_us: i64,
}

/// Reads the video track's format without reading any sample.
pub fn info(path: &Path) -> Result<VideoInfo> {
    let mut file = File::open(path).context("cannot open clip")?;
    let moov = read_moov(&mut file)?;
    Ok(Track::parse(&moov)?.info)
}

/// Reads the units of the first `max_us` microseconds of the clip's video track.
pub fn read(path: &Path, max_us: i64) -> Result<Clip> {
    let mut file = File::open(path).context("cannot open clip")?;
    let moov = read_moov(&mut file)?;
    let track = Track::parse(&moov)?;
    let parameters = Arc::new(Parameters {
        codec: track.info.codec,
        sample_entry: Bytes::from(track.entry.clone()),
        width: track.info.width,
        height: track.info.height,
    });
    let mut units = Vec::new();
    let mut end_us = 0;
    for (i, sample) in track.samples.iter().enumerate() {
        let at_us = track.time_us(sample.decode_time);
        if at_us >= max_us {
            break;
        }
        ensure!(sample.size <= MAX_SAMPLE, "sample larger than 16 MiB");
        let mut data = vec![0u8; sample.size];
        file.read_exact_at(&mut data, sample.offset)
            .context("sample past the end of the file")?;
        let key = track
            .sync
            .as_ref()
            .is_none_or(|s| s.contains(&(i as u32 + 1)));
        end_us = track.time_us(
            sample
                .decode_time
                .checked_add(u64::from(sample.delta))
                .context("sample times overflow")?,
        );
        units.push(Unit {
            data: Bytes::from(data),
            key,
            at_us,
        });
    }
    ensure!(!units.is_empty(), "clip has no video samples");
    ensure!(units[0].key, "clip does not start with a key picture");
    let span_us = end_us.max(units.last().map_or(0, |u| u.at_us) + 1);
    Ok(Clip {
        parameters,
        units,
        span_us,
    })
}

/// Finds the top-level `moov` box and reads its body.
fn read_moov(file: &mut File) -> Result<Vec<u8>> {
    let len = file.metadata().context("cannot read clip metadata")?.len();
    let mut at = 0u64;
    while at.checked_add(8).is_some_and(|e| e <= len) {
        let mut header = [0u8; 16];
        file.read_exact_at(&mut header[..8], at)
            .context("short box header")?;
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = [header[4], header[5], header[6], header[7]];
        let (head, size) = match size32 {
            0 => (8, len - at),
            1 => {
                file.read_exact_at(&mut header[8..16], at.saturating_add(8))
                    .context("short box header")?;
                let mut wide = [0u8; 8];
                wide.copy_from_slice(&header[8..16]);
                (16, u64::from_be_bytes(wide))
            }
            n => (8, u64::from(n)),
        };
        let box_end = at.checked_add(size).filter(|&e| size >= head && e <= len);
        let Some(box_end) = box_end else {
            bail!("box runs past the end of the file");
        };
        if &kind == b"moov" {
            ensure!(size - head <= MAX_MOOV, "moov box larger than 64 MiB");
            let mut body = vec![0u8; (size - head) as usize];
            let mut reader = file.try_clone().context("cannot read clip")?;
            std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start(at + head))
                .context("cannot read clip")?;
            reader.read_exact(&mut body).context("short moov box")?;
            return Ok(body);
        }
        if &kind == b"moof" {
            bail!("fragmented MP4 is not supported");
        }
        at = box_end;
    }
    bail!("no moov box: not an MP4, MOV or M4V file")
}

/// The boxes in `data`: (type, body). Stops at the first malformed box.
fn boxes(mut data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while data.len() >= 8 {
        let size = be32(data, 0).unwrap_or(0) as usize;
        let kind = [data[4], data[5], data[6], data[7]];
        let (head, size) = match size {
            0 => (8, data.len()),
            1 => match be64(data, 8) {
                Some(s) => (16, usize::try_from(s).unwrap_or(usize::MAX)),
                None => break,
            },
            n => (8, n),
        };
        if size < head || size > data.len() {
            break;
        }
        out.push((kind, &data[head..size]));
        data = &data[size..];
    }
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<&'a [u8]> {
    boxes(data)
        .into_iter()
        .find(|(k, _)| k == kind)
        .map(|(_, b)| b)
        .with_context(|| format!("no {} box", String::from_utf8_lossy(kind)))
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn field(b: &[u8], at: usize) -> Result<u32> {
    be32(b, at).context("truncated sample table")
}

struct Sample {
    offset: u64,
    size: usize,
    decode_time: u64,
    delta: u32,
}

struct Track {
    info: VideoInfo,
    entry: Vec<u8>,
    timescale: u32,
    samples: Vec<Sample>,
    sync: Option<HashSet<u32>>,
}

impl Track {
    fn parse(moov: &[u8]) -> Result<Track> {
        let mdia = boxes(moov)
            .into_iter()
            .filter(|(k, _)| k == b"trak")
            .filter_map(|(_, t)| child(t, b"mdia").ok())
            .find(|m| child(m, b"hdlr").ok().and_then(|h| h.get(8..12)) == Some(b"vide"))
            .context("no video track")?;
        let mdhd = child(mdia, b"mdhd")?;
        let (timescale, duration) = match mdhd.first() {
            Some(1) => (field(mdhd, 20)?, be64(mdhd, 24).context("short mdhd")?),
            _ => (field(mdhd, 12)?, u64::from(field(mdhd, 16)?)),
        };
        ensure!(timescale > 0, "zero timescale");
        let stbl = child(child(mdia, b"minf")?, b"stbl")?;
        let stsd = child(stbl, b"stsd")?;
        let entry_len = field(stsd, 8)? as usize;
        let entry = stsd.get(8..8 + entry_len).context("short sample entry")?;
        // Only the sample entries `VtDecoder` takes: parameter sets in the entry (`avc3` and `hev1` carry them in
        // the stream, which it refuses).
        let codec = match entry.get(4..8) {
            Some(b"avc1") => Codec::H264,
            Some(b"hvc1") => Codec::H265,
            _ => bail!(CodecNotSupported),
        };
        let width = be16(entry, 32).context("short sample entry")?;
        let height = be16(entry, 34).context("short sample entry")?;

        let stsz = child(stbl, b"stsz")?;
        let count = field(stsz, 8)? as usize;
        ensure!(count <= MAX_SAMPLES, "track declares too many samples");
        let sizes: Vec<usize> = match field(stsz, 4)? {
            0 => (0..count)
                .map(|i| field(stsz, 12 + 4 * i).map(|v| v as usize))
                .collect::<Result<_>>()?,
            fixed => vec![fixed as usize; count],
        };
        let chunks: Vec<u64> = match child(stbl, b"stco") {
            Ok(stco) => (0..field(stco, 4)? as usize)
                .map(|i| field(stco, 8 + 4 * i).map(u64::from))
                .collect::<Result<_>>()?,
            Err(_) => {
                let co64 = child(stbl, b"co64")?;
                (0..field(co64, 4)? as usize)
                    .map(|i| be64(co64, 8 + 8 * i).context("truncated sample table"))
                    .collect::<Result<_>>()?
            }
        };
        let stsc = child(stbl, b"stsc")?;
        let runs: Vec<(usize, usize)> = (0..field(stsc, 4)? as usize)
            .map(|i| {
                Ok((
                    field(stsc, 8 + 12 * i)? as usize,
                    field(stsc, 12 + 12 * i)? as usize,
                ))
            })
            .collect::<Result<_>>()?;
        let stts = child(stbl, b"stts")?;
        let mut deltas = Vec::with_capacity(count);
        for i in 0..field(stts, 4)? as usize {
            let n = field(stts, 8 + 8 * i)?;
            let d = field(stts, 12 + 8 * i)?;
            deltas.extend(std::iter::repeat_n(d, n.min(count as u32) as usize));
            if deltas.len() >= count {
                break;
            }
        }
        ensure!(
            deltas.len() >= count,
            "time table shorter than the sample table"
        );
        let sync = match child(stbl, b"stss") {
            Ok(stss) => Some(
                (0..field(stss, 4)? as usize)
                    .map(|i| field(stss, 8 + 4 * i))
                    .collect::<Result<HashSet<_>>>()?,
            ),
            Err(_) => None,
        };

        let mut samples = Vec::with_capacity(count);
        let mut decode_time = 0u64;
        'chunks: for (c, &start) in chunks.iter().enumerate() {
            let per_chunk = runs
                .iter()
                .rev()
                .find(|(first, _)| *first <= c + 1)
                .map(|r| r.1)
                .context("chunk without a sample-to-chunk entry")?;
            let mut at = start;
            for _ in 0..per_chunk {
                let i = samples.len();
                if i == count {
                    break 'chunks;
                }
                samples.push(Sample {
                    offset: at,
                    size: sizes[i],
                    decode_time,
                    delta: deltas[i],
                });
                at = at
                    .checked_add(sizes[i] as u64)
                    .context("sample offsets overflow")?;
                decode_time = decode_time
                    .checked_add(u64::from(deltas[i]))
                    .context("sample times overflow")?;
            }
        }
        ensure!(
            samples.len() == count,
            "chunk table shorter than the sample table"
        );
        Ok(Track {
            info: VideoInfo {
                codec,
                width,
                height,
                duration_s: duration as f64 / f64::from(timescale),
                samples: count,
            },
            entry: entry.to_vec(),
            timescale,
            samples,
            sync,
        })
    }

    fn time_us(&self, t: u64) -> i64 {
        i64::try_from(u128::from(t) * 1_000_000 / u128::from(self.timescale)).unwrap_or(i64::MAX)
    }
}

/// Builds a minimal MP4 with one video track (for tests): `samples` of the given sizes, every `key_every`th a sync
/// sample, at `fps` frames a second, with a sample entry of `codec` and `width`×`height` that VideoToolbox will refuse
/// (its parameter sets are empty).
#[cfg(test)]
pub fn synthetic(codec: &[u8; 4], width: u16, height: u16, sizes: &[u32], fps: u32) -> Vec<u8> {
    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    let n = sizes.len() as u32;
    let mut entry = vec![0u8; 78];
    entry[6..8].copy_from_slice(&1u16.to_be_bytes());
    entry[24..26].copy_from_slice(&width.to_be_bytes());
    entry[26..28].copy_from_slice(&height.to_be_bytes());
    let entry = boxed(codec, &entry);
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend_from_slice(&entry);
    let mut stts = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stts.extend_from_slice(&n.to_be_bytes());
    stts.extend_from_slice(&1000u32.to_be_bytes());
    let mut stsz = vec![0u8; 8];
    stsz.extend_from_slice(&n.to_be_bytes());
    for s in sizes {
        stsz.extend_from_slice(&s.to_be_bytes());
    }
    let mut stsc = vec![0, 0, 0, 0, 0, 0, 0, 1];
    for v in [1u32, n, 1] {
        stsc.extend_from_slice(&v.to_be_bytes());
    }
    let mut stss = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stss.extend_from_slice(&1u32.to_be_bytes());
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&(fps * 1000).to_be_bytes());
    mdhd[16..20].copy_from_slice(&(n * 1000).to_be_bytes());
    let mut hdlr = vec![0u8; 24];
    hdlr[8..12].copy_from_slice(b"vide");
    let ftyp = boxed(b"ftyp", b"isom\0\0\0\0isom");
    let data_len: u32 = sizes.iter().sum();
    let mdat = boxed(b"mdat", &vec![0u8; data_len as usize]);
    // The chunk offset points into mdat, which follows ftyp.
    let mut stco = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stco.extend_from_slice(&((ftyp.len() + 8) as u32).to_be_bytes());
    let mut stbl = Vec::new();
    for (k, b) in [
        (b"stsd", stsd),
        (b"stts", stts),
        (b"stsz", stsz),
        (b"stsc", stsc),
        (b"stco", stco),
        (b"stss", stss),
    ] {
        stbl.extend(boxed(k, &b));
    }
    let minf = boxed(b"stbl", &stbl);
    let mut mdia = boxed(b"mdhd", &mdhd);
    mdia.extend(boxed(b"hdlr", &hdlr));
    mdia.extend(boxed(b"minf", &minf));
    let trak = boxed(b"trak", &boxed(b"mdia", &mdia));
    let moov = boxed(b"moov", &trak);
    let mut file = ftyp;
    file.extend(mdat);
    file.extend(moov);
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_format_units_and_times_of_a_synthetic_clip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        std::fs::write(&path, synthetic(b"avc1", 704, 480, &[10, 20, 30, 40], 15)).unwrap();
        let info = info(&path).unwrap();
        assert_eq!(
            (info.codec, info.width, info.height, info.samples),
            (Codec::H264, 704, 480, 4)
        );
        assert!((info.duration_s - 4.0 / 15.0).abs() < 1e-9);
        let clip = read(&path, i64::MAX).unwrap();
        let sizes: Vec<usize> = clip.units.iter().map(|u| u.data.len()).collect();
        assert_eq!(sizes, [10, 20, 30, 40]);
        let keys: Vec<bool> = clip.units.iter().map(|u| u.key).collect();
        assert_eq!(keys, [true, false, false, false]);
        assert_eq!(clip.units[3].at_us, 200_000);
        assert_eq!(clip.span_us, 266_666);
        // A limit keeps only the units before it.
        assert_eq!(read(&path, 100_000).unwrap().units.len(), 2);
    }

    #[test]
    fn refuses_other_files_without_naming_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("distinctive-name.mp4");
        std::fs::write(&path, b"not a movie at all").unwrap();
        let err = format!("{:#}", info(&path).unwrap_err());
        assert!(!err.contains("distinctive"), "{err}");
        std::fs::write(&path, synthetic(b"mp4v", 64, 64, &[1], 15)).unwrap();
        assert!(info(&path).is_err());
        let missing = format!(
            "{:#}",
            info(&dir.path().join("missing-name.mp4")).unwrap_err()
        );
        assert!(!missing.contains("missing-name"), "{missing}");
    }

    #[test]
    fn a_box_whose_size_overflows_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let mut file = 8u32.to_be_bytes().to_vec();
        file.extend_from_slice(b"ftyp");
        file.extend_from_slice(&1u32.to_be_bytes());
        file.extend_from_slice(b"free");
        file.extend_from_slice(&u64::MAX.to_be_bytes());
        file.extend_from_slice(&[0u8; 32]);
        std::fs::write(&path, file).unwrap();
        assert!(info(&path).is_err());
        assert!(read(&path, i64::MAX).is_err());
    }

    #[test]
    fn a_sample_count_past_the_bound_is_refused_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let mut file = synthetic(b"avc1", 64, 64, &[8], 15);
        // stsz: version and flags, then the fixed sample size and the count.
        let at = file.windows(4).position(|w| w == b"stsz").unwrap() + 4;
        file[at + 4..at + 8].copy_from_slice(&8u32.to_be_bytes());
        file[at + 8..at + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        std::fs::write(&path, file).unwrap();
        let err = format!("{:#}", info(&path).unwrap_err());
        assert!(err.contains("samples"), "{err}");
    }
}
