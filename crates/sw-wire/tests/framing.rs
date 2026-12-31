use bytes::Bytes;
use serde_json::Value;
use std::{fs, path::Path};
use sw_wire::*;

fn fixture(name: &str) -> Value {
    let doc = include_str!("../../../docs/api.md");
    assert!(doc.contains(&format!("../crates/sw-wire/fixtures/{name}.json")));
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(format!("{name}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn hex(s: &str) -> Bytes {
    let (pairs, remainder) = s.as_bytes().as_chunks::<2>();
    assert!(remainder.is_empty(), "fixture has a partial hex byte");
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
fn bytes(name: &str) -> Bytes {
    hex(fixture(name)["hex"].as_str().unwrap())
}
fn corrupt(original: &Bytes, at: usize, replacement: &[u8]) -> Bytes {
    let mut p = original.to_vec();
    p[at..at + replacement.len()].copy_from_slice(replacement);
    Bytes::from(p)
}
fn decode_fail(b: Bytes) {
    assert!(Record::decode(b).is_err());
}

#[test]
fn portable_golden_records_decode_and_reencode_byte_for_byte() {
    for name in [
        "timing",
        "picture",
        "tracks",
        "delta-live",
        "key-only",
        "reset-hevc",
    ] {
        let v = fixture(name);
        let raw = bytes(name);
        let r = Record::decode(raw.clone()).unwrap();
        assert_eq!(r.encode().unwrap(), raw);
        assert_eq!(u64::from(r.lane), v["lane"].as_u64().unwrap());
        assert_eq!(u64::from(r.epoch), v["epoch"].as_u64().unwrap());
        match r.payload {
            Payload::Timing {
                detector_period_us,
                analysis_delay_us,
            } => {
                assert_eq!(v["detector_period_us"], detector_period_us);
                assert_eq!(v["analysis_delay_us"], analysis_delay_us);
            }
            Payload::Picture(p) => {
                let flags = raw[60];
                assert_eq!(v["flags"], flags);
                assert_eq!(
                    (p.key, p.reset, p.still, p.live_edge, p.capture_us.is_some()),
                    (
                        flags & 1 != 0,
                        flags & 2 != 0,
                        flags & 4 != 0,
                        flags & 8 != 0,
                        flags & 16 != 0
                    )
                );
                assert_eq!(v["codec"], raw[61]);
                assert_eq!(p.codec as u8, raw[61]);
                assert_eq!(&raw[20..28], &p.pts_us.to_be_bytes());
                assert_eq!(&raw[28..36], &p.dts_us.to_be_bytes());
                assert_eq!(v["sequence"], p.sequence);
                assert_eq!(v["pts_us"], p.pts_us);
                assert_eq!(v["dts_us"], p.dts_us);
                assert_eq!(v["arrival_us"], p.arrival_us);
                assert_eq!(v["capture_us"].as_i64(), p.capture_us);
                assert_eq!(v["age_us"], p.age_us);
                assert_eq!(v["width"], p.width);
                assert_eq!(v["height"], p.height);
                assert_eq!(p.config, hex(v["config"].as_str().unwrap()));
                assert_eq!(p.data, hex(v["data"].as_str().unwrap()));
                assert_eq!(
                    p.data.as_ptr(),
                    raw.slice(raw.len() - p.data.len()..).as_ptr()
                );
            }
            Payload::Tracks { sample_us, entries } => {
                assert_eq!(v["sample_us"], sample_us);
                assert_eq!(entries.len(), 4);
                let old = hex(&v["predecessor"].as_str().unwrap().replace('-', ""));
                let new = hex(&v["successor"].as_str().unwrap().replace('-', ""));
                assert_eq!(entries[0].id.as_slice(), old);
                assert_eq!(entries[2].id.as_slice(), new);
                assert!(
                    matches!(&entries[0].op,TrackOp::Measured(s) if s.class==1 && s.confidence==60000 && s.x==12000 && s.y==13000 && s.width==2000 && s.height==3000)
                );
                assert!(matches!(&entries[1].op,TrackOp::Handover(id) if id.as_slice()==new));
                assert!(matches!(&entries[2].op,TrackOp::Predicted(s) if s.x==12500));
                assert_eq!(entries[3].op, TrackOp::End);
            }
            Payload::Sound(_) => unreachable!("sound has its own test"),
        }
    }
}

#[test]
fn tentative_golden_requires_explicit_negotiation() {
    let v = fixture("tentative");
    let packet = hex(v["hex"].as_str().unwrap());
    let mut options = LaneOptions {
        tracks: true,
        ..Default::default()
    };
    assert!(Record::decode_for(packet.clone(), options).is_err());
    options.tentative = true;
    let record = Record::decode_for(packet.clone(), options).unwrap();
    assert_eq!(record.encode_for(options).unwrap(), packet);
    assert_eq!(packet[22], 5);
    assert_eq!(v["op"], packet[22]);
    assert_eq!(v["lane"], record.lane);
    assert_eq!(v["epoch"], record.epoch);
    let Payload::Tracks { sample_us, entries } = record.payload else {
        panic!()
    };
    assert_eq!(v["sample_us"], sample_us);
    let [
        Track {
            id,
            op: TrackOp::Tentative(sample),
        },
    ] = entries.as_slice()
    else {
        panic!()
    };
    assert_eq!(
        id.as_slice(),
        hex(&v["track_id"].as_str().unwrap().replace('-', ""))
    );
    for (name, n) in [
        ("class", sample.class),
        ("confidence", sample.confidence),
        ("x", sample.x),
        ("y", sample.y),
        ("width", sample.width),
        ("height", sample.height),
    ] {
        assert_eq!(v[name], n);
    }
}

#[test]
fn message_and_stream_boundaries_are_exact() {
    for name in [
        "timing",
        "picture",
        "tracks",
        "delta-live",
        "key-only",
        "reset-hevc",
    ] {
        let packet = bytes(name);
        for cut in 0..packet.len() {
            decode_fail(packet.slice(..cut));
            let mut decoder = StreamDecoder::default();
            let mut part = &packet[..cut];
            assert!(decoder.next(&mut part).unwrap().is_none());
            let joined = [&packet[cut..], &packet].concat();
            let mut rest = joined.as_slice();
            assert!(decoder.next(&mut rest).unwrap().is_some());
            assert_eq!(rest.len(), packet.len());
            assert!(decoder.next(&mut rest).unwrap().is_some());
            assert!(rest.is_empty());
            decoder.finish().unwrap();
        }
        let mut d = StreamDecoder::default();
        for octet in packet.iter().take(packet.len() - 1) {
            assert!(d.next(&mut &[*octet][..]).unwrap().is_none());
        }
        assert!(d.finish().is_err());
        decode_fail([&packet[..], &[0]].concat().into());
        for (at, val) in [(4, 1), (5, 255)] {
            decode_fail(corrupt(&packet, at, &[val]));
        }
        decode_fail(corrupt(&packet, 6, &[0, 0]));
        decode_fail(corrupt(&packet, 8, &[0; 4]));
    }
    for bad in [0u32, 7, MAX_BODY as u32 + 1, u32::MAX] {
        let b = [bad.to_be_bytes().as_slice(), &[9; 8]].concat();
        let mut input = b.as_slice();
        assert!(StreamDecoder::default().next(&mut input).is_err());
        assert_eq!(input.len(), 8);
    }
}

#[test]
fn picture_refuses_invalid_flags_fields_and_lengths() {
    let b = bytes("picture");
    for (at, v) in [
        (60, 32),
        (60, 1),
        (60, 2),
        (60, 20),
        (60, 31),
        (61, 0),
        (61, 3),
    ] {
        decode_fail(corrupt(&b, at, &[v]));
    }
    decode_fail(corrupt(&b, 62, &[0, 0]));
    decode_fail(corrupt(&b, 64, &[0, 0]));
    decode_fail(corrupt(&b, 66, &u32::MAX.to_be_bytes()));
    decode_fail(corrupt(&b, 66, &((b.len() - 70) as u32).to_be_bytes()));
    for at in [12, 20, 28, 36, 44, 52] {
        decode_fail(corrupt(&b, at, &i64::MAX.to_be_bytes()));
    }
    let mut record = Record::decode(b).unwrap();
    let Payload::Picture(p) = &mut record.payload else {
        panic!()
    };
    p.codec = Codec::Hevc;
    p.pts_us = -50;
    p.dts_us = 10;
    p.capture_us = None;
    p.config = vec![1; MAX_CONFIG].into();
    p.data = vec![2; MAX_BODY - 8 - 58 - MAX_CONFIG].into();
    let exact = record.encode().unwrap();
    assert_eq!(exact.len(), MAX_BODY + 4);
    assert_eq!(Record::decode(exact).unwrap(), record);
    let Payload::Picture(p) = &mut record.payload else {
        panic!()
    };
    p.data = vec![2; MAX_BODY - 8 - 58 - MAX_CONFIG + 1].into();
    assert_eq!(record.encode(), Err(Invalid::Length));
    let Payload::Picture(p) = &mut record.payload else {
        panic!()
    };
    p.config = vec![1; MAX_CONFIG + 1].into();
    p.data = Bytes::from_static(b"x");
    assert_eq!(record.encode(), Err(Invalid::Length));
}

#[test]
fn tracks_require_exact_counts_valid_boxes_and_distinct_successors() {
    let packet = bytes("tracks");
    for n in [0u16, 3, 5, 257] {
        decode_fail(corrupt(&packet, 20, &n.to_be_bytes()));
    }
    decode_fail(corrupt(&packet, 22, &[9]));
    for (at, v) in [(43, u16::MAX), (45, u16::MAX), (47, 0), (49, 0)] {
        decode_fail(corrupt(&packet, at, &v.to_be_bytes()));
    }
    decode_fail(corrupt(&packet, 68, &packet[52..68]));
    let mut r = Record::decode(packet).unwrap();
    let Payload::Tracks { entries, .. } = &mut r.payload else {
        panic!()
    };
    let end = Track {
        id: [0; 16],
        op: TrackOp::End,
    };
    entries.resize(MAX_TRACKS, end.clone());
    assert_eq!(Record::decode(r.encode().unwrap()).unwrap(), r);
    let Payload::Tracks { entries, .. } = &mut r.payload else {
        panic!()
    };
    entries.push(end);
    assert_eq!(r.encode(), Err(Invalid::Length));
    let timing = bytes("timing");
    decode_fail(corrupt(&timing, 12, &[0; 4]));
}

#[test]
fn internally_short_payloads_and_trailing_track_bytes_fail_closed() {
    for name in ["timing", "tracks"] {
        let packet = bytes(name);
        for end in 12..packet.len() {
            let mut shortened = packet[..end].to_vec();
            shortened[..4].copy_from_slice(&((end - 4) as u32).to_be_bytes());
            decode_fail(shortened.into());
        }
        let mut trailing = packet.to_vec();
        trailing.push(0);
        let body = (trailing.len() - 4) as u32;
        trailing[..4].copy_from_slice(&body.to_be_bytes());
        decode_fail(trailing.into());
    }
    let picture = bytes("picture");
    for end in 12..=70 + 13 {
        let mut shortened = picture[..end].to_vec();
        shortened[..4].copy_from_slice(&((end - 4) as u32).to_be_bytes());
        decode_fail(shortened.into());
    }
}

#[test]
fn still_golden_requires_explicit_negotiation() {
    let v = fixture("still");
    let packet = hex(v["hex"].as_str().unwrap());
    let mut options = LaneOptions {
        tracks: true,
        tentative: true,
        ..Default::default()
    };
    assert_eq!(
        Record::decode_for(packet.clone(), options),
        Err(Invalid::Kind)
    );
    let record = Record::decode(packet.clone()).unwrap();
    assert_eq!(record.encode_for(options), Err(Invalid::Kind));
    options.still = true;
    let record = Record::decode_for(packet.clone(), options).unwrap();
    assert_eq!(record.encode_for(options).unwrap(), packet);
    // A measured sample, then operation 6 with no further bytes.
    assert_eq!((packet[22], packet[51]), (1, 6));
    assert_eq!(packet.len(), 68);
    assert_eq!(v["op"], packet[51]);
    assert_eq!(v["lane"], record.lane);
    assert_eq!(v["epoch"], record.epoch);
    let Payload::Tracks { sample_us, entries } = record.payload else {
        panic!()
    };
    assert_eq!(v["sample_us"], sample_us);
    let id = hex(&v["track_id"].as_str().unwrap().replace('-', ""));
    let [
        Track {
            id: measured_id,
            op: TrackOp::Measured(sample),
        },
        Track {
            id: still_id,
            op: TrackOp::Still,
        },
    ] = entries.as_slice()
    else {
        panic!()
    };
    assert_eq!(
        (measured_id.as_slice(), still_id.as_slice()),
        (&id[..], &id[..])
    );
    assert_eq!(
        [
            sample.class,
            sample.confidence,
            sample.x,
            sample.y,
            sample.width,
            sample.height
        ],
        ["class", "confidence", "x", "y", "width", "height"].map(|k| v[k].as_u64().unwrap() as u16)
    );
}

/// Operation 6 comes right after a measured sample of its own track in the same record: one alone,
/// first, after another track's sample or after an end is refused, encoding or decoding.
#[test]
fn operation_6_must_follow_its_own_measured_sample() {
    let options = LaneOptions {
        tracks: true,
        still: true,
        ..Default::default()
    };
    let golden =
        Record::decode_for(hex(fixture("still")["hex"].as_str().unwrap()), options).unwrap();
    let Payload::Tracks { sample_us, entries } = golden.payload.clone() else {
        panic!()
    };
    let (measured, still) = (entries[0].clone(), entries[1].clone());
    let other = Track {
        id: [9; 16],
        ..measured.clone()
    };
    let end = Track {
        op: TrackOp::End,
        ..measured.clone()
    };
    let with = |entries: Vec<Track>| Record {
        payload: Payload::Tracks { sample_us, entries },
        ..golden.clone()
    };
    for entries in [
        vec![still.clone()],
        vec![still.clone(), measured.clone()],
        vec![measured.clone(), other.clone(), still.clone()],
        vec![measured.clone(), end, still.clone()],
        vec![measured.clone(), still.clone(), still.clone()],
    ] {
        let record = with(entries.clone());
        assert_eq!(
            record.check_options(options),
            Err(Invalid::Kind),
            "{entries:?}"
        );
        assert_eq!(
            record.encode_for(options),
            Err(Invalid::Kind),
            "{entries:?}"
        );
    }
    let record = with(vec![other, measured, still]);
    let packet = record.encode_for(options).unwrap();
    assert_eq!(Record::decode_for(packet, options).unwrap(), record);
}

#[test]
fn subscription_controls_binary_extensions_in_both_directions() {
    let options = LaneOptions {
        tracks: true,
        ..Default::default()
    };
    let mut record = Record::decode(bytes("tracks")).unwrap();
    let Payload::Tracks { entries, .. } = &mut record.payload else {
        panic!()
    };
    let TrackOp::Measured(sample) = entries[0].op.clone() else {
        panic!()
    };
    entries[0].op = TrackOp::Tentative(sample);
    assert!(record.encode_for(options).is_err());
    let enabled = LaneOptions {
        tentative: true,
        ..options
    };
    let packet = record.encode_for(enabled).unwrap();
    assert_eq!(packet[22], 5);
    assert!(Record::decode_for(packet.clone(), options).is_err());
    assert_eq!(Record::decode_for(packet, enabled).unwrap(), record);
    assert!(Record::decode_for(bytes("picture"), options).is_err());
}

#[test]
fn golden_flag_columns_distinguish_every_pair_of_bits() {
    let flags = ["picture", "delta-live", "key-only", "reset-hevc"].map(|name| bytes(name)[60]);
    for first in 0..5 {
        for second in first + 1..5 {
            assert!(
                flags
                    .iter()
                    .any(|f| ((f >> first) ^ (f >> second)) & 1 == 1),
                "bits {first} and {second}"
            );
        }
    }
}

#[test]
fn picture_sequence_remains_exact_in_browser_decoders() {
    let mut record = Record::decode(bytes("picture")).unwrap();
    let Payload::Picture(ref mut picture) = record.payload else {
        panic!()
    };
    picture.sequence = (1 << 53) - 1;
    assert!(record.encode().is_ok());
    let Payload::Picture(ref mut picture) = record.payload else {
        panic!()
    };
    picture.sequence = 1 << 53;
    assert_eq!(record.encode(), Err(Invalid::Value));
}

#[test]
fn sound_goldens_decode_and_reencode_byte_for_byte() {
    for name in ["sound-aac", "sound-ulaw", "sound-end"] {
        let v = fixture(name);
        let raw = bytes(name);
        let record = Record::decode(raw.clone()).unwrap();
        assert_eq!(record.encode().unwrap(), raw);
        assert_eq!(u64::from(record.lane), v["lane"].as_u64().unwrap());
        assert_eq!(u64::from(record.epoch), v["epoch"].as_u64().unwrap());
        let Payload::Sound(sound) = record.payload else {
            panic!("{name}")
        };
        match sound {
            Sound::Block(b) => {
                assert_eq!(v["sequence"], b.sequence);
                assert_eq!(v["pts_us"], b.pts_us);
                assert_eq!(v["duration_us"], b.duration_us);
                assert_eq!(v["flags"], u8::from(b.reset));
                assert_eq!(v["codec"], b.codec as u8);
                assert_eq!(v["channels"], b.channels);
                assert_eq!(v["rate"], b.rate);
                assert_eq!(b.config, hex(v["config"].as_str().unwrap()));
                assert_eq!(b.data, hex(v["data"].as_str().unwrap()));
                // The block shares the message's bytes.
                assert_eq!(
                    b.data.as_ptr(),
                    raw.slice(raw.len() - b.data.len()..).as_ptr()
                );
            }
            Sound::End { sequence, pts_us } => {
                assert_eq!(v["flags"], 2);
                assert_eq!(
                    (v["sequence"].as_u64(), v["pts_us"].as_i64()),
                    (Some(sequence), Some(pts_us))
                );
            }
        }
    }
}

#[test]
fn sound_is_only_for_a_lane_that_asked_and_malformed_sound_is_refused() {
    let raw = bytes("sound-aac");
    let every_other = LaneOptions {
        avc: true,
        hevc: true,
        reorder: true,
        tracks: true,
        tentative: true,
        still: true,
        sound: false,
    };
    assert!(Record::decode_for(raw.clone(), every_other).is_err());
    let asked = LaneOptions {
        sound: true,
        ..Default::default()
    };
    assert!(Record::decode_for(raw.clone(), asked).is_ok());
    // Flags, codec, channels, the spare byte, the rate and the configuration's length.
    for (at, value) in [
        (32, &[0][..]),
        (32, &[3]),
        (32, &[4]),
        (33, &[5]),
        (34, &[3]),
        (35, &[1]),
        (36, &[0, 0, 0, 1]),
        (40, &[0, 0, 0, 0]),
        (40, &[0, 0, 0, 6]),
        (28, &[0, 0, 0, 0]),
    ] {
        decode_fail(corrupt(&raw, at, value));
    }
    // An end carries nothing.
    decode_fail(corrupt(&bytes("sound-end"), 33, &[1]));
    for cut in 0..raw.len() {
        decode_fail(raw.slice(..cut));
    }
}
