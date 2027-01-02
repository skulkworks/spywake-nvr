//! A recording made over on this machine's own decoder and encoder, decoded again and compared picture by picture.

use super::encode::{COLS, ROWS, Spec, encode, luma};
use super::playable::make_playable;
use super::vt::{DecodeSession, PixelBuffer};
use super::vt_encode::{Encoder, Look};
use crate::playable::{CodedPicture, MadePlayable, PlayableFault, PlayableLimits, PlayablePiece};
use crate::stream;
use cidre::{cf, cv};
use std::cell::Cell;
use std::sync::Arc;
use sw_media::{AccessUnit, Codec, Parameters, Recorded, SoundRun, SoundSample};

const LIMITS: PlayableLimits = PlayableLimits {
    long: 1920,
    short: 1080,
    fps: 30,
    bits: 4_000_000,
};

const SPEC: Spec = Spec {
    codec: Codec::H265,
    width: 2560,
    height: 1440,
    count: 50,
    key_every: 20,
    reorder: false,
};

struct Made {
    made: MadePlayable,
    parameters: Parameters,
    fragments: Vec<Vec<CodedPicture>>,
    /// Where each run of sound begins, and how many pictures were written before it.
    sound: Vec<(u64, usize)>,
}

fn make(units: &[AccessUnit]) -> Result<Made, PlayableFault> {
    make_recorded(units.iter().cloned().map(Recorded::Picture))
}

fn make_recorded(recorded: impl Iterator<Item = Recorded>) -> Result<Made, PlayableFault> {
    let (mut fragments, mut told, mut sound) = (Vec::new(), None, Vec::new());
    let made = make_playable(&mut recorded.map(Ok), &LIMITS, &|| false, &mut |piece| {
        match piece {
            PlayablePiece::Pictures(parameters, pictures) => {
                told = Some(parameters.clone());
                fragments.push(pictures.to_vec());
            }
            PlayablePiece::Sound(run) => {
                sound.push((
                    run.at_us as u64 * 9 / 100,
                    fragments.iter().map(Vec::len).sum(),
                ));
            }
        }
        Ok(())
    })?;
    Ok(Made {
        made,
        parameters: told.expect("nothing was written"),
        fragments,
        sound,
    })
}

/// The luma in the middle of each pattern block of every picture, in video range.
fn blocks(parameters: &Parameters, pictures: &[CodedPicture]) -> Vec<Vec<u8>> {
    let record = stream::stream_config(parameters).unwrap().record;
    let (w, h) = (parameters.width, parameters.height);
    let mut session = DecodeSession::new(parameters.codec, w, h, record, None).unwrap();
    let (w, h) = (usize::from(w), usize::from(h));
    let middle = |picture: PixelBuffer| {
        picture.read(|planes| {
            let planes = planes.expect("420v");
            let at = |n| {
                let (x, y) = (n % COLS, n / COLS);
                let row = (y * 2 + 1) * h / (ROWS * 2) * planes.y_stride;
                planes.y[row + (x * 2 + 1) * w / (COLS * 2)]
            };
            (0..COLS * ROWS).map(at).collect()
        })
    };
    let decode = |p: &CodedPicture| middle(session.decode(&p.data).unwrap());
    pictures.iter().map(decode).collect()
}

/// Checks that the pictures are those numbered `numbers`.
fn same_pictures(made: &Made, numbers: impl IntoIterator<Item = u32>) {
    let pictures = made.fragments.concat();
    let blocks = blocks(&made.parameters, &pictures);
    let numbers: Vec<u32> = numbers.into_iter().collect();
    assert_eq!(pictures.len(), numbers.len());
    for (n, found) in numbers.iter().zip(blocks) {
        for (block, found) in found.iter().enumerate() {
            let wanted = luma(*n, block % COLS, block / COLS);
            assert!(
                wanted.abs_diff(*found) <= 4,
                "{n}/{block}: {found}, not {wanted}"
            );
        }
    }
}

#[test]
fn every_picture_comes_back_smaller_and_in_its_place() {
    let made = make(&encode(SPEC).units).unwrap();
    assert_eq!((made.made.width, made.made.height), (1920, 1080));
    assert_eq!(
        (made.parameters.width, made.parameters.height),
        (1920, 1080)
    );
    assert!(
        made.made.codec.starts_with("avc1.64"),
        "{}",
        made.made.codec
    );
    assert_eq!((made.made.pictures, made.made.refused), (50, 0));
    assert_eq!(made.made.duration_us, 2_500_000);
    for fragment in &made.fragments {
        assert!(fragment[0].key);
        assert!(fragment.iter().all(|p| p.ticks == 4500));
        assert!(fragment.len() <= 40);
    }
    same_pictures(&made, 0..50);
}

#[test]
fn sound_follows_the_pictures_it_was_heard_with_and_stays_with_them_after_a_gap() {
    // A run 10 ms after every fifth picture, and a second stretch from picture 20 on.
    let recorded = encode(SPEC).units.into_iter().enumerate();
    let recorded = recorded.flat_map(|(n, mut unit)| {
        unit.wall_us = n as i64 * 50_000;
        let run = (n % 5 == 0).then_some(SoundRun {
            at: 0,
            at_us: unit.wall_us + 10_000,
            rate: 16_000,
            samples: vec![SoundSample {
                data: vec![].into(),
                ticks: 1024,
            }],
        });
        let begins = (n % 20 == 0 && n < 40).then_some(Recorded::Begins);
        let picture = Some(Recorded::Picture(unit));
        [begins, picture, run.map(Recorded::Sound)]
    });
    let made = make_recorded(recorded.flatten()).unwrap();
    assert_eq!(made.made.duration_us, 2_500_000);
    let wanted = |n: u64| n * 5 * 4500 + 900;
    let begins: Vec<u64> = made.sound.iter().map(|(from, _)| *from).collect();
    assert_eq!(begins, (0..10).map(wanted).collect::<Vec<_>>());
    // Each after its own picture, and in the fragment right behind it.
    for (from, before) in made.sound {
        let picture = (from / 4500) as usize;
        assert!(
            (picture + 1..=picture + 40).contains(&before),
            "{picture} {before}"
        );
    }
}

#[test]
fn pictures_coded_out_of_order_come_back_in_order() {
    for codec in [Codec::H264, Codec::H265] {
        let mut stream = encode(Spec {
            codec,
            width: 1280,
            height: 720,
            reorder: true,
            ..SPEC
        });
        assert!(!stream.numbers.is_sorted(), "the encoder reordered nothing");
        for (unit, number) in stream.units.iter_mut().zip(&stream.numbers) {
            unit.wall_us = 1_700_000_000_000_000 + i64::from(*number) * 50_000;
        }
        let made = make(&stream.units).unwrap();
        assert!(made.fragments.concat().iter().all(|p| p.ticks == 4500));
        same_pictures(&made, 0..50);
    }
}

#[test]
fn a_refused_picture_is_left_out_until_the_next_key() {
    let mut units = encode(SPEC).units;
    // The encoder may add key pictures of its own.
    for (n, unit) in units.iter_mut().enumerate() {
        unit.key &= n % 20 == 0;
    }
    let short = units[30].data.len() / 2;
    units[30].data = units[30].data.slice(..short);
    let made = make(&units).unwrap();
    assert_eq!((made.made.pictures, made.made.refused), (40, 10));
    assert_eq!(made.made.duration_us, 2_500_000);
    let pictures = made.fragments.concat();
    // The one before is shown until the next key.
    assert_eq!(pictures[29].ticks, 11 * 4500);
    same_pictures(&made, (0..30).chain(40..50));
    // With nearly everything gone there is no point in it.
    units.truncate(10);
    units[1].data = units[1].data.slice(..1);
    let few = make(&units).map(|made| made.made);
    assert!(matches!(few, Err(PlayableFault::Failed(_))), "{few:?}");
}

#[test]
fn it_stops_at_the_next_picture_and_takes_no_other_size() {
    let small = Spec {
        width: 640,
        height: 360,
        ..SPEC
    };
    let units = encode(small).units;
    let (asked, read) = (Cell::new(0), Cell::new(0));
    let stopped = make_playable(
        &mut units.iter().map(|u| {
            read.set(read.get() + 1);
            Ok(Recorded::Picture(u.clone()))
        }),
        &LIMITS,
        &|| asked.replace(asked.get() + 1) == 7,
        &mut |_| Ok(()),
    );
    assert!(matches!(stopped, Err(PlayableFault::Stopped)));
    assert_eq!(read.get(), 8);

    let other = encode(Spec {
        height: 480,
        ..small
    })
    .units;
    let changed = make(&[units, other].concat()).map(|_| ());
    assert!(matches!(changed, Err(PlayableFault::Failed(_))));
}

/// A grey picture in full or video range.
fn grey(level: u8, full: bool) -> PixelBuffer {
    let format = match full {
        true => cv::PixelFormat::_420F,
        false => cv::PixelFormat::_420V,
    };
    let attrs = cf::Dictionary::with_keys_values(
        &[cv::pixel_buffer::keys::io_surf_props()],
        &[cf::Dictionary::new().as_ref()],
    );
    let mut buf = cv::PixelBuf::new(1280, 720, format, attrs.as_deref()).unwrap();
    // SAFETY: the buffer is locked for writing while it is filled; each slice covers exactly the bytes of a plane CoreVideo has
    // mapped, and nothing else holds the buffer yet.
    unsafe {
        let flags = cv::pixel_buffer::LockFlags::DEFAULT;
        assert_eq!(buf.lock_base_addr(flags).0, 0);
        for plane in 0..2 {
            let long = buf.plane_bytes_per_row(plane) * buf.plane_height(plane);
            let base = buf.plane_base_address(plane).cast_mut();
            std::slice::from_raw_parts_mut(base, long).fill(if plane == 0 { level } else { 128 });
        }
        assert_eq!(buf.unlock_lock_base_addr(flags).0, 0);
    }
    PixelBuffer::for_test(buf)
}

#[test]
fn colours_are_meant_as_in_the_recording() {
    for matrix in [None, Some(false), Some(true)] {
        for full in [false, true] {
            let look = Look::for_test(matrix, full);
            let mut encoder = Encoder::new((1280, 720), 4_000_000, 20, &look).unwrap();
            for n in 0..10 {
                let (tick, picture) = (n * 4500, grey(200, full));
                encoder.encode(&picture, tick, tick + 4500, n == 0).unwrap();
            }
            encoder.finish().unwrap();
            let parameters = Arc::new(encoder.parameters().unwrap().0);
            let units: Vec<_> = std::iter::from_fn(|| encoder.next().unwrap())
                .map(|p| AccessUnit {
                    data: p.data.into(),
                    parameters: Arc::clone(&parameters),
                    key: p.key,
                    wall_us: p.tick * 100 / 9,
                    arrival_us: 0,
                    camera_tick: p.tick,
                    sequence: 0,
                    nominal_ticks: 4500,
                })
                .collect();
            let made = make(&units).unwrap();
            let record = stream::stream_config(&made.parameters).unwrap().record;
            assert_eq!(Look::of(&made.parameters, record), look);
            let colr = made
                .parameters
                .sample_entry
                .windows(4)
                .any(|w| w == b"colr");
            assert_eq!(colr, matrix.is_some());
            // Read in video range: 200 of 255 is 188 there.
            let wanted: u8 = if full { 188 } else { 200 };
            let found = blocks(&made.parameters, &made.fragments.concat());
            let near = found.iter().flatten().all(|v| v.abs_diff(wanted) <= 2);
            assert!(near, "{matrix:?} {full}: {:?}", found[0]);
        }
    }
}
