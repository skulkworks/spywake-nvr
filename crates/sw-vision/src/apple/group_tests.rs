//! [`decode_group`] on synthetic streams encoded in the test by VideoToolbox (`encode.rs`), with and without
//! reordered (B) pictures: the picture returned is the target unit's own, checked against its pattern, at the coded
//! size.

use super::decode_group;
use super::encode::{Spec, Stream, encode};
use super::tests::{TOLERANCE, assert_pattern, pattern_error};
use crate::VisionError;
use std::time::{Duration, Instant};
use sw_media::Codec;

const WIDTH: u16 = 1280;
const HEIGHT: u16 = 720;

/// A stream whose units carry presentation times, as a camera's do: picture number `n` is shown at `n` × 50 ms.
fn stream(codec: Codec, reorder: bool) -> Stream {
    let mut s = encode(Spec {
        codec,
        width: WIDTH,
        height: HEIGHT,
        count: 40,
        key_every: 20,
        reorder,
    });
    if reorder {
        assert!(
            s.numbers.windows(2).any(|w| w[1] < w[0]),
            "the encoder made no reordered stream (picture order {:?}), so this test cannot run; this is not a \
             decoder fault",
            s.numbers
        );
    }
    for (unit, &n) in s.units.iter_mut().zip(&s.numbers) {
        unit.wall_us = 1_700_000_000_000_000 + i64::from(n) * 50_000;
    }
    s
}

/// Where the decode of unit `target` starts: the last key at or before it in decode order that is shown at or before
/// it. A picture shown before the key that precedes it in decode order (a leading picture of an open group, as the
/// HEVC encoder makes them after a CRA key) refers to pictures before that key, so its decode starts a group earlier.
fn start(s: &Stream, target: usize) -> usize {
    (0..=target)
        .rev()
        .find(|&i| s.units[i].key && s.units[i].wall_us <= s.units[target].wall_us)
        .expect("a key before the target")
}

/// Every picture of the stream, decoded from the key its decode starts at, is the target unit's own picture, at the
/// coded size, with the unit's time and sequence.
fn every_target_is_its_own_picture(codec: Codec, reorder: bool) {
    let s = stream(codec, reorder);
    for target in 0..s.units.len() {
        let from = start(&s, target);
        let units = &s.units[from..=target];
        let pic = decode_group(units, target - from, 16.0 / 9.0, None)
            .unwrap_or_else(|e| panic!("{codec:?} from {from}, target {target}: {e}"));
        let n = s.numbers[target];
        assert_eq!((pic.width(), pic.height()), (WIDTH, HEIGHT));
        assert_eq!(
            (pic.at_us(), pic.sequence()),
            (s.units[target].wall_us, s.units[target].sequence)
        );
        assert!((pic.aspect() - 16.0 / 9.0).abs() < 1e-6);
        assert_pattern(&pic, n, WIDTH, HEIGHT);
        // The check can fail: a neighbouring picture's pattern is rejected.
        assert!(pattern_error(&pic, n + 1, WIDTH, HEIGHT) > TOLERANCE);
    }
}

#[test]
fn h264_group_gives_each_target_picture() {
    every_target_is_its_own_picture(Codec::H264, false);
}

#[test]
fn hevc_group_gives_each_target_picture() {
    every_target_is_its_own_picture(Codec::H265, false);
}

#[test]
fn reordered_h264_group_gives_each_target_picture() {
    every_target_is_its_own_picture(Codec::H264, true);
}

#[test]
fn reordered_hevc_group_gives_each_target_picture() {
    every_target_is_its_own_picture(Codec::H265, true);
}

#[test]
fn the_aspect_is_the_one_asked_for_whatever_the_coded_size() {
    let s = stream(Codec::H264, false);
    let pic = decode_group(&s.units[..3], 2, 4.0 / 3.0, None).unwrap();
    assert_eq!((pic.width(), pic.height()), (WIDTH, HEIGHT));
    assert!((pic.aspect() - 4.0 / 3.0).abs() < 1e-6);
}

#[test]
fn a_group_must_start_at_a_key_and_hold_its_target() {
    let s = stream(Codec::H264, false);
    // The encoder may add keys of its own, so the group starts at the first unit that is not one.
    let delta = (1..s.units.len()).find(|&i| !s.units[i].key).unwrap();
    assert_eq!(
        decode_group(&s.units[delta..delta + 4], 2, 16.0 / 9.0, None).err(),
        Some(VisionError::BadGeometry)
    );
    assert_eq!(
        decode_group(&s.units[..5], 5, 16.0 / 9.0, None).err(),
        Some(VisionError::BadGeometry)
    );
    assert_eq!(
        decode_group(&[], 0, 16.0 / 9.0, None).err(),
        Some(VisionError::BadGeometry)
    );
    assert_eq!(
        decode_group(&s.units[..5], 2, f32::NAN, None).err(),
        Some(VisionError::BadGeometry)
    );
    // A target shown before the group's key.
    let r = stream(Codec::H265, true);
    let (key, leading) = (1..r.units.len())
        .filter(|&i| r.units[i].key)
        .find_map(|k| {
            (k + 1..r.units.len())
                .find(|&j| r.units[j].wall_us < r.units[k].wall_us)
                .map(|j| (k, j))
        })
        .expect("an open group with a leading picture");
    assert_eq!(
        decode_group(&r.units[key..=leading], leading - key, 16.0 / 9.0, None).err(),
        Some(VisionError::BadGeometry)
    );
}

#[test]
fn parameters_that_change_within_the_group_are_refused() {
    let a = stream(Codec::H264, false);
    let b = stream(Codec::H265, false);
    let mut units = a.units[..3].to_vec();
    units.push(b.units[1].clone());
    assert!(matches!(
        decode_group(&units, 3, 16.0 / 9.0, None),
        Err(VisionError::Unsupported(_))
    ));
}

#[test]
fn a_deadline_that_has_passed_stops_the_decode() {
    let s = stream(Codec::H264, false);
    let past = Instant::now() - Duration::from_millis(1);
    assert!(matches!(
        decode_group(&s.units[..10], 9, 16.0 / 9.0, Some(past)),
        Err(VisionError::Failed(_))
    ));
}

/// The snapshot renditions' release measurement: the time to make one main-stream rendition, [`decode_group`] and the
/// 1920-wide WebP at quality 70 as the server makes it, from the 4K fixture clips (`SW_TEST_CLIPS`, the directory
/// holding `main-h264.mp4` and `main-h265.mp4`; `SW_TEST_CLIP` picks one, else both). For each clip, the longest
/// group's last picture (the most a rendition decodes) and its key (the least), five times each after one untimed run.
/// The pictures are never written anywhere. With `SW_TEST_LOAD_ONLY` set it only reads the clip, so running the test
/// binary under `/usr/bin/time -l` once each way gives the rendition's peak memory over the reading's.
///
/// `SW_TEST_CLIPS=$PWD/media/clips cargo test --offline --release -p sw-vision group_tests::rendition_cost --
/// --ignored --nocapture`
#[test]
#[ignore = "reads the fixture clips; run in release with SW_TEST_CLIPS set"]
fn rendition_cost() {
    use crate::StillEncoder;
    let Some(dir) = std::env::var_os("SW_TEST_CLIPS").map(std::path::PathBuf::from) else {
        eprintln!("skipped: SW_TEST_CLIPS is not set");
        return;
    };
    let names: Vec<String> = match std::env::var("SW_TEST_CLIP") {
        Ok(name) => vec![name],
        Err(_) => vec!["main-h264.mp4".into(), "main-h265.mp4".into()],
    };
    for name in names {
        let units = crate::test_mp4::mp4_units(&dir.join(&name));
        let keys: Vec<usize> = (0..units.len()).filter(|&i| units[i].key).collect();
        let (start, end) = keys
            .iter()
            .zip(keys.iter().skip(1).chain([&units.len()]))
            .map(|(&a, &b)| (a, b))
            .max_by_key(|(a, b)| b - a)
            .unwrap();
        let p = &units[0].parameters;
        println!(
            "{name}: {:?} {}x{}, {} pictures, keys at {keys:?}; longest group {start}..{end}",
            p.codec,
            p.width,
            p.height,
            units.len()
        );
        if std::env::var_os("SW_TEST_LOAD_ONLY").is_some() {
            continue;
        }
        let group = &units[start..end];
        let aspect = f32::from(p.width) / f32::from(p.height);
        for (what, target) in [("last picture", group.len() - 1), ("key", 0)] {
            let make = || {
                let decoded = Instant::now();
                let picture = decode_group(&group[..=target], target, aspect, None).unwrap();
                let decode = decoded.elapsed();
                let encoded = Instant::now();
                let still = crate::WebpEncoder::new()
                    .encode(&picture, 1920, 70)
                    .unwrap();
                (
                    decode,
                    encoded.elapsed(),
                    still.width,
                    still.height,
                    still.bytes.len(),
                )
            };
            let _ = make();
            let mut runs: Vec<_> = (0..5).map(|_| make()).collect();
            runs.sort_by_key(|r| r.0 + r.1);
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let (median, worst) = (runs[2], runs[4]);
            println!(
                "  {what} ({} pictures decoded): median {:.1} ms (decode {:.1}, encode {:.1}), slowest {:.1} ms; \
                 {}x{}, {} bytes",
                target + 1,
                ms(median.0 + median.1),
                ms(median.0),
                ms(median.1),
                ms(worst.0 + worst.1),
                median.2,
                median.3,
                median.4
            );
        }
    }
}

/// The timed stills' release measurement: one key-picture timed still (`decode_group(&[key], 0, aspect, None)`
/// and 1920-wide WebP at quality 70) across every key picture in the 4K fixture clips (`SW_TEST_CLIPS`,
/// optional `SW_TEST_CLIP`). Reports decode/encode time and mean/min/max WebP byte size. With
/// `SW_TEST_LOAD_ONLY` set it only reads the clip so `/usr/bin/time -l` gives peak memory over load.
#[test]
#[ignore = "reads the fixture clips; run in release with SW_TEST_CLIPS set"]
fn timed_still_cost() {
    use crate::StillEncoder;
    let Some(dir) = std::env::var_os("SW_TEST_CLIPS").map(std::path::PathBuf::from) else {
        eprintln!("skipped: SW_TEST_CLIPS is not set");
        return;
    };
    let names: Vec<String> = match std::env::var("SW_TEST_CLIP") {
        Ok(name) => vec![name],
        Err(_) => vec!["main-h264.mp4".into(), "main-h265.mp4".into()],
    };
    for name in names {
        let units = crate::test_mp4::mp4_units(&dir.join(&name));
        let keys: Vec<usize> = (0..units.len()).filter(|&i| units[i].key).collect();
        let p = &units[0].parameters;
        println!(
            "{name}: {:?} {}x{}, {} pictures, {} keys",
            p.codec,
            p.width,
            p.height,
            units.len(),
            keys.len()
        );
        if std::env::var_os("SW_TEST_LOAD_ONLY").is_some() {
            continue;
        }
        let aspect = f32::from(p.width) / f32::from(p.height);
        let width = 1920u16.min(p.width) & !1;
        let encode_one = |idx: usize| {
            let t0 = Instant::now();
            let picture = decode_group(&units[idx..=idx], 0, aspect, None).unwrap();
            let decode = t0.elapsed();
            let t1 = Instant::now();
            let still = crate::WebpEncoder::new()
                .encode(&picture, width, 70)
                .unwrap();
            (
                decode,
                t1.elapsed(),
                still.width,
                still.height,
                still.bytes.len(),
            )
        };
        // Warm up VideoToolbox once on the first key.
        let _ = encode_one(keys[0]);
        let mut runs: Vec<_> = keys.iter().map(|&idx| encode_one(idx)).collect();
        let sizes: Vec<usize> = runs.iter().map(|r| r.4).collect();
        let mean_bytes = sizes.iter().sum::<usize>() as f64 / sizes.len() as f64;
        let min_bytes = *sizes.iter().min().unwrap();
        let max_bytes = *sizes.iter().max().unwrap();
        runs.sort_by_key(|r| r.0 + r.1);
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let median = runs[runs.len() / 2];
        let worst = *runs.last().unwrap();
        println!(
            "  {} keys decoded: median {:.1} ms (decode {:.1}, encode {:.1}), slowest {:.1} ms; \
             {}x{}, WebP bytes mean {:.0} (min {}, max {})",
            runs.len(),
            ms(median.0 + median.1),
            ms(median.0),
            ms(median.1),
            ms(worst.0 + worst.1),
            median.2,
            median.3,
            mean_bytes,
            min_bytes,
            max_bytes
        );
    }
}
