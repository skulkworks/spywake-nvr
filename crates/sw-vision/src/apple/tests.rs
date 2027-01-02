//! Decoder tests on synthetic streams encoded in the test by VideoToolbox (see `encode.rs`).

use super::encode::{COLS, ROWS, STEP, Spec, Stream, encode, luma};
use super::*;
use std::sync::atomic::Ordering;
use sw_media::Codec;

/// Largest difference allowed between a decoded block's mean luma and its pattern value. The blocks are flat and at
/// least 80×90 coded pixels, sampled over a 9×9 window at their centre, at least 35 output pixels from any edge, so
/// neither scaling nor block-edge ringing reaches the window; what is left is quantisation of a flat area at 4 Mbit/s,
/// which measured 0 levels on this machine's encoders. 4 leaves room for other encoder versions while staying under
/// half the 11 levels (`STEP`) that separate a picture's values from its neighbours', so a picture off by one fails.
pub(super) const TOLERANCE: f64 = 4.0;

fn spec(codec: Codec, width: u16, height: u16) -> Spec {
    Spec {
        codec,
        width,
        height,
        count: 48,
        key_every: 20,
        reorder: false,
    }
}

/// Mean luma of a 9×9 window centred on each block, compared with picture `n`'s pattern; returns the largest error.
pub(super) fn pattern_error(pic: &Picture, n: u32, coded_w: u16, coded_h: u16) -> f64 {
    pic.with_luma(|y, w, h, stride| {
        let mut worst = 0f64;
        for by in 0..ROWS {
            for bx in 0..COLS {
                let bw = f64::from(coded_w) / COLS as f64;
                let bh = f64::from(coded_h) / ROWS as f64;
                let cx = ((bx as f64 + 0.5) * bw * w as f64 / f64::from(coded_w)) as usize;
                let cy = ((by as f64 + 0.5) * bh * h as f64 / f64::from(coded_h)) as usize;
                let mut sum = 0u32;
                for yy in cy - 4..=cy + 4 {
                    for xx in cx - 4..=cx + 4 {
                        sum += u32::from(y[yy * stride + xx]);
                    }
                }
                let mean = f64::from(sum) / 81.0;
                worst = worst.max((mean - f64::from(luma(n, bx, by))).abs());
            }
        }
        worst
    })
}

pub(super) fn assert_pattern(pic: &Picture, n: u32, coded_w: u16, coded_h: u16) {
    let err = pattern_error(pic, n, coded_w, coded_h);
    assert!(err <= TOLERANCE, "picture {n}: luma off by {err:.1}");
}

/// Index of the first key unit after `i`. The forced keys are at multiples of 20; the encoder may add others.
fn next_key(s: &Stream, i: usize) -> usize {
    (i + 1..s.units.len())
        .find(|&j| s.units[j].key)
        .expect("a later key unit")
}

/// Index of the first non-key unit after `i`.
fn next_delta(s: &Stream, i: usize) -> usize {
    (i + 1..s.units.len())
        .find(|&j| !s.units[j].key)
        .expect("a later non-key unit")
}

fn assert_one_line(e: &VisionError) {
    let text = e.to_string();
    assert!(!text.contains('\n') && !text.is_empty(), "{text:?}");
}

/// Decodes a whole stream, checking every picture against its pattern; returns the worst error seen.
fn decode_stream(codec: Codec) -> f64 {
    let stream = encode(spec(codec, 704, 480));
    let keys: Vec<usize> = (0..stream.units.len())
        .filter(|&i| stream.units[i].key)
        .collect();
    println!("{codec:?} keys at {keys:?}");
    assert!(
        [0, 20, 40].iter().all(|k| keys.contains(k)),
        "keys at {keys:?}"
    );
    let mut dec = VtDecoder::new(None).unwrap();
    let mut worst = 0f64;
    for (unit, &n) in stream.units.iter().zip(&stream.numbers) {
        let pic = dec.decode(unit).unwrap().expect("picture");
        assert_eq!((pic.at_us(), pic.sequence()), (unit.wall_us, unit.sequence));
        assert_eq!((pic.width(), pic.height()), (640, 360));
        assert!((pic.aspect() - 16.0 / 9.0).abs() < 1e-6);
        worst = worst.max(pattern_error(&pic, n, 704, 480));
        assert_pattern(&pic, n, 704, 480);
        // The check can fail: the neighbouring pictures' patterns are rejected.
        assert!(pattern_error(&pic, n + 1, 704, 480) > TOLERANCE);
        assert!(n == 0 || pattern_error(&pic, n - 1, 704, 480) > TOLERANCE);
    }
    assert!(f64::from(STEP) > 2.0 * TOLERANCE);
    worst
}

#[test]
fn h264_stream_decodes_to_its_pattern() {
    let worst = decode_stream(Codec::H264);
    println!("H.264 worst block error {worst:.2}");
}

#[test]
fn hevc_stream_decodes_to_its_pattern() {
    let worst = decode_stream(Codec::H265);
    println!("HEVC worst block error {worst:.2}");
}

#[test]
fn aspect_sets_the_height() {
    assert_eq!(VtDecoder::new(None).unwrap().output_height(), 360);
    assert_eq!(
        VtDecoder::new(Some(4.0 / 3.0)).unwrap().output_height(),
        480
    );
    assert_eq!(VtDecoder::new(Some(2.0)).unwrap().output_height(), 320);
    for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0, 0.1, 10.0] {
        assert_eq!(
            VtDecoder::new(Some(bad)).err(),
            Some(VisionError::BadGeometry)
        );
    }
}

/// A camera's analysis picture is the same whether VideoToolbox scales it on its way out or, for tiles, from the coded
/// size afterwards; and turning tiles on or off in the middle of a stream loses no picture.
#[test]
fn a_picture_is_the_same_with_and_without_its_native_one() {
    for (codec, width, height) in [
        (Codec::H264, 704, 480),
        (Codec::H265, 640, 480),
        (Codec::H265, 1920, 1080),
    ] {
        let s = encode(Spec {
            count: 24,
            key_every: 8,
            ..spec(codec, width, height)
        });
        let mut plain = VtDecoder::new(None).unwrap();
        let mut tiled = VtDecoder::new(None).unwrap();
        let mut switched = VtDecoder::new(None).unwrap();
        let mut native_seen = 0;
        for (n, unit) in s.units.iter().enumerate() {
            let a = plain.decode(unit).unwrap().expect("picture");
            let (b, native) = tiled.decode_with_native(unit).unwrap().expect("picture");
            let native = native.expect("native picture");
            assert_eq!((native.width(), native.height()), (width, height));
            let c = if (5..19).contains(&n) {
                let (c, native) = switched.decode_with_native(unit).unwrap().expect("picture");
                native_seen += usize::from(native.is_some());
                c
            } else {
                switched.decode(unit).unwrap().expect("picture")
            };
            assert!(a.to_nv12() == b.to_nv12(), "{codec:?} picture {n}");
            assert!(
                a.to_nv12() == c.to_nv12(),
                "{codec:?} picture {n}, switched"
            );
        }
        // From the first key after tiles were turned on.
        assert!((1..14).contains(&native_seen), "{native_seen}");
    }
}

#[test]
fn four_by_three_gives_640x480() {
    let stream = encode(Spec {
        count: 10,
        ..spec(Codec::H264, 704, 480)
    });
    let mut dec = VtDecoder::new(Some(4.0 / 3.0)).unwrap();
    for (unit, &n) in stream.units.iter().zip(&stream.numbers) {
        let pic = dec.decode(unit).unwrap().expect("picture");
        assert_eq!((pic.width(), pic.height()), (640, 480));
        assert!((pic.aspect() - 4.0 / 3.0).abs() < 1e-6);
        assert_pattern(&pic, n, 704, 480);
    }
}

#[test]
fn picture_at_output_size_passes_through() {
    let stream = encode(Spec {
        count: 12,
        ..spec(Codec::H264, 640, 360)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    // Eight held at once, each checked again after later decodes: those did not write into pictures still held.
    let mut held = std::collections::VecDeque::new();
    for (unit, &n) in stream.units.iter().zip(&stream.numbers) {
        if held.len() == 8 {
            held.pop_front();
        }
        let pic = dec.decode(unit).unwrap().expect("picture");
        assert_eq!((pic.width(), pic.height()), (640, 360));
        assert_pattern(&pic, n, 640, 360);
        held.push_back((pic, n));
        for (pic, n) in &held {
            assert_pattern(pic, *n, 640, 360);
        }
    }
    assert_eq!(dec.pool_full_counter().load(Ordering::Relaxed), 0);
}

/// The first key unit `i` such that units `i + 8` and `i + 9` are not key units: a decoder started at `i` with eight
/// pictures held decodes unit `i + 8` with nowhere to put its picture, and unit `i + 9` depends on it.
fn pool_start(s: &Stream) -> usize {
    (0..s.units.len().saturating_sub(9))
        .find(|&i| s.units[i].key && !s.units[i + 8].key && !s.units[i + 9].key)
        .expect("the encoder made no key unit followed by eight units and two non-key units")
}

#[test]
fn live_limit_counts_passed_through_pictures() {
    let s = encode(Spec {
        count: 30,
        ..spec(Codec::H264, 640, 360)
    });
    let i = pool_start(&s);
    let mut dec = VtDecoder::new(None).unwrap();
    let counter = dec.pool_full_counter();
    let mut held: Vec<Picture> = (i..i + 8)
        .map(|j| dec.decode(&s.units[j]).unwrap().unwrap())
        .collect();
    assert!(dec.decode(&s.units[i + 8]).unwrap().is_none());
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    held.remove(0);
    let pic = dec.decode(&s.units[i + 9]).unwrap().unwrap();
    assert_pattern(&pic, s.numbers[i + 9], 640, 360);
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    for (k, pic) in held.iter().enumerate() {
        assert_pattern(pic, s.numbers[i + 1 + k], 640, 360);
    }

    // Eight clones of one picture are one live picture.
    drop((held, pic));
    let mut dec = VtDecoder::new(None).unwrap();
    let first = dec.decode(&s.units[i]).unwrap().unwrap();
    let clones = vec![first.clone(); 8];
    let more: Vec<Picture> = (i + 1..i + 8)
        .map(|j| {
            dec.decode(&s.units[j])
                .unwrap()
                .expect("eight live pictures")
        })
        .collect();
    assert!(dec.decode(&s.units[i + 8]).unwrap().is_none());
    assert_eq!(dec.pool_full_counter().load(Ordering::Relaxed), 1);
    drop((first, clones, more));
}

#[test]
fn need_key_before_the_first_key_and_after_reset() {
    let s = encode(spec(Codec::H264, 704, 480));
    let mut dec = VtDecoder::new(None).unwrap();
    // A fresh decoder has seen no key: start it on a non-key unit.
    let from = next_delta(&s, 0);
    let key = next_key(&s, from);
    for unit in &s.units[from..key] {
        assert_eq!(dec.decode(unit).unwrap_err(), VisionError::NeedKey);
    }
    for i in key..key + 3 {
        assert_pattern(
            &dec.decode(&s.units[i]).unwrap().unwrap(),
            s.numbers[i],
            704,
            480,
        );
    }
    dec.reset();
    let from = next_delta(&s, key + 2);
    let key = next_key(&s, from);
    for unit in &s.units[from..key] {
        assert_eq!(dec.decode(unit).unwrap_err(), VisionError::NeedKey);
    }
    for i in key..s.units.len() {
        assert_pattern(
            &dec.decode(&s.units[i]).unwrap().unwrap(),
            s.numbers[i],
            704,
            480,
        );
    }
}

#[test]
fn need_key_after_a_failed_decode() {
    let s = encode(Spec {
        count: 60,
        ..spec(Codec::H265, 704, 480)
    });
    // The first length prefix claims more bytes than the unit holds.
    let bad_prefix = |u: &AccessUnit| {
        let mut data = u.data.to_vec();
        data[0] = 0x7f;
        data
    };
    // Sound framing around a slice VideoToolbox cannot decode (an HEVC TRAIL_R NAL unit of junk).
    let junk = |_: &AccessUnit| vec![0, 0, 0, 6, 0x02, 0x01, 0xff, 0xff, 0xff, 0xff];
    type Corrupt<'a> = &'a dyn Fn(&AccessUnit) -> Vec<u8>;
    let corruptions: [Corrupt<'_>; 2] = [&bad_prefix, &junk];
    let mut dec = VtDecoder::new(None).unwrap();
    // Every index below comes from searching the stream, so extra key units from the encoder cannot push one past
    // the end; a stream with no unit of the kind needed fails with a message saying so.
    let mut start = 0;
    let mut waited = 0;
    for corrupt in corruptions {
        // A non-key unit followed by another, so at least one unit has to wait for a key.
        let bad_at = (start + 1..s.units.len().saturating_sub(1))
            .find(|&j| !s.units[j].key && !s.units[j + 1].key)
            .expect("the encoder made no two non-key units in a row");
        for i in start..bad_at {
            let pic = dec.decode(&s.units[i]).unwrap().unwrap();
            assert_pattern(&pic, s.numbers[i], 704, 480);
        }
        let mut bad = s.units[bad_at].clone();
        bad.data = corrupt(&s.units[bad_at]).into();
        let err = dec.decode(&bad).unwrap_err();
        assert!(matches!(err, VisionError::Failed(_)), "{err:?}");
        assert_one_line(&err);
        let key = next_key(&s, bad_at);
        for unit in &s.units[bad_at + 1..key] {
            assert_eq!(dec.decode(unit).unwrap_err(), VisionError::NeedKey);
            waited += 1;
        }
        start = key;
    }
    assert!(waited >= 2);
    for i in start..s.units.len() {
        let pic = dec.decode(&s.units[i]).unwrap().unwrap();
        assert_pattern(&pic, s.numbers[i], 704, 480);
    }
}

#[test]
fn every_failure_waits_for_a_key() {
    let s = encode(Spec {
        count: 30,
        ..spec(Codec::H264, 704, 480)
    });
    let delta = next_delta(&s, 0);
    let after = next_delta(&s, delta);
    let failing: [Vec<u8>; 4] = [
        vec![0, 0, 0, 9, 0x41],             // length prefix past the end
        vec![0, 0, 0, 3, 0x41, 0x8c, 0x00], // undefined slice_type
        vec![0, 0, 0, 6, 0x41, 0x9a, 0xff, 0xff, 0xff, 0xff], // a P slice VideoToolbox cannot decode
        vec![0, 0, 0, 0],                                     // zero-length NAL unit
    ];
    for data in failing {
        let mut dec = VtDecoder::new(None).unwrap();
        dec.decode(&s.units[0]).unwrap().unwrap();
        let mut bad = s.units[delta].clone();
        bad.data = data.into();
        let err = dec.decode(&bad).unwrap_err();
        assert!(matches!(err, VisionError::Failed(_)), "{err:?}");
        // A good non-key unit of the same stream is not decoded.
        assert_eq!(
            dec.decode(&s.units[after]).unwrap_err(),
            VisionError::NeedKey
        );
        assert!(dec.decode(&s.units[0]).unwrap().is_some());
    }
}

#[test]
fn parameter_change_is_taken_at_the_next_key() {
    let avc = encode(spec(Codec::H264, 704, 480));
    let hevc = encode(Spec {
        count: 30,
        ..spec(Codec::H265, 640, 360)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    for i in 0..25 {
        assert_pattern(
            &dec.decode(&avc.units[i]).unwrap().unwrap(),
            avc.numbers[i],
            704,
            480,
        );
    }
    assert_eq!(
        dec.decode(&hevc.units[next_delta(&hevc, 0)]).unwrap_err(),
        VisionError::NeedKey
    );
    for i in 0..30 {
        let pic = dec.decode(&hevc.units[i]).unwrap().unwrap();
        assert_eq!((pic.width(), pic.height()), (640, 360));
        assert_pattern(&pic, hevc.numbers[i], 640, 360);
    }
    // And back: the old parameters are new again, so their next non-key unit waits for a key.
    let delta = next_delta(&avc, 24);
    assert_eq!(
        dec.decode(&avc.units[delta]).unwrap_err(),
        VisionError::NeedKey
    );
    let key = next_key(&avc, delta);
    assert_pattern(
        &dec.decode(&avc.units[key]).unwrap().unwrap(),
        avc.numbers[key],
        704,
        480,
    );
}

fn reordering(codec: Codec) -> Stream {
    let s = encode(Spec {
        count: 30,
        reorder: true,
        ..spec(codec, 704, 480)
    });
    assert!(
        s.numbers.windows(2).any(|w| w[1] < w[0]),
        "the encoder made no reordered stream (picture order {:?}), so this test cannot run; this is not a decoder \
         fault",
        s.numbers
    );
    s
}

#[test]
fn h264_with_b_pictures_is_reordered() {
    let s = reordering(Codec::H264);
    let mut dec = VtDecoder::new(None).unwrap();
    let results: Vec<_> = s.units.iter().map(|u| dec.decode(u)).collect();
    let first = results
        .iter()
        .position(|r| r.as_ref().err() == Some(&VisionError::Reordered))
        .expect("Reordered");
    assert!(
        results[first..]
            .iter()
            .all(|r| r.as_ref().err() == Some(&VisionError::Reordered))
    );
    // Remembered across reset: the next key unit is refused without decoding.
    dec.reset();
    assert_eq!(dec.decode(&s.units[0]).unwrap_err(), VisionError::Reordered);
    assert_eq!(dec.decode(&s.units[1]).unwrap_err(), VisionError::Reordered);
}

#[test]
fn undefined_slice_type_is_a_failed_unit_not_reordering() {
    let s = encode(Spec {
        count: 30,
        ..spec(Codec::H264, 704, 480)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    dec.decode(&s.units[0]).unwrap().unwrap();
    // A non-IDR slice with slice_type 11, after a valid key unit.
    let mut bad = s.units[next_delta(&s, 0)].clone();
    bad.data = vec![0, 0, 0, 3, 0x41, 0x8c, 0x00].into();
    let err = dec.decode(&bad).unwrap_err();
    assert!(matches!(err, VisionError::Failed(_)), "{err:?}");
    // An IDR slice with slice_type 11, offered as a key unit.
    let mut idr = s.units[0].clone();
    idr.data = vec![0, 0, 0, 3, 0x65, 0x8c, 0x00].into();
    let err = dec.decode(&idr).unwrap_err();
    assert!(matches!(err, VisionError::Failed(_)), "{err:?}");
    // Neither marked the parameters as reordering: after reset the stream's key unit decodes.
    dec.reset();
    // Decoded in order, so each unit has the pictures it references.
    for i in 0..=next_delta(&s, 0) {
        let pic = dec.decode(&s.units[i]).unwrap().unwrap();
        assert_pattern(&pic, s.numbers[i], 704, 480);
    }
}

#[test]
fn b_slice_after_a_p_slice_is_reordered() {
    let s = encode(Spec {
        count: 4,
        ..spec(Codec::H264, 704, 480)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    dec.decode(&s.units[0]).unwrap().unwrap();
    let mut two = s.units[next_delta(&s, 0)].clone();
    // A P slice (slice_type 0) then a B slice (slice_type 1), each with first_mb_in_slice 0.
    two.data = vec![0, 0, 0, 2, 0x41, 0b1100_0000, 0, 0, 0, 2, 0x01, 0b1010_0000].into();
    assert_eq!(dec.decode(&two).unwrap_err(), VisionError::Reordered);
}

#[test]
fn hand_built_hevc_parameters_decide_reordering() {
    use crate::stream::synthetic::{Sps, hvcc, sps_nal};
    let unit = |reorder: u32| {
        let record = hvcc(&[sps_nal(&Sps::simple(reorder))]);
        AccessUnit {
            data: vec![0, 0, 0, 3, 0x26, 0x01, 0xaf].into(),
            parameters: Arc::new(sw_media::Parameters {
                codec: Codec::H265,
                sample_entry: crate::stream::sample_entry(Codec::H265, 640, 368, &record, &[])
                    .into(),
                width: 640,
                height: 368,
            }),
            key: true,
            wall_us: 0,
            arrival_us: 0,
            camera_tick: 0,
            sequence: 0,
            nominal_ticks: 0,
        }
    };
    let mut dec = VtDecoder::new(None).unwrap();
    let reordering = unit(2);
    assert_eq!(dec.decode(&reordering).unwrap_err(), VisionError::Reordered);
    let mut later = reordering.clone();
    later.key = false;
    assert_eq!(dec.decode(&later).unwrap_err(), VisionError::Reordered);
    // Without reordering the SPS lets the unit through to VideoToolbox, whatever it then makes of the made-up stream.
    let mut dec = VtDecoder::new(None).unwrap();
    assert_ne!(dec.decode(&unit(0)).err(), Some(VisionError::Reordered));
}

#[test]
fn hevc_with_b_pictures_is_reordered_from_its_sps() {
    let s = reordering(Codec::H265);
    let mut dec = VtDecoder::new(None).unwrap();
    for unit in &s.units {
        assert_eq!(dec.decode(unit).unwrap_err(), VisionError::Reordered);
    }
}

#[test]
fn full_pool_skips_the_picture_and_counts_it() {
    let s = encode(Spec {
        count: 30,
        ..spec(Codec::H264, 704, 480)
    });
    // Units i + 8 and i + 9 are not key units: the unit decoded with nowhere to put its picture is one that later
    // pictures depend on.
    let i = pool_start(&s);
    let mut dec = VtDecoder::new(None).unwrap();
    let counter = dec.pool_full_counter();
    let mut held: Vec<Picture> = (i..i + 8)
        .map(|j| dec.decode(&s.units[j]).unwrap().unwrap())
        .collect();
    assert!(dec.decode(&s.units[i + 8]).unwrap().is_none());
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    held.remove(0);
    // Unit i + 8 was still decoded, so unit i + 9, which references it, comes out right.
    let pic = dec.decode(&s.units[i + 9]).unwrap().unwrap();
    assert_pattern(&pic, s.numbers[i + 9], 704, 480);
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    for (k, pic) in held.iter().enumerate() {
        assert_pattern(pic, s.numbers[i + 1 + k], 704, 480);
    }
}

#[test]
fn decoded_picture_reads_and_outlives_the_decoder() {
    let s = encode(Spec {
        count: 4,
        ..spec(Codec::H264, 704, 480)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    let pic = dec.decode(&s.units[0]).unwrap().unwrap();
    assert!(pic.pixel_buffer().is_some());
    let (w, h, stride) = pic.with_luma(|y, w, h, stride| {
        assert_eq!(y.len(), stride * h);
        (w, h, stride)
    });
    assert_eq!((w, h), (640, 360));
    assert!(stride >= w);
    let (y, uv) = pic.to_nv12();
    assert_eq!((y.len(), uv.len()), (w * h, w * h / 2));
    pic.with_luma(|luma, _, _, stride| {
        for row in 0..h {
            assert_eq!(
                &y[row * w..(row + 1) * w],
                &luma[row * stride..row * stride + w]
            );
        }
    });
    assert!(
        uv.iter().all(|&c| c.abs_diff(128) <= 3),
        "chroma should be neutral"
    );

    let clone = pic.clone();
    drop(pic);
    drop(dec);
    let n = s.numbers[0];
    std::thread::spawn(move || {
        assert_pattern(&clone, n, 704, 480);
        assert_eq!(clone.to_nv12().0.len(), 640 * 360);
    })
    .join()
    .unwrap();
}

#[test]
fn many_threads_read_one_picture_at_once() {
    let s = encode(Spec {
        count: 2,
        ..spec(Codec::H264, 704, 480)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    let pic = dec.decode(&s.units[0]).unwrap().unwrap();
    let n = s.numbers[0];
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let pic = pic.clone();
            std::thread::spawn(move || {
                for _ in 0..200 {
                    assert!(pattern_error(&pic, n, 704, 480) <= TOLERANCE);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn nested_and_panicking_reads_keep_the_lock_balanced() {
    let s = encode(Spec {
        count: 2,
        ..spec(Codec::H264, 704, 480)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    let pic = dec.decode(&s.units[0]).unwrap().unwrap();
    let n = s.numbers[0];
    // A read inside a read of the same picture on the same thread.
    let inner = pic.with_luma(|outer, _, _, _| {
        let first = outer[0];
        pic.with_luma(|inner, _, _, _| (first, inner[0]))
    });
    assert_eq!(inner.0, inner.1);
    assert_pattern(&pic, n, 704, 480);
    // A panic inside the closure still releases the lock.
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pic.with_luma(|_, _, _, _| panic!("inside with_luma"))
    }));
    assert!(caught.is_err());
    assert_pattern(&pic, n, 704, 480);
    assert_eq!(pic.to_nv12().0.len(), 640 * 360);
}

#[test]
fn buffer_figures_are_checked() {
    use super::vt::{BufferFigures, PlaneFigures, check_figures};
    let plane = |stride, rows| PlaneFigures {
        base: true,
        stride,
        rows,
    };
    let good = BufferFigures {
        is_420v: true,
        planes: 2,
        luma: plane(640, 360),
        chroma: plane(640, 180),
    };
    assert_eq!(check_figures(&good, 640, 360), Ok(()));
    // Padding is fine: wider rows and extra rows.
    let padded = BufferFigures {
        luma: plane(704, 368),
        chroma: plane(704, 184),
        ..good
    };
    assert_eq!(check_figures(&padded, 640, 360), Ok(()));
    let bad = [
        BufferFigures {
            is_420v: false,
            ..good
        },
        BufferFigures { planes: 1, ..good },
        BufferFigures {
            luma: PlaneFigures {
                base: false,
                ..good.luma
            },
            ..good
        },
        BufferFigures {
            chroma: PlaneFigures {
                base: false,
                ..good.chroma
            },
            ..good
        },
        BufferFigures {
            luma: plane(639, 360),
            ..good
        },
        BufferFigures {
            chroma: plane(320, 180),
            ..good
        },
        BufferFigures {
            luma: plane(640, 359),
            ..good
        },
        BufferFigures {
            chroma: plane(640, 179),
            ..good
        },
    ];
    for figures in bad {
        assert!(check_figures(&figures, 640, 360).is_err(), "{figures:?}");
    }
}

#[test]
fn ordinary_reads_are_never_unreadable() {
    let s = encode(Spec {
        count: 3,
        ..spec(Codec::H265, 704, 480)
    });
    let mut dec = VtDecoder::new(None).unwrap();
    for (unit, &n) in s.units.iter().zip(&s.numbers) {
        let pic = dec.decode(unit).unwrap().unwrap();
        assert_pattern(&pic, n, 704, 480);
        assert_eq!(pic.to_nv12().0.len(), 640 * 360);
    }
    // Process-wide: no test in this crate reads an unreadable buffer.
    assert_eq!(unreadable_reads(), 0);
}

#[test]
fn malformed_input_is_an_error_not_a_panic() {
    let s = encode(Spec {
        count: 4,
        ..spec(Codec::H264, 704, 480)
    });
    let good = &s.units[0];
    let with_entry = |entry: Vec<u8>, width: u16| {
        let mut u = good.clone();
        let mut p = (*u.parameters).clone();
        p.sample_entry = entry.into();
        p.width = width;
        u.parameters = Arc::new(p);
        u
    };
    let with_height = |entry: Vec<u8>, height: u16| {
        let mut u = good.clone();
        let mut p = (*u.parameters).clone();
        p.sample_entry = entry.into();
        p.height = height;
        u.parameters = Arc::new(p);
        u
    };
    let with_data = |data: Vec<u8>| {
        let mut u = good.clone();
        u.data = data.into();
        u
    };
    let entry = good.parameters.sample_entry.to_vec();
    let mut not_avc = entry.clone();
    not_avc[4..8].copy_from_slice(b"mp4v");
    let mut short = entry.clone();
    short.truncate(86 + 10);
    let cut_record = crate::stream::sample_entry(Codec::H264, 704, 480, &[1, 0x64, 0], &[]);
    // A well-formed avcC around an SPS that is not one: VideoToolbox refuses it.
    let bad_sps = crate::stream::sample_entry(
        Codec::H264,
        704,
        480,
        &[
            1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0xff, 0xff, 0xff, 1, 0, 2, 0x68, 0xff,
        ],
        &[],
    );
    let full = good.data.to_vec();
    let cases = [
        ("empty unit", with_data(vec![]), false),
        (
            "truncated unit",
            with_data(full[..full.len() / 2].to_vec()),
            false,
        ),
        ("zero-length NAL", with_data(vec![0, 0, 0, 0]), false),
        (
            "junk slice",
            with_data(vec![0, 0, 0, 5, 0x65, 0xff, 0xff, 0xff, 0xff]),
            false,
        ),
        ("empty sample entry", with_entry(vec![], 704), true),
        (
            "random sample entry",
            with_entry((0..200u8).collect(), 704),
            true,
        ),
        ("not a sample entry", with_entry(not_avc, 704), true),
        ("short sample entry", with_entry(short, 704), true),
        ("cut configuration", with_entry(cut_record, 704), true),
        ("bad SPS", with_entry(bad_sps, 704), true),
        ("zero width", with_entry(entry.clone(), 0), true),
        ("zero height", with_height(entry.clone(), 0), true),
    ];
    for (name, unit, unsupported) in cases {
        let mut dec = VtDecoder::new(None).unwrap();
        let err = dec.decode(&unit).expect_err(name);
        assert_one_line(&err);
        assert_eq!(
            matches!(err, VisionError::Unsupported(_)),
            unsupported,
            "{name}: {err:?}"
        );
        // The decoder is still usable after the error.
        assert!(dec.decode(good).unwrap().is_some(), "{name}");
    }
    // HEVC parameters with an H.264 entry, and a sample entry of the other codec.
    let mut dec = VtDecoder::new(None).unwrap();
    let mut u = good.clone();
    let mut p = (*u.parameters).clone();
    p.codec = Codec::H265;
    u.parameters = Arc::new(p);
    assert!(matches!(dec.decode(&u), Err(VisionError::Unsupported(_))));
}

/// Provisional decode cost: 704×480 at 20 pictures a second for 10 s of stream, one decoder and ten on ten threads.
/// Run with `cargo test --release -p sw-vision -- --ignored --nocapture measure`.
#[test]
#[ignore]
fn measure_decode_and_scale() {
    use std::time::Instant;
    fn run(units: &[AccessUnit]) -> Vec<f64> {
        let mut dec = VtDecoder::new(None).unwrap();
        units
            .iter()
            .map(|u| {
                let start = Instant::now();
                let pic = dec.decode(u).unwrap();
                let ms = start.elapsed().as_secs_f64() * 1000.0;
                assert!(pic.is_some());
                ms
            })
            .collect()
    }
    fn summary(mut ms: Vec<f64>) -> String {
        ms.sort_by(f64::total_cmp);
        let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
        format!(
            "n={} median={:.3} ms p95={:.3} ms",
            ms.len(),
            at(0.5),
            at(0.95)
        )
    }
    for codec in [Codec::H264, Codec::H265] {
        let s = encode(Spec {
            count: 200,
            key_every: 40,
            ..spec(codec, 704, 480)
        });
        let units = Arc::new(s.units);
        println!("{codec:?} one decoder: {}", summary(run(&units)));
        let threads: Vec<_> = (0..10)
            .map(|_| {
                let units = Arc::clone(&units);
                std::thread::spawn(move || run(&units))
            })
            .collect();
        let all: Vec<f64> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        println!("{codec:?} ten decoders on ten threads: {}", summary(all));
    }
}
