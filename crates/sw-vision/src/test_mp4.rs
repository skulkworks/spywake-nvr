//! Test-only: reads the access units of an MP4 file.

use std::path::Path;
use std::sync::Arc;
use sw_media::{AccessUnit, Codec, Parameters};

/// The boxes in `data`: (type, body).
fn boxes(mut data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while data.len() >= 8 {
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = data[4..8].try_into().unwrap();
        let (header, size) = match size {
            0 => (8, data.len()),
            1 => (
                16,
                u64::from_be_bytes(data[8..16].try_into().unwrap()) as usize,
            ),
            n => (8, n),
        };
        out.push((kind, &data[header..size]));
        data = &data[size..];
    }
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
    boxes(data)
        .into_iter()
        .find(|(k, _)| k == kind)
        .map(|(_, b)| b)
        .unwrap_or_else(|| panic!("no {} box", String::from_utf8_lossy(kind)))
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// Reads the first video track of an MP4 (not fragmented) into access units, in decode order: H.264 (`avc1`) or HEVC
/// (`hvc1`, `hev1`), chunk offsets in `stco` or `co64`. Times are the sample's place in the order
/// shown (`ctts`; decode order without one) at 15 a second.
pub(crate) fn mp4_units(path: &Path) -> Vec<AccessUnit> {
    let file = std::fs::read(path).unwrap();
    let moov = child(&file, b"moov");
    let mdia = boxes(moov)
        .into_iter()
        .filter(|(k, _)| k == b"trak")
        .map(|(_, t)| child(t, b"mdia"))
        .find(|m| &child(m, b"hdlr")[8..12] == b"vide")
        .expect("a video track");
    let stbl = child(child(mdia, b"minf"), b"stbl");
    // stsd: version and flags, count, then the first sample entry as a whole box.
    let stsd = child(stbl, b"stsd");
    let entry_len = be32(stsd, 8) as usize;
    let entry = &stsd[8..8 + entry_len];
    let codec = match &entry[4..8] {
        b"avc1" => Codec::H264,
        b"hvc1" | b"hev1" => Codec::H265,
        other => panic!("not H.264 or HEVC: {}", String::from_utf8_lossy(other)),
    };
    let width = u16::from_be_bytes([entry[32], entry[33]]);
    let height = u16::from_be_bytes([entry[34], entry[35]]);
    let parameters = Arc::new(Parameters {
        codec,
        sample_entry: entry.to_vec().into(),
        width,
        height,
    });
    let stsz = child(stbl, b"stsz");
    let count = be32(stsz, 8) as usize;
    let sizes: Vec<usize> = match be32(stsz, 4) {
        0 => (0..count)
            .map(|i| be32(stsz, 12 + 4 * i) as usize)
            .collect(),
        fixed => vec![fixed as usize; count],
    };
    let chunks: Vec<usize> = match boxes(stbl).into_iter().find(|(k, _)| k == b"co64") {
        Some((_, co64)) => (0..be32(co64, 4) as usize)
            .map(|i| u64::from_be_bytes(co64[8 + 8 * i..16 + 8 * i].try_into().unwrap()) as usize)
            .collect(),
        None => {
            let stco = child(stbl, b"stco");
            (0..be32(stco, 4) as usize)
                .map(|i| be32(stco, 8 + 4 * i) as usize)
                .collect()
        }
    };
    let stsc = child(stbl, b"stsc");
    let runs: Vec<(usize, usize)> = (0..be32(stsc, 4) as usize)
        .map(|i| {
            (
                be32(stsc, 8 + 12 * i) as usize,
                be32(stsc, 12 + 12 * i) as usize,
            )
        })
        .collect();
    let sync: Option<Vec<usize>> =
        boxes(stbl)
            .into_iter()
            .find(|(k, _)| k == b"stss")
            .map(|(_, b)| {
                (0..be32(b, 4) as usize)
                    .map(|i| be32(b, 8 + 4 * i) as usize)
                    .collect()
            });
    // How much later than its decode time each sample is shown, in the track's units, and how long one sample lasts.
    let later: Vec<i64> = boxes(stbl)
        .into_iter()
        .find(|(k, _)| k == b"ctts")
        .map_or_else(
            || vec![0; count],
            |(_, b)| {
                (0..be32(b, 4) as usize)
                    .flat_map(|i| {
                        vec![be32(b, 12 + 8 * i) as i32 as i64; be32(b, 8 + 8 * i) as usize]
                    })
                    .collect()
            },
        );
    let each = i64::from(be32(child(stbl, b"stts"), 12)).max(1);
    let shown = |sample: usize| (sample as i64 + (later[sample] - later[0]) / each) * 66_667;
    let mut units = Vec::with_capacity(count);
    let mut sample = 0usize;
    for (c, &start) in chunks.iter().enumerate() {
        let per_chunk = runs
            .iter()
            .rev()
            .find(|(first, _)| *first <= c + 1)
            .unwrap()
            .1;
        let mut at = start;
        for _ in 0..per_chunk {
            if sample == count {
                break;
            }
            let size = sizes[sample];
            let key = sync.as_ref().is_none_or(|s| s.contains(&(sample + 1)));
            units.push(AccessUnit {
                data: file[at..at + size].to_vec().into(),
                parameters: Arc::clone(&parameters),
                key,
                wall_us: shown(sample),
                arrival_us: shown(sample),
                camera_tick: 0,
                sequence: sample as u64,
                nominal_ticks: 6000,
            });
            at += size;
            sample += 1;
        }
    }
    assert_eq!(units.len(), count);
    units
}
