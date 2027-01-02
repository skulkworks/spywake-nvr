//! Exports with sound: their size, their times, and what becomes of sound that isn't there.
use super::*;
use crate::{
    Archive,
    tests::{params, setup, unit},
};
use sw_media::{SoundCodec, SoundFormat, SoundUnit, StreamKind, UnitSink};

const S: i64 = 1_000_000;
const LIMITS: ExportLimits = ExportLimits {
    duration_us: 100_000_000,
    bytes: 1 << 30,
    gaps: 10,
};

/// Pictures every 50 ms from 1 s on, for each (from, to) in pictures, with a key picture every second.
struct Footage {
    dir: tempfile::TempDir,
    archive: Archive,
    key: StreamKey,
}
impl Footage {
    fn new(runs: &[(u64, u64)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(setup(dir.path())).unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let writer = archive.writer(&key, false).unwrap();
        for (from, to) in runs {
            for i in *from..*to {
                let first = (i - from) % 20 == 0;
                writer.push(unit(i, first, params())).unwrap();
            }
            writer.discontinuity().unwrap();
        }
        drop(writer);
        archive.close_writer(&key).unwrap();
        Self { dir, archive, key }
    }
    fn hears(&self, units: &[SoundUnit], gone: &[u64]) {
        fake_sound(self.dir.path(), &self.key, units.to_vec(), gone.to_vec());
    }
    fn plain(&self) -> ExportStream {
        let range = self.archive.reader().bind(&self.key, 0, 100 * S).unwrap();
        range.export_skipping_gaps(LIMITS).unwrap()
    }
    fn export(&self) -> ExportStream {
        self.plain().with_sound(LIMITS, SoundFit::Whole).unwrap()
    }
}

fn format(codec: SoundCodec) -> Arc<SoundFormat> {
    let rate = match codec {
        SoundCodec::Aac => 16_000,
        SoundCodec::Ulaw | SoundCodec::Alaw => 8_000,
        SoundCodec::Opus => 48_000,
    };
    Arc::new(SoundFormat {
        codec,
        rate,
        channels: 1,
        config: vec![0x14, 0x08].into(),
    })
}
/// `count` blocks from `from` on, each with its number in it.
fn sound(format: &Arc<SoundFormat>, from: i64, count: u64) -> Vec<SoundUnit> {
    let (long, bytes) = match format.codec {
        SoundCodec::Aac => (64_000, 100),
        SoundCodec::Ulaw | SoundCodec::Alaw => (40_000, 320),
        SoundCodec::Opus => (20_000, 60),
    };
    let block = |n| SoundUnit {
        data: vec![n as u8; bytes].into(),
        format: format.clone(),
        wall_us: from + n as i64 * i64::from(long),
        duration_us: long,
        sequence: n,
    };
    (0..count).map(block).collect()
}

fn read(mut export: ExportStream) -> Vec<u8> {
    let (size, mut file) = (export.content_length, vec![]);
    while let Some(chunk) = export.next_chunk().unwrap() {
        file.extend_from_slice(&chunk);
    }
    assert_eq!(file.len() as u64, size, "the size that was promised");
    file
}

/// A fragment: its track, where it begins, and each sample with how long it lasts.
type Fragment = (u32, u64, Vec<(u32, Vec<u8>)>);
fn fragments(file: &[u8]) -> Vec<Fragment> {
    let number = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
    let (mut at, mut out) = (0, vec![]);
    while at < file.len() {
        let size = number(at) as usize;
        if &file[at + 4..at + 8] == b"moof" {
            let moof = &file[at..at + size];
            let find = |name: &[u8]| at + moof.windows(4).position(|w| w == name).unwrap() + 4;
            assert_eq!(number(find(b"mfhd") + 4) as usize, out.len() + 1);
            let (time, run) = (find(b"tfdt") + 4, find(b"trun") + 4);
            let time = u64::from_be_bytes(file[time..time + 8].try_into().unwrap());
            let mut data = at + number(run + 4) as usize;
            // The flags of a first sample alone, or each sample's behind it.
            let (entries, entry) = match number(run - 4) & 0x400 {
                0 => (run + 12, 8),
                _ => (run + 8, 12),
            };
            let samples = (0..number(run) as usize).map(|n| {
                let entry = entries + n * entry;
                let size = number(entry + 4) as usize;
                data += size;
                (number(entry), file[data - size..data].to_vec())
            });
            out.push((number(find(b"tfhd") + 4), time, samples.collect()));
        }
        at += size;
    }
    assert_eq!(at, file.len());
    out
}
/// The sound of a file, each block with where it begins, after making sure that none begins before or after the one
/// before it ends.
fn heard(file: &[u8]) -> Vec<(u64, Vec<u8>)> {
    let (mut out, mut end) = (vec![], 0);
    for (_, time, samples) in fragments(file).into_iter().filter(|f| f.0 == 2) {
        assert_eq!(time, end, "no hole and nothing twice");
        for (ticks, data) in samples {
            out.push((end, data));
            end += u64::from(ticks);
        }
    }
    out
}

/// Where the pictures begin, in ticks of 90 kHz.
fn shown(file: &[u8]) -> Vec<u64> {
    let all = fragments(file).into_iter();
    all.filter(|f| f.0 == 1).map(|f| f.1).collect()
}
/// The samples of a block of FLAC at 8 kHz as this crate makes them.
fn samples(block: &[u8]) -> Vec<i16> {
    assert_eq!(block[..4], [0xff, 0xf8, 0x74, 0x08]);
    // Its number has a second byte from 128 on.
    let block = &block[if block[4] < 0x80 { 0 } else { 1 }..];
    let count = usize::from(u16::from_be_bytes([block[5], block[6]])) + 1;
    if block[8] == 0 {
        return vec![0; count];
    }
    let bit = |n: usize| i16::from(block[9 + n / 8] >> (7 - n % 8) & 1);
    let empty = (0..).position(|n| bit(n) == 1).unwrap() + 1;
    let wide = 16 - empty;
    let sample = |n| (0..wide).fold(0i16, |v, b| v << 1 | bit(empty + n * wide + b));
    (0..count).map(|n| sample(n) << empty).collect()
}
/// A file's sound as samples of 8 kHz.
fn decoded(file: &[u8]) -> Vec<i16> {
    let blocks = heard(file);
    assert!(
        blocks.iter().all(|(at, _)| at % 800 == 0),
        "blocks of one size"
    );
    blocks.iter().flat_map(|(_, data)| samples(data)).collect()
}
fn law(codec: SoundCodec) -> Option<crate::soundtrack::flac::Law> {
    match codec {
        SoundCodec::Ulaw => Some(crate::soundtrack::flac::Law::Mu),
        SoundCodec::Alaw => Some(crate::soundtrack::flac::Law::A),
        _ => None,
    }
}

#[test]
fn a_file_without_sound_is_the_same_as_ever() {
    let footage = Footage::new(&[(0, 50), (90, 130)]);
    // Worked out with the version before there was sound.
    let fingerprint = |file: &[u8]| {
        file.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, byte| {
            (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
        })
    };
    let plain = read(footage.plain());
    assert_eq!(
        (plain.len(), fingerprint(&plain)),
        (11_105, 6_198_027_416_166_395_398)
    );
    // Asked for and not there.
    let without = footage.export();
    assert!(without.sound().is_none());
    assert!(read(without) == plain);
    // Or in a format nobody can make a track of.
    let mut odd = (*format(SoundCodec::Opus)).clone();
    odd.channels = 6;
    footage.hears(&sound(&Arc::new(odd), S, 50), &[]);
    assert!(read(footage.export()) == plain);
}

#[test]
fn every_kind_of_sound_stands_beside_its_pictures() {
    let footage = Footage::new(&[(0, 60)]);
    for (codec, name, rate, count) in [
        (SoundCodec::Aac, "mp4a.40.2", 16_000, 46),
        (SoundCodec::Opus, "opus", 48_000, 150),
        (SoundCodec::Ulaw, "flac", 8_000, 75),
        (SoundCodec::Alaw, "flac", 8_000, 75),
    ] {
        let units = sound(&format(codec), S, count);
        footage.hears(&units, &[]);
        let export = footage.export();
        let track = export.sound().unwrap();
        assert_eq!((track.codec.as_str(), track.rate), (name, rate));
        let file = read(export);
        if let Some(law) = law(codec) {
            let sent = units.iter().flat_map(|u| u.data.iter());
            let sent: Vec<i16> = sent.map(|byte| law.sample(*byte)).collect();
            assert!(decoded(&file) == sent, "not a sample is different");
        } else {
            let blocks = heard(&file);
            assert_eq!(blocks.len(), count as usize);
            for (unit, (at, data)) in units.iter().zip(&blocks) {
                assert_eq!(*at as i64, (unit.wall_us - S) * i64::from(rate) / S);
                assert!(*data == unit.data);
            }
        }
        // The pictures are where they are without it.
        let pictures = |file: &[u8]| {
            let all = fragments(file).into_iter();
            all.filter(|f| f.0 == 1).collect::<Vec<_>>()
        };
        assert!(pictures(&file) == pictures(&read(footage.plain())));
        // In the order of time, sound after the picture it begins with, and never half a second in one piece.
        let mut shown = 0;
        for (track, time, samples) in fragments(&file) {
            let length: u64 = samples.iter().map(|s| u64::from(s.0)).sum();
            match track {
                1 => shown = time,
                _ => {
                    let begins = time * 90_000 / u64::from(rate);
                    assert!((shown..shown + 4_500).contains(&begins), "{begins} {shown}");
                    assert!(length < u64::from(rate) / 2);
                }
            }
        }
        assert_eq!(fragments(&file)[0].0, 1);
    }
}

#[test]
fn sound_that_begins_late_stops_or_ends_early_keeps_its_place() {
    let footage = Footage::new(&[(0, 100)]);
    for codec in [SoundCodec::Aac, SoundCodec::Opus, SoundCodec::Ulaw] {
        let format = format(codec);
        // From 1.1 s to about 2 s, and a little of it at 4.3 s. The pictures go from 1 s to 6 s.
        let count = match codec {
            SoundCodec::Aac => 14,
            SoundCodec::Opus => 45,
            _ => 22,
        };
        let units = [
            sound(&format, 1_100_000, count),
            sound(&format, 4_300_000, 3),
        ]
        .concat();
        footage.hears(&units, &[]);
        let file = read(footage.export());
        let (blocks, pictures) = (heard(&file), shown(&file));
        let rate = u64::from(format.rate);
        for (unit, near) in [(&units[0], 1), (&units[count as usize], rate * 32 / 1_000)] {
            // Beside the picture that was taken with it.
            let wanted = pictures[((unit.wall_us - S) / 50_000) as usize] * rate / 90_000;
            let begins = match law(codec) {
                Some(law) => {
                    let (first, from) = (law.sample(unit.data[0]), wanted as usize - 400);
                    let at = decoded(&file)[from..].iter().position(|s| *s == first);
                    (from + at.unwrap()) as u64
                }
                None => {
                    let all = blocks.iter().filter(|(_, data)| *data == unit.data);
                    all.map(|(at, _)| *at)
                        .min_by_key(|at| at.abs_diff(wanted))
                        .unwrap()
                }
            };
            assert!(
                begins.abs_diff(wanted) <= near,
                "{codec:?} {begins} {wanted}"
            );
        }
        // The first picture stays for less than one more block.
        assert_eq!(pictures[0], 0);
        assert!((4_500..4_500 + 5_760).contains(&pictures[1]));
        assert!(
            pictures[2..]
                .windows(2)
                .all(|p| p[1].abs_diff(p[0] + 4_500) <= 1)
        );
        // Silence goes on to the last picture, so that nobody waits for more.
        let last = blocks.last().unwrap().0;
        assert!(last + rate / 5 >= 5 * rate, "{codec:?} ends at {last}");
    }
}

#[test]
fn sound_in_a_gap_is_left_out_with_it() {
    // 1 to 3 s and 7 to 9 s.
    let footage = Footage::new(&[(0, 40), (120, 160)]);
    let format = format(SoundCodec::Opus);
    footage.hears(&sound(&format, S, 400), &[]);
    let file = read(footage.export());
    let blocks = heard(&file);
    assert_eq!(blocks.len(), 200);
    assert_eq!(blocks[99].1[0], 99);
    // What was heard at 7 s goes with the picture of 7 s, which is shown after 2.
    assert_eq!(blocks[100], (96_000, vec![(300 % 256) as u8; 60]));
    // A block that goes on into the gap isn't there, and neither is one that began in it. AAC has one of silence between them,
    // and the last picture before the gap waits for it.
    footage.hears(&sound(&self::format(SoundCodec::Aac), S, 130), &[]);
    let file = read(footage.export());
    let blocks = heard(&file);
    let numbers: Vec<u8> = blocks.iter().map(|(_, data)| data[0]).collect();
    let silent = blocks.iter().position(|(_, data)| data[..] == [0, 0, 0, 7]);
    assert_eq!(silent, Some(31));
    assert_eq!(
        numbers,
        (0..32).map(|n| n % 31).chain(94..125).collect::<Vec<u8>>()
    );
    // Block 94 was heard 16 ms after the picture of 7 s was taken.
    let after = blocks[32].0 * 90_000 / 16_000 - shown(&file)[40];
    assert!(after.abs_diff(1_440) <= 9, "{after}");
    // G.711 goes on in the same block.
    footage.hears(
        &sound(&self::format(SoundCodec::Ulaw), S + 30_000, 220),
        &[],
    );
    let heard = decoded(&read(footage.export()));
    let second = law(SoundCodec::Ulaw).unwrap().sample(150);
    assert_eq!(heard.iter().position(|s| *s == second), Some(16_000 + 240));
}

#[test]
fn a_clock_that_runs_apart_is_put_right_before_it_is_heard() {
    let footage = Footage::new(&[(0, 1_000)]);
    for codec in [SoundCodec::Aac, SoundCodec::Opus, SoundCodec::Ulaw] {
        let format = format(codec);
        let rate = i64::from(format.rate);
        for (by, name) in [(1_003, "slow"), (997, "fast")] {
            let count = match codec {
                SoundCodec::Aac => 625,
                SoundCodec::Opus => 2_000,
                _ => 1_000,
            };
            let mut units = sound(&format, S, count);
            // 40 s, and the last one can be told from all others.
            units.last_mut().unwrap().data = vec![0x80; units[0].data.len()].into();
            for unit in &mut units {
                unit.wall_us = S + (unit.wall_us - S) * by / 1_000;
            }
            footage.hears(&units, &[]);
            let file = read(footage.export());
            assert_eq!(shown(&file), shown(&read(footage.plain())));
            if let Some(law) = law(codec) {
                let all = decoded(&file);
                let last = all.len()
                    - all
                        .iter()
                        .rev()
                        .position(|s| *s == law.sample(0x80))
                        .unwrap();
                let last = last as i64 - 320;
                let wanted = (units[999].wall_us - S) * rate / S;
                let off = (last - wanted).abs();
                assert!(off <= rate / 50, "{name}: {off}");
                continue;
            }
            let (mut next, mut off, mut out) = (0, 0, 0);
            for (at, data) in heard(&file) {
                let Some(n) = units[next..].iter().take(3).position(|u| u.data == data) else {
                    continue;
                };
                let wanted = (units[next + n].wall_us - S) * rate / S;
                off = off.max((at as i64 - wanted).abs());
                (next, out) = (next + n + 1, out + n);
            }
            assert!(next + 2 >= units.len(), "{codec:?} {name}: {next}");
            assert!(off <= rate * 34 / 1_000, "{codec:?} {name}: {off}");
            assert_eq!(out > 0, name == "fast", "{codec:?}: {out} left out");
        }
    }
}

#[test]
fn the_sound_of_parts_fits_together_wherever_they_were_cut() {
    let footage = Footage::new(&[(0, 200)]);
    let part = |from_us: i64, until_us: i64| {
        let range = (footage
            .archive
            .reader()
            .bind(&footage.key, from_us, until_us))
        .unwrap();
        let export = range.export_skipping_gaps(LIMITS).unwrap();
        let fit = SoundPart {
            zero_us: S,
            from_us: from_us.min(export.start_us),
            until_us,
        };
        let plain = shown(&read(range_again(&footage, from_us, until_us)));
        let file = read(export.with_sound(LIMITS, SoundFit::Part(fit)).unwrap());
        assert_eq!(shown(&file), plain, "every picture at its time");
        let sound = fragments(&file).into_iter().filter(|f| f.0 == 2);
        sound
            .map(|(_, at, samples)| (at, samples))
            .collect::<Vec<_>>()
    };
    for (codec, begins) in [
        (SoundCodec::Aac, 937_000),
        (SoundCodec::Aac, 1_024_000),
        (SoundCodec::Opus, 1_007_000),
        (SoundCodec::Ulaw, 1_013_000),
    ] {
        footage.hears(&sound(&format(codec), begins, 400), &[]);
        let whole = part(S, 11 * S).concat_samples();
        // The second sends again what the first had from its last whole picture on, as it does while an event goes on.
        let parts = [
            part(S, 3_430_000),
            part(3_430_000, 6 * S),
            part(6 * S, 11 * S),
        ];
        let mut joined = vec![];
        for (n, sent) in parts.iter().enumerate() {
            let until = parts.get(n + 1).map_or(u64::MAX, |next| next[0].0);
            let kept = sent.iter().take_while(|(at, _)| *at < until);
            let kept: Vec<_> = kept.cloned().collect();
            let end = kept
                .last()
                .map(|(at, s)| at + s.iter().map(|s| u64::from(s.0)).sum::<u64>());
            assert!(
                until == u64::MAX || end == Some(until),
                "{codec:?} {end:?} {until}"
            );
            joined.extend(kept);
        }
        assert!(joined.concat_samples() == whole, "{codec:?} {begins}");
    }
    // A camera whose durations are off by a hair, and one that changes its format inside the first part.
    let mut jitter = sound(&format(SoundCodec::Aac), S, 160);
    for unit in &mut jitter {
        unit.duration_us -= (unit.sequence % 3) as u32 * 70;
    }
    footage.hears(&jitter, &[]);
    let fits = |from, until| {
        let sent = part(from, until);
        let ends =
            |f: &(u64, Vec<(u32, Vec<u8>)>)| f.0 + f.1.iter().map(|s| u64::from(s.0)).sum::<u64>();
        assert!(sent.windows(2).all(|f| ends(&f[0]) == f[1].0));
        (sent[0].0, ends(sent.last().unwrap()))
    };
    assert_eq!(fits(S, 5 * S).1, fits(5 * S, 9 * S).0);
    let switched = [
        sound(&format(SoundCodec::Aac), S, 10),
        sound(&format(SoundCodec::Opus), 1_700_000, 400),
    ];
    footage.hears(&switched.concat(), &[]);
    assert_eq!(fits(S, 5 * S).1, fits(5 * S, 9 * S).0);
    // One in which nothing was heard goes on with the track, so that they stay one film. Without any there is none.
    let quiet = |units: &[SoundUnit]| {
        footage.hears(units, &[]);
        part(6 * S, 8 * S).concat_samples()
    };
    let silent = quiet(&sound(&format(SoundCodec::Aac), S, 10));
    assert_eq!(silent.len(), 31);
    assert!(silent.iter().all(|(_, data)| data[..] == [0, 0, 0, 7]));
    assert!(quiet(&[]).is_empty());
}

fn range_again(footage: &Footage, from_us: i64, until_us: i64) -> ExportStream {
    let range = footage
        .archive
        .reader()
        .bind(&footage.key, from_us, until_us);
    range.unwrap().export_skipping_gaps(LIMITS).unwrap()
}

trait Samples {
    fn concat_samples(&self) -> Vec<(u32, Vec<u8>)>;
}
impl Samples for Vec<(u64, Vec<(u32, Vec<u8>)>)> {
    fn concat_samples(&self) -> Vec<(u32, Vec<u8>)> {
        self.iter()
            .flat_map(|(_, samples)| samples.clone())
            .collect()
    }
}

#[test]
fn sound_that_goes_missing_leaves_silence_and_the_size_as_promised() {
    let footage = Footage::new(&[(0, 100)]);
    for codec in [SoundCodec::Aac, SoundCodec::Opus, SoundCodec::Ulaw] {
        let units = sound(&format(codec), S, 70);
        // Two and a half of the camera's blocks make one of FLAC.
        let silent: &[usize] = match codec {
            SoundCodec::Ulaw => &[4, 5, 16],
            _ => &[10, 11, 12, 40],
        };
        footage.hears(&units, &[]);
        let whole = heard(&read(footage.export()));
        footage.hears(&units, &[10, 11, 12, 40]);
        let broken = heard(&read(footage.export()));
        assert_eq!(whole.len(), broken.len());
        for (n, (a, b)) in whole.iter().zip(&broken).enumerate() {
            assert_eq!(a.0, b.0);
            assert_eq!(a.1 == b.1, !silent.contains(&n), "{codec:?} {n}");
        }
    }
}

#[test]
fn what_is_deleted_before_it_is_sent_leaves_as_much_silence_and_what_comes_after_it() {
    let footage = Footage::new(&[(0, 200)]);
    // Packets of 60 ms with next to nothing in them, which are smaller than silence, and some of 20 ms.
    let opus = format(SoundCodec::Opus);
    let long = |n: u64| SoundUnit {
        data: vec![n as u8; if n.is_multiple_of(7) { 40 } else { 1 }].into(),
        format: opus.clone(),
        wall_us: S + n as i64 * 60_000,
        duration_us: 60_000,
        sequence: n,
    };
    let kinds = [
        (0..160).map(long).collect(),
        sound(&opus, S, 480),
        sound(&format(SoundCodec::Aac), S, 150),
        sound(&format(SoundCodec::Ulaw), S, 240),
    ];
    for units in kinds {
        let codec = units[0].format.codec;
        footage.hears(&units, &[]);
        let whole = heard(&read(footage.export()));
        // A few can't be read.
        footage.hears(&units, &[10, 11, 12, 40]);
        assert_eq!(heard(&read(footage.export())).len(), whole.len());
        // The size is worked out at the third look: then all before 8 s is deleted.
        footage.hears(&units, &[]);
        fake::delete(&footage.key, footage.dir.path(), 3, 8 * S);
        let left = heard(&read(footage.export()));
        let end = |all: &[(u64, Vec<u8>)]| all[all.len() - 5..].to_vec();
        assert_eq!(end(&left), end(&whole), "{codec:?}");
        assert!(left[..5] != whole[..5]);
    }
}

#[test]
fn sound_counts_toward_the_limit_and_the_longest_format_is_taken() {
    let footage = Footage::new(&[(0, 100)]);
    let (first, second) = (format(SoundCodec::Ulaw), format(SoundCodec::Aac));
    let units = [sound(&first, S, 25), sound(&second, 2 * S, 50)].concat();
    footage.hears(&units, &[]);
    let export = footage.export();
    assert_eq!(export.sound().unwrap().codec, "mp4a.40.2");
    let size = export.content_length;
    let blocks = heard(&read(export));
    let begins = blocks.iter().find(|(_, d)| d.len() == 100).unwrap().0;
    assert_eq!(begins, 16_384);
    let tight = |bytes| {
        let limits = ExportLimits { bytes, ..LIMITS };
        footage.plain().with_sound(limits, SoundFit::Whole)
    };
    assert!(tight(size).is_ok());
    assert!(matches!(tight(size - 1), Err(Error::LimitExceeded)));
}
