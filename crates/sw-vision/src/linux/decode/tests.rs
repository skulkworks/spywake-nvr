//! The decoder on the clips in `clips/`, against the hashes of ffmpeg's own pictures, and its choice between the card and
//! the processor with stand-ins for both.
//!
//! The card's half runs where there is a card that decodes, and says so where there is none.

use super::*;
use crate::test_mp4::mp4_units;
use group::decode_with;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Mutex;
use sw_media::Codec;

const SOFTWARE_ONLY: Engines = Engines {
    card: no_card,
    software: software::open,
};
const CARD_ONLY: Engines = Engines {
    card: vaapi::open,
    software: no_card,
};
const WIDE: f32 = 16.0 / 9.0;

fn no_card(_: &Parameters) -> Result<Box<dyn Engine>, String> {
    Err("not in this test".to_string())
}

fn clip(name: &str) -> Vec<AccessUnit> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/linux/decode/clips");
    mp4_units(&dir.join(format!("{name}.mp4")))
}

/// The SHA-256 of each picture as ffmpeg decodes it, in the order shown.
fn hashes(name: &str) -> Vec<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/linux/decode/clips");
    let text = std::fs::read_to_string(dir.join(format!("{name}.sha256"))).unwrap();
    text.lines().map(str::to_string).collect()
}

fn hash(y: &[u8], uv: &[u8]) -> String {
    let mut sum = Sha256::new();
    sum.update(y);
    sum.update(uv);
    sum.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The decoders to test: the processor, and the card where there is one.
fn paths(parameters: &Parameters) -> Vec<(&'static str, Engines)> {
    let mut paths = vec![("processor", SOFTWARE_ONLY)];
    match vaapi::open(parameters) {
        Ok(_) => paths.push(("card", CARD_ONLY)),
        Err(e) => eprintln!("the card is not tested: {e}"),
    }
    paths
}

/// Every picture of streams in order is ffmpeg's, bit for bit, on both paths, with the time of its own unit.
#[test]
fn pictures_are_ffmpegs_bit_for_bit() {
    for name in ["sub-h264", "sub-h265", "wide-h264", "wide-h265"] {
        let (units, want) = (clip(name), hashes(name));
        assert_eq!(units.len(), want.len());
        for (path, engines) in paths(&units[0].parameters) {
            let mut decoder = LinuxDecoder::with_engines(None, engines).unwrap();
            for (unit, want) in units.iter().zip(&want) {
                let (small, native) = decoder.decode_with_native(unit).unwrap().unwrap();
                let native = native.unwrap();
                let size = (unit.parameters.width, unit.parameters.height);
                assert_eq!((native.width(), native.height()), size);
                assert_eq!((small.width(), small.height()), (640, 360));
                for picture in [&small, &native] {
                    assert_eq!(
                        (picture.at_us(), picture.sequence()),
                        (unit.wall_us, unit.sequence)
                    );
                }
                let (y, uv) = native.to_nv12();
                assert_eq!(
                    &hash(&y, &uv),
                    want,
                    "{name} {} on the {path}",
                    unit.sequence
                );
            }
        }
    }
}

/// Cameras whose H.264 parameters leave out that pictures are never reordered have each picture out with its own unit all
/// the same, not four units later; and so do those that name a level too low for their pictures.
#[test]
fn h264_that_does_not_mention_reordering_comes_out_at_once() {
    for level in [None, Some(10)] {
        let mut units = clip("wide-h264");
        // The record's SPS written again without its VUI: 8 bytes of record before it, its length in the last two.
        let entry = units[0].parameters.sample_entry.to_vec();
        let record = entry.windows(4).position(|w| w == b"avcC").unwrap() + 4;
        let len = usize::from(entry[record + 6]) << 8 | usize::from(entry[record + 7]);
        let old = &entry[record + 8..record + 8 + len];
        let mut sps = kodecs_h264::Sps::parse(old, len).unwrap();
        sps.vui = None;
        let mut new = Vec::new();
        sps.write(3, &mut new).unwrap();
        let new = &mut new[4..];
        if let Some(level) = level {
            new[3] = level;
        }
        let shorter = (len - new.len()) as u32;
        let mut made = entry[..record + 6].to_vec();
        made.extend((new.len() as u16).to_be_bytes());
        made.extend(&*new);
        made.extend(&entry[record + 8 + len..]);
        for at in [0, record - 8] {
            let size = u32::from_be_bytes(made[at..at + 4].try_into().unwrap()) - shorter;
            made[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
        let parameters = Arc::new(Parameters {
            sample_entry: made.into(),
            ..(*units[0].parameters).clone()
        });
        for unit in &mut units {
            unit.parameters = Arc::clone(&parameters);
        }
        for (path, engines) in paths(&parameters) {
            let mut decoder = LinuxDecoder::with_engines(None, engines).unwrap();
            for (unit, want) in units.iter().zip(hashes("wide-h264")) {
                let picture = decoder.decode(unit).unwrap().unwrap();
                let (y, uv) = picture.to_nv12();
                assert_eq!(
                    hash(&y, &uv),
                    want,
                    "{} on the {path}, {level:?}",
                    unit.sequence
                );
            }
        }
    }
}

/// A camera whose kind of video neither decoder takes is told so in words, at each key, without its card being opened
/// again.
#[test]
fn video_that_is_not_supported_is_refused_plainly() {
    static OPENED: AtomicU64 = AtomicU64::new(0);
    fn card(parameters: &Parameters) -> Result<Box<dyn Engine>, String> {
        OPENED.fetch_add(1, Ordering::Relaxed);
        // The real one where there is one: it must refuse these too.
        vaapi::open(parameters).or_else(|_| software::open(parameters))
    }
    let engines = Engines {
        card,
        software: software::open,
    };
    for (name, reason) in [
        ("woven-h264", "interlaced H.264 video"),
        ("chroma-h264", "H.264 video that is not 4:2:0"),
    ] {
        OPENED.store(0, Ordering::Relaxed);
        let mut decoder = LinuxDecoder::with_engines(None, engines).unwrap();
        for unit in clip(name) {
            assert!(unit.key);
            let refused = VisionError::Unsupported(reason.to_string());
            assert_eq!(decoder.decode(&unit).err(), Some(refused));
            // As the camera's thread does after an error.
            decoder.reset();
        }
        assert_eq!(OPENED.load(Ordering::Relaxed), 1, "{name}");
    }
}

/// Each picture of a group is ffmpeg's too, with pictures out of order and groups that lead into the next.
#[test]
fn a_group_gives_the_picture_asked_for() {
    for name in ["sub-h264", "order-h264", "order-h265"] {
        let (units, want) = (clip(name), hashes(name));
        let mut order: Vec<usize> = (0..units.len()).collect();
        order.sort_by_key(|&i| units[i].wall_us);
        for (path, engines) in paths(&units[0].parameters) {
            for (place, &target) in order.iter().enumerate() {
                // The last key shown no later than the target, as a rendition starts from.
                let from = (0..=target)
                    .rev()
                    .find(|&i| units[i].key && units[i].wall_us <= units[target].wall_us)
                    .unwrap();
                let group = &units[from..];
                let got = decode_with(engines, group, target - from, WIDE, None)
                    .unwrap_or_else(|e| panic!("{name} {target} on the {path}: {e}"));
                assert_eq!(got.at_us(), units[target].wall_us);
                let (y, uv) = got.to_nv12();
                assert_eq!(hash(&y, &uv), want[place], "{name} {target} on the {path}");
            }
        }
    }
}

/// A stream the card refuses is decoded on the processor from its first picture, and it says why.
#[test]
fn ten_bit_video_is_cut_to_eight_on_the_processor() {
    let (units, want) = (clip("deep-h265"), hashes("deep-h265"));
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&said);
    let mut decoder = LinuxDecoder::new(None)
        .unwrap()
        .on_change(move |now| sink.lock().unwrap().push(now.clone()));
    for (unit, want) in units.iter().zip(&want) {
        let (_, native) = decoder.decode_with_native(unit).unwrap().unwrap();
        let (y, uv) = native.unwrap().to_nv12();
        assert_eq!(&hash(&y, &uv), want, "{}", unit.sequence);
    }
    let said = said.lock().unwrap();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].on, DecodesOn::Processor);
    assert!(said[0].because.is_some());
}

/// Full-range samples come out in video range, as the Mac gives them, at both sizes.
#[test]
fn full_range_video_is_brought_to_video_range() {
    let units = clip("full-h264");
    for (path, engines) in paths(&units[0].parameters) {
        let full = decode_with(engines, &units, 0, WIDE, None).unwrap();
        let mut decoder = LinuxDecoder::with_engines(None, engines).unwrap();
        let (small, native) = decoder.decode_with_native(&units[0]).unwrap().unwrap();
        assert!(full.to_nv12() == native.unwrap().to_nv12());
        for picture in [full, small] {
            let (y, uv) = picture.to_nv12();
            // ffmpeg's test picture holds black and white, which are 0 and 255 before.
            let ends = |v: &[u8]| (*v.iter().min().unwrap(), *v.iter().max().unwrap());
            let (luma, chroma) = (ends(&y), ends(&uv));
            assert!(
                luma.0 >= 16 && luma.0 < 24 && luma.1 <= 235 && luma.1 > 220,
                "{luma:?} on the {path}"
            );
            assert!(
                chroma.0 >= 16 && chroma.1 <= 240,
                "{chroma:?} on the {path}"
            );
        }
    }
}

#[test]
fn a_stream_that_reorders_is_refused() {
    for name in ["order-h264", "order-h265"] {
        let units = clip(name);
        let mut decoder = LinuxDecoder::with_engines(None, SOFTWARE_ONLY).unwrap();
        let got: Vec<_> = units.iter().map(|u| decoder.decode(u).err()).collect();
        let first = got.iter().position(Option::is_some).unwrap();
        // HEVC says so in its parameters; H.264 shows it with its first B picture.
        assert_eq!(first == 0, units[0].parameters.codec == Codec::H265);
        assert!(
            got[first..]
                .iter()
                .all(|e| *e == Some(VisionError::Reordered))
        );
        // Remembered: the next key is refused without decoding.
        decoder.reset();
        assert_eq!(
            decoder.decode(&units[0]).err(),
            Some(VisionError::Reordered)
        );
    }
}

/// A key is waited for at the start, after a reset, a change of parameters, a unit that does not decode, and a picture
/// that was lost, on both paths.
#[test]
fn a_key_is_waited_for() {
    for name in ["sub-h264", "sub-h265"] {
        let units = clip(name);
        let mut other = units[1].clone();
        other.parameters = Arc::clone(&clip("wide-h264")[0].parameters);
        let mut junk = units[2].clone();
        junk.data = vec![0, 0, 0, 9, 0x41].into();
        assert_eq!(units.iter().filter(|u| u.key).count(), 2);
        let key = units.iter().rposition(|u| u.key).unwrap();
        for (path, engines) in paths(&units[0].parameters) {
            let need = Some(VisionError::NeedKey);
            let mut decoder = LinuxDecoder::with_engines(None, engines).unwrap();
            assert_eq!(decoder.decode(&units[1]).err(), need);
            type Break<'a> = &'a dyn Fn(&mut LinuxDecoder);
            let break_it: [(&str, Break<'_>); 4] = [
                ("reset", &|d| d.reset()),
                ("parameters", &|d| {
                    assert_eq!(d.decode(&other).err(), Some(VisionError::NeedKey));
                }),
                ("junk", &|d| {
                    assert!(matches!(d.decode(&junk), Err(VisionError::Failed(_))));
                }),
                // Units 2 and 3 never came.
                ("lost", &|d| {
                    assert!(matches!(d.decode(&units[4]), Err(VisionError::Failed(_))));
                }),
            ];
            for (what, break_it) in break_it {
                for unit in &units[..2] {
                    assert!(decoder.decode(unit).unwrap().is_some());
                }
                break_it(&mut decoder);
                let got = decoder.decode(&units[5]).err();
                assert_eq!(got, need, "{name}, {what}, on the {path}");
                assert!(decoder.decode(&units[key]).unwrap().is_some());
                assert!(decoder.decode(&units[key + 1]).unwrap().is_some());
                decoder.reset();
            }
        }
    }
}

/// Eight pictures of a decoder at once and no more; a unit decoded with nowhere to go still serves the next one.
#[test]
fn a_ninth_live_picture_is_left_out_and_counted() {
    let units = clip("sub-h265");
    let mut decoder = LinuxDecoder::with_engines(None, SOFTWARE_ONLY).unwrap();
    let mut all = LinuxDecoder::with_engines(None, SOFTWARE_ONLY).unwrap();
    let mut held: Vec<Picture> = (0..8)
        .map(|i| decoder.decode(&units[i]).unwrap().unwrap())
        .collect();
    assert!(decoder.decode(&units[8]).unwrap().is_none());
    assert_eq!(decoder.pool_full_counter().load(Ordering::Relaxed), 1);
    held.pop();
    let ninth = decoder.decode(&units[9]).unwrap().unwrap();
    let mut want = None;
    for unit in &units[..10] {
        want = all.decode(unit).unwrap();
    }
    assert!(ninth.to_nv12() == want.unwrap().to_nv12());
}

#[test]
fn the_aspect_sets_the_height() {
    let units = clip("sub-h264");
    for (aspect, height) in [(None, 360), (Some(4.0 / 3.0), 480), (Some(2.0), 320)] {
        let mut decoder = LinuxDecoder::with_engines(aspect, SOFTWARE_ONLY).unwrap();
        let picture = decoder.decode(&units[0]).unwrap().unwrap();
        assert_eq!((picture.width(), picture.height()), (640, height));
        assert!((picture.aspect() - aspect.unwrap_or(WIDE)).abs() < 1e-6);
    }
    for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0, 0.1, 10.0] {
        let made = LinuxDecoder::new(Some(bad)).err();
        assert_eq!(made, Some(VisionError::BadGeometry));
    }
}

/// A stand-in for a card: the processor's decoder, which fails at one unit as a card does.
struct FailingCard {
    inside: Box<dyn Engine>,
    on: Decoding,
}

/// The unit, by sequence, at which [`FailingCard`] fails.
const FAILS_AT: u64 = 5;

fn failing_card(parameters: &Parameters) -> Result<Box<dyn Engine>, String> {
    Ok(Box::new(FailingCard {
        inside: software::open(parameters)?,
        on: Decoding {
            on: DecodesOn::Card("Test card".to_string()),
            because: None,
        },
    }))
}

impl Engine for FailingCard {
    fn on(&self) -> &Decoding {
        &self.on
    }
    fn submit(&mut self, unit: &[u8], stamp: u64) -> Result<(), Fail> {
        if stamp == FAILS_AT {
            return Err(Fail::Card("the card is gone".to_string()));
        }
        self.inside.submit(unit, stamp)
    }
    fn next(&mut self) -> Result<Option<(u64, Decoded)>, Fail> {
        self.inside.next()
    }
    fn flush(&mut self) {
        self.inside.flush();
    }
    fn scale(&mut self, full: &Decoded, to: (usize, usize)) -> Result<Nv12, Fail> {
        self.inside.scale(full, to)
    }
}

/// A server can be up before its card is: a camera started without one goes to it when its stream starts again.
#[test]
fn a_card_that_was_not_there_is_asked_for_again() {
    use std::sync::atomic::AtomicBool;
    static THERE: AtomicBool = AtomicBool::new(false);
    fn late_card(parameters: &Parameters) -> Result<Box<dyn Engine>, String> {
        match THERE.load(Ordering::Relaxed) {
            true => failing_card(parameters),
            false => Err("no graphics card".to_string()),
        }
    }
    let units = clip("sub-h264");
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&said);
    let engines = Engines {
        card: late_card,
        software: software::open,
    };
    let mut decoder = LinuxDecoder::with_engines(None, engines)
        .unwrap()
        .on_change(move |now| sink.lock().unwrap().push(now.on.clone()));
    assert!(decoder.decode(&units[0]).unwrap().is_some());
    THERE.store(true, Ordering::Relaxed);
    // Not at once: a camera that starts over and over would open the card each time.
    decoder.reset();
    assert!(decoder.decode(&units[0]).unwrap().is_some());
    assert_eq!(*said.lock().unwrap(), [DecodesOn::Processor]);
    decoder.ask_again = Duration::ZERO;
    decoder.reset();
    assert!(decoder.decode(&units[0]).unwrap().is_some());
    let card = DecodesOn::Card("Test card".to_string());
    assert_eq!(*said.lock().unwrap(), [DecodesOn::Processor, card]);
}

/// A group is decoded again on the processor when the card is at fault, and not for a damaged unit or when time is up.
#[test]
fn a_group_starts_over_only_where_that_can_help() {
    static OPENED: AtomicU64 = AtomicU64::new(0);
    fn software(parameters: &Parameters) -> Result<Box<dyn Engine>, String> {
        OPENED.fetch_add(1, Ordering::Relaxed);
        software::open(parameters)
    }
    let run = |card: Open, units: &[AccessUnit], deadline| {
        OPENED.store(0, Ordering::Relaxed);
        let done = decode_with(Engines { card, software }, units, 6, WIDE, deadline).is_ok();
        (done, OPENED.load(Ordering::Relaxed))
    };
    let mut units = clip("sub-h264");
    assert_eq!(run(failing_card, &units, None), (true, 1));
    assert_eq!(run(no_card, &units, None), (true, 1));
    assert_eq!(run(no_card, &units, Some(Instant::now())), (false, 0));
    // Unit 3 never came: a stand-in without a fault of its own stops at 4.
    units.remove(3);
    assert_eq!(run(software::open, &units, None), (false, 0));
}

/// A parameter set in the stream cannot ask for larger pictures than the stream was announced with.
#[test]
fn hevc_larger_than_announced_is_refused() {
    let mut units = clip("sub-h265");
    let small = Arc::new(Parameters {
        width: 64,
        height: 64,
        ..(*units[0].parameters).clone()
    });
    units[0].parameters = small;
    let mut decoder = LinuxDecoder::with_engines(None, SOFTWARE_ONLY).unwrap();
    let refused = decoder.decode(&units[0]);
    assert!(matches!(refused, Err(VisionError::Failed(_))));
}

/// A video parameter set that cannot be read takes neither the picture nor its time with it.
#[test]
fn a_broken_vps_costs_no_picture() {
    let unit = &clip("sub-h265")[0];
    let config = stream::stream_config(&unit.parameters).unwrap();
    let mut annexb = AnnexB::new(&unit.parameters, &config, true).unwrap();
    let bytes = [&[0, 0, 0, 1, 0x40], annexb.unit(unit)].concat();
    let mut engine = software::open(&unit.parameters).unwrap();
    assert!(engine.submit(&bytes, 7).is_ok());
    assert_eq!(
        engine.next().ok().flatten().map(|(stamp, _)| stamp),
        Some(7)
    );
}

/// A card is not opened for one small picture.
#[test]
fn one_small_picture_is_decoded_on_the_processor() {
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&said);
    let engines = Engines {
        card: failing_card,
        software: software::open,
    };
    let mut decoder = LinuxDecoder::with_engines(None, engines)
        .unwrap()
        .for_one_picture()
        .on_change(move |now| sink.lock().unwrap().push(now.on.clone()));
    assert!(decoder.decode(&clip("sub-h264")[0]).unwrap().is_some());
    assert_eq!(*said.lock().unwrap(), [DecodesOn::Processor]);
}

/// A card that fails while it runs hands the camera to the processor at the next key, for good, and says so once.
#[test]
fn a_failing_card_hands_its_camera_to_the_processor() {
    let units = clip("sub-h264");
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&said);
    let engines = Engines {
        card: failing_card,
        software: software::open,
    };
    let mut decoder = LinuxDecoder::with_engines(None, engines)
        .unwrap()
        .on_change(move |now| sink.lock().unwrap().push(now.clone()));
    let mut run = || -> Vec<bool> {
        units
            .iter()
            .map(|u| decoder.decode(u).is_ok_and(|p| p.is_some()))
            .collect()
    };
    let key = units.iter().rposition(|u| u.key).unwrap();
    let want: Vec<bool> = (0..units.len())
        .map(|i| i < FAILS_AT as usize || i >= key)
        .collect();
    assert_eq!(run(), want);
    // From the start again, past where the card failed.
    assert!(run().iter().all(|&decoded| decoded));
    let processor = Decoding {
        on: DecodesOn::Processor,
        because: Some("the card is gone".to_string()),
    };
    let card = Decoding {
        on: DecodesOn::Card("Test card".to_string()),
        because: None,
    };
    assert_eq!(*said.lock().unwrap(), [card, processor]);
}
