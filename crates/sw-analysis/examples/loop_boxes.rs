//! What the detector sees on chosen pictures of a demo loop, for the boxes the demo cameras send.
//!
//! ```text
//! cargo run --release -p sw-analysis --example loop_boxes -- PACKAGE LOOP.h264 < numbers
//! ```
//!
//! LOOP.h264 is a raw H.264 file with its `.index` beside it, the place of each picture in it, with a key picture
//! every KEY pictures. The numbers of the pictures come one on each line, rising. For each it prints a JSON line: the
//! number, then `[class, confidence, x, y, w, h]` of everything found. Nothing leaves the computer. Mac only.
use std::sync::Arc;

use bytes::Bytes;
use sw_media::{AccessUnit, Codec, Parameters};
use sw_vision::Decoder as _;
use sw_vision::Detector as _;

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

/// Pictures from one key picture to the next (`home.py`).
const KEY: usize = 40;
const MIN: f32 = 0.15;

/// The NAL units of one picture, without start codes.
fn units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<usize> = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at..at + 3] == [0, 0, 1] {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends = starts.iter().skip(1).map(|s| s - 3).chain([data.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&from, to)| {
            let mut to = to;
            while to > from && data[to - 1] == 0 {
                to -= 1;
            }
            &data[from..to]
        })
        .collect()
}

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// The `avc1` entry of a stream with these parameter sets.
fn entry(sps: &[u8], pps: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut config = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    config.extend((sps.len() as u16).to_be_bytes());
    config.extend(sps);
    config.push(1);
    config.extend((pps.len() as u16).to_be_bytes());
    config.extend(pps);
    let mut body = vec![0; 78];
    body[7] = 1;
    body[24..26].copy_from_slice(&width.to_be_bytes());
    body[26..28].copy_from_slice(&height.to_be_bytes());
    body[29] = 0x48;
    body[33] = 0x48;
    body[41] = 1;
    body[75] = 0x18;
    body[76..78].copy_from_slice(&[0xff, 0xff]);
    body.extend(atom(b"avcC", &config));
    atom(b"avc1", &body)
}

#[cfg(target_os = "macos")]
fn main() -> Fallible<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [package, path] = &args[..] else {
        return Err("PACKAGE LOOP.h264 are needed".into());
    };
    let data = std::fs::read(path)?;
    let offsets: Vec<usize> = std::fs::read(format!("{path}.index"))?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| u64::from_le_bytes(*b) as usize)
        .collect();
    let picture = |n: usize| &data[offsets[n]..offsets[n + 1]];
    let first = units(picture(0));
    let set = |kind| first.iter().find(|u| u[0] & 31 == kind).copied();
    let (sps, pps) = (
        set(7).ok_or("no parameter sets")?,
        set(8).ok_or("no parameter sets")?,
    );
    let (width, height) = if path.contains(".sub.") {
        (640, 360)
    } else {
        (1280, 720)
    };
    let parameters = Arc::new(Parameters {
        codec: Codec::H264,
        sample_entry: Bytes::from(entry(sps, pps, width, height)),
        width,
        height,
    });
    let mut detector = sw_vision::CoreMlDetector::load(std::path::Path::new(package), "gpu")?;
    let classes = detector.class_map().clone();
    let mut decoder = sw_vision::VtDecoder::new(None)?;
    let mut next = 0;
    for line in std::io::stdin().lines() {
        let wanted: usize = line?.trim().parse()?;
        // From the key picture before it, unless the decoder is on the way there.
        let key = wanted / KEY * KEY;
        if key > next || next == 0 {
            decoder.reset();
            next = key;
        }
        let mut last = None;
        for n in next..=wanted {
            let mut avcc = Vec::new();
            for unit in units(picture(n)) {
                if matches!(unit.first().map(|b| b & 31), Some(1 | 5)) {
                    avcc.extend((unit.len() as u32).to_be_bytes());
                    avcc.extend(unit);
                }
            }
            last = decoder.decode(&AccessUnit {
                data: avcc.into(),
                parameters: Arc::clone(&parameters),
                key: n % KEY == 0,
                wall_us: n as i64 * 50_000,
                arrival_us: n as i64 * 50_000,
                camera_tick: 0,
                sequence: n as u64,
                nominal_ticks: 0,
            })?;
        }
        next = wanted + 1;
        let picture = last.ok_or("a picture was dropped")?;
        let found: Vec<_> = classes
            .apply(&detector.detect(&picture)?, MIN)
            .into_iter()
            .map(|(r, sure, class)| serde_json::json!([class, sure, r.x, r.y, r.w, r.h]))
            .collect();
        println!("{}", serde_json::json!([wanted, found]));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() -> Fallible<()> {
    let _ = (KEY, MIN, units as fn(&[u8]) -> Vec<&[u8]>);
    let _ = (entry as fn(&[u8], &[u8], u16, u16) -> Vec<u8>, Codec::H264);
    Err("this example needs a Mac".into())
}
