//! Reads the server's own recording files (`sw-store`'s fragments) for the examples beside this folder.

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use sw_media::{AccessUnit, Codec, Parameters};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn be32(b: &[u8], at: usize) -> Result<u32> {
    let bytes = b.get(at..at + 4).ok_or("short recording")?;
    Ok(u32::from_be_bytes(bytes.try_into()?))
}

/// The boxes in `data`: their kind and body, up to the first that is cut off.
fn atoms(mut data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while let Some(head) = data.first_chunk::<8>() {
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if size < 8 || size > data.len() {
            break;
        }
        out.push(([head[4], head[5], head[6], head[7]], &data[8..size]));
        data = &data[size..];
    }
    out
}

fn inner<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Result<&'a [u8]> {
    path.iter().try_fold(data, |data, kind| {
        atoms(data)
            .into_iter()
            .find(|(k, _)| k == *kind)
            .map(|(_, b)| b)
            .ok_or_else(|| "not a recording".into())
    })
}

/// The pictures of one recording file (`sw-store`'s fragments, each with its pictures' wall times before it).
pub fn units(path: &Path) -> Result<Vec<AccessUnit>> {
    let data = Bytes::from(std::fs::read(path)?);
    let stsd = inner(
        &data,
        &[b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"],
    )?;
    let entry = stsd
        .get(8..8 + be32(stsd, 8)? as usize)
        .ok_or("short sample entry")?;
    let size = be32(entry, 32)?;
    let parameters = Arc::new(Parameters {
        codec: if &entry[4..8] == b"avc1" {
            Codec::H264
        } else {
            Codec::H265
        },
        sample_entry: Bytes::copy_from_slice(entry),
        width: u16::try_from(size >> 16)?,
        height: u16::try_from(size & 0xffff)?,
    });
    let (mut walls, mut samples, mut units) = (Vec::new(), Vec::new(), Vec::new());
    for (kind, body) in atoms(&data) {
        match &kind {
            b"free" | b"swwc" => {
                let times = body.strip_prefix(b"swwc").unwrap_or(body);
                walls = times
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|t| i64::from_be_bytes(*t))
                    .collect();
            }
            b"moof" => {
                // Each picture's duration, size and flags; or, for a run of one, its flags before them.
                let run = inner(body, &[b"traf", b"trun"])?;
                let picture = |flags: u32, size: u32| (size as usize, flags & 0x1_0000 == 0);
                samples = match be32(run, 0)? & 0xff_ffff {
                    0x701 => run[12..]
                        .as_chunks::<12>()
                        .0
                        .iter()
                        .map(|s| Ok(picture(be32(s, 8)?, be32(s, 4)?)))
                        .collect::<Result<Vec<_>>>()?,
                    0x305 if be32(run, 4)? == 1 => {
                        vec![picture(be32(run, 12)?, be32(run, 20)?)]
                    }
                    kind => return Err(format!("another kind of run: {kind:x}").into()),
                };
            }
            b"mdat" => {
                if walls.len() != samples.len() {
                    return Err("a recording without its times".into());
                }
                let mut at = 0;
                for ((size, key), wall_us) in samples.drain(..).zip(walls.drain(..)) {
                    units.push(AccessUnit {
                        data: Bytes::copy_from_slice(
                            body.get(at..at + size).ok_or("short picture")?,
                        ),
                        parameters: Arc::clone(&parameters),
                        key,
                        wall_us,
                        arrival_us: wall_us,
                        camera_tick: 0,
                        sequence: units.len() as u64,
                        nominal_ticks: 0,
                    });
                    at += size;
                }
            }
            _ => {}
        }
    }
    Ok(units)
}
