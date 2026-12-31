use std::{env, error::Error, fs, io, path::Path};
use sw_wire::{
    BoxSample, Codec, Payload, Picture, Record, Sound, SoundBlock, SoundCodec, Track, TrackOp,
};

const PTS: i64 = 1_800_000_000_000_000;
const OLD: [u8; 16] = 0x0000000000004000800000000000000e_u128.to_be_bytes();
const NEW: [u8; 16] = 0x0000000000004000800000000000000f_u128.to_be_bytes();

fn main() -> Result<(), Box<dyn Error>> {
    let check = match env::args().nth(1).as_deref() {
        None => false,
        Some("--check") => true,
        Some(_) => return Err(io::Error::other("expected --check or no argument").into()),
    };
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/tests/vectors");
    if !check {
        fs::create_dir_all(&directory)?;
    }
    let picture = Picture {
        sequence: 123,
        pts_us: PTS,
        dts_us: PTS,
        arrival_us: PTS + 20_000,
        capture_us: Some(PTS - 2_000),
        age_us: 25_600_000,
        key: true,
        reset: true,
        still: true,
        live_edge: false,
        codec: Codec::Avc,
        width: 1920,
        height: 1080,
        config: [1, 100, 0, 31, 255, 225, 0, 1, 170, 1, 0, 1, 187][..].into(),
        data: [0, 0, 0, 2, 0x65, 0xaa][..].into(),
    };
    let delta = Picture {
        sequence: 65_798,
        pts_us: PTS + 100_200,
        dts_us: PTS + 90_100,
        arrival_us: PTS + 123_456,
        capture_us: Some(PTS + 98_765),
        age_us: 9453,
        key: false,
        reset: false,
        still: false,
        live_edge: true,
        config: Default::default(),
        data: [0, 0, 0, 2, 0x65, 0xde][..].into(),
        ..picture.clone()
    };
    let hevc = Picture {
        key: true,
        reset: true,
        live_edge: false,
        capture_us: None,
        codec: Codec::Hevc,
        config: [1, 0xab][..].into(),
        ..delta.clone()
    };
    let box_sample = BoxSample {
        class: 1,
        confidence: 60_000,
        x: 12_000,
        y: 13_000,
        width: 2000,
        height: 3000,
    };
    let track = |id, op| Track { id, op };
    let tracks = |entries| Payload::Tracks {
        sample_us: PTS,
        entries,
    };
    // The first block of a stream in AAC-LC, 16 kHz, one channel, and a later one in G.711.
    let aac = SoundBlock {
        sequence: 7,
        pts_us: PTS + 64_000,
        duration_us: 64_000,
        reset: true,
        codec: SoundCodec::Aac,
        channels: 1,
        rate: 16_000,
        config: [0x14, 0x08][..].into(),
        data: [0x01, 0x40, 0x20, 0x07][..].into(),
    };
    let ulaw = SoundBlock {
        sequence: 8,
        pts_us: PTS + 128_000,
        duration_us: 500,
        reset: false,
        codec: SoundCodec::Ulaw,
        rate: 8_000,
        config: Default::default(),
        data: [0xff, 0x7f, 0x80, 0x00][..].into(),
        ..aac.clone()
    };
    let vectors = [
        (
            "timing",
            1,
            7,
            Payload::Timing {
                detector_period_us: 100_000,
                analysis_delay_us: 120_000,
            },
        ),
        ("picture", 1, 7, Payload::Picture(picture)),
        ("delta-live", 513, 66_563, Payload::Picture(delta)),
        (
            "key-only",
            513,
            66_563,
            Payload::Picture(Picture {
                reset: false,
                codec: Codec::Avc,
                ..hevc.clone()
            }),
        ),
        ("reset-hevc", 513, 66_563, Payload::Picture(hevc)),
        (
            "tracks",
            1,
            7,
            tracks(vec![
                track(OLD, TrackOp::Measured(box_sample.clone())),
                track(OLD, TrackOp::Handover(NEW)),
                track(
                    NEW,
                    TrackOp::Predicted(BoxSample {
                        confidence: 50_000,
                        x: 12_500,
                        ..box_sample
                    }),
                ),
                track(NEW, TrackOp::End),
            ]),
        ),
        (
            "tentative",
            4,
            9,
            tracks(vec![track(
                OLD,
                TrackOp::Tentative(BoxSample {
                    class: 2,
                    confidence: 42_000,
                    x: 5000,
                    y: 7000,
                    width: 9000,
                    height: 11_000,
                }),
            )]),
        ),
        ("sound-aac", 3, 5, Payload::Sound(Sound::Block(aac))),
        ("sound-ulaw", 3, 5, Payload::Sound(Sound::Block(ulaw))),
        (
            "sound-end",
            3,
            5,
            Payload::Sound(Sound::End {
                sequence: 9,
                pts_us: PTS + 192_000,
            }),
        ),
    ];
    for (name, lane, epoch, payload) in vectors {
        let file = directory.join(format!("{name}.bin"));
        let record = Record {
            lane,
            epoch,
            payload,
        }
        .encode()?;
        if check {
            if fs::read(&file)? != record {
                return Err(io::Error::other(format!("stale wire vector {name}")).into());
            }
        } else {
            fs::write(file, record)?;
        }
    }
    Ok(())
}
