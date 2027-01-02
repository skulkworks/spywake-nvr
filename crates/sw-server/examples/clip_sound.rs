//! Files with sound, made the way the server makes them, to see whether players keep the sound with its picture:
//!
//!   python3 -I crates/sw-server/tests/clip_sound/make.py IN
//!   cargo run -p sw-server --example clip_sound -- IN OUT
//!   node crates/sw-server/tests/clip_sound/play.mjs OUT
//!
//! The pictures go through the product's own archive, and the sound beside them stands in for a recorder. For each kind of
//! sound OUT gets an export of all of it, one with three seconds of pictures missing, one with sound missing in the middle,
//! one whose sound begins late, an online copy's parts joined again, all of them and without the middle one, and on a Mac the
//! first two made over for every browser. The parts are in OUT/parts, for the page that joins them with no server.

#[cfg(target_os = "macos")]
#[path = "../src/giving_way.rs"]
mod giving_way;
#[path = "../src/playable.rs"]
mod playable;

use anyhow::{Context, Result};
use std::{fs, path::Path, sync::Arc};
use sw_media::{
    AccessUnit, Codec, Parameters, SoundCodec, SoundFormat, SoundUnit, StreamKey, StreamKind,
    UnitSink,
};
use sw_store::{Archive, ArchiveReader, ExportLimits, ExportStream, SoundFit, SoundPart};

const BASE: i64 = 1_798_000_000_000_000;
const S: i64 = 1_000_000;
const LIMITS: ExportLimits = ExportLimits {
    duration_us: 3_600_000_000,
    bytes: 1 << 32,
    gaps: 16,
};

/// When it begins, how long it lasts, whether it is a key picture, and its bytes.
type Block = (i64, i64, bool, Vec<u8>);

fn read(path: &Path) -> Result<(Vec<u8>, Vec<Block>)> {
    let data = fs::read(path).with_context(|| path.display().to_string())?;
    let mut rest = &data[..];
    let mut take = |n: usize| {
        let (part, after) = rest.split_at_checked(n)?;
        rest = after;
        Some(part)
    };
    let head = take(4).context("no head")?;
    let head = take(u32::from_be_bytes(head.try_into()?) as usize).context("no head")?;
    let mut blocks = vec![];
    while let Some(begins) = take(8) {
        let mut number = || Some(i64::from_be_bytes(take(8)?.try_into().ok()?));
        let long = number().context("cut short")?;
        let key = take(1).context("cut short")?[0] == 1;
        let size = u32::from_be_bytes(take(4).context("cut short")?.try_into()?);
        let data = take(size as usize).context("cut short")?;
        blocks.push((
            i64::from_be_bytes(begins.try_into()?),
            long,
            key,
            data.to_vec(),
        ));
    }
    Ok((head.to_vec(), blocks))
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [from, to] = args.as_slice() else {
        anyhow::bail!("clip_sound IN OUT");
    };
    let (from, to) = (Path::new(from), Path::new(to));
    fs::create_dir_all(to)?;
    let (entry, pictures) = read(&from.join("pictures"))?;
    let parameters = Arc::new(Parameters {
        codec: Codec::H264,
        width: 1280,
        height: 720,
        sample_entry: entry.into(),
    });
    let work = tempfile::tempdir()?;
    let mut archive = Archive::open(sw_store::Config {
        root: work.path().into(),
        volume: Some(sw_store::initialize(work.path())?),
        index: work.path().join("index.db"),
        quota_bytes: None,
        segment_seconds: 5,
        retention: Default::default(),
        removing: Default::default(),
    })?;
    for (name, gap) in [("whole", 0..0), ("gap", 4 * S..7 * S)] {
        let key = StreamKey::new(name, StreamKind::Main)?;
        let writer = archive.writer(&key, false)?;
        for (n, (at, long, key, data)) in pictures.iter().enumerate() {
            if gap.contains(at) {
                continue;
            }
            if *at == gap.end && *at > 0 {
                writer.discontinuity()?;
            }
            writer.push(AccessUnit {
                data: data.clone().into(),
                parameters: parameters.clone(),
                key: *key,
                wall_us: BASE + at,
                arrival_us: BASE + at,
                camera_tick: at * 9 / 100,
                sequence: n as u64,
                nominal_ticks: (long * 9 / 100) as u32,
            })?;
        }
        drop(writer);
        archive.close_writer(&key)?;
    }
    for (kind, codec, rate) in [
        ("aac", SoundCodec::Aac, 16_000),
        ("aac8", SoundCodec::Aac, 8_000),
        ("opus", SoundCodec::Opus, 48_000),
        ("ulaw", SoundCodec::Ulaw, 8_000),
        ("alaw", SoundCodec::Alaw, 8_000),
    ] {
        let (config, blocks) = read(&from.join(format!("{kind}.sound")))?;
        let format = Arc::new(SoundFormat {
            codec,
            rate,
            channels: 1,
            config: config.into(),
        });
        let unit = |(n, (at, long, _, data)): (usize, Block)| SoundUnit {
            data: data.into(),
            format: format.clone(),
            wall_us: BASE + at,
            duration_us: long as u32,
            sequence: n as u64,
        };
        let units: Vec<SoundUnit> = blocks.into_iter().enumerate().map(unit).collect();
        let reader = archive.reader();
        // What is there of it goes by the moments given in milliseconds.
        let hears = |name: &str, missing: std::ops::Range<i64>| {
            let there = |u: &&SoundUnit| !missing.contains(&((u.wall_us - BASE) / 1000));
            let units = units.iter().filter(there).cloned().collect();
            let key = StreamKey::new(name, StreamKind::Main)?;
            sw_store::fake_sound(work.path(), &key, units, vec![]);
            anyhow::Ok(key)
        };
        let out = |name: &str| to.join(format!("{kind}-{name}.mp4"));
        for name in ["whole", "gap"] {
            let key = hears(name, 0..0)?;
            fs::write(out(name), whole(export(&reader, &key, 0, 12 * S)?)?)?;
            make_over(
                export(&reader, &key, 0, 12 * S)?,
                &out(&format!("{name}-play")),
            )?;
        }
        // The second sends again what the first has from its last whole picture on, as it does while an event goes on.
        let key = hears("whole", 0..0)?;
        let parts = [(0, 3_430_000), (3_430_000, 6 * S), (6 * S, 12 * S)];
        let parts = parts.map(|(from, to)| part(&reader, &key, from, to));
        let [first, second, third] = parts;
        let parts = [first?, second?, third?];
        fs::create_dir_all(to.join("parts"))?;
        for (n, part) in parts.iter().enumerate() {
            fs::write(to.join(format!("parts/{kind}-{n}.mp4")), part)?;
        }
        let [first, second, third] = parts;
        let missing = [first.clone(), third.clone()];
        for (name, parts) in [
            ("missing", &missing[..]),
            ("joined", &[first, second, third]),
        ] {
            let videos = sw_backup::mp4::join(parts)?;
            anyhow::ensure!(videos.len() == 1, "more than one video");
            fs::write(out(name), &videos[0])?;
        }
        let key = hears("whole", 3200..4900)?;
        fs::write(out("broken"), whole(export(&reader, &key, 0, 12 * S)?)?)?;
        let key = hears("whole", 0..1400)?;
        fs::write(out("late"), whole(export(&reader, &key, 0, 12 * S)?)?)?;
    }
    archive.shutdown()?;
    Ok(())
}

fn export(reader: &ArchiveReader, key: &StreamKey, from: i64, to: i64) -> Result<ExportStream> {
    let range = reader.bind(key, BASE + from, BASE + to)?;
    Ok(range
        .export_skipping_gaps(LIMITS)?
        .with_sound(LIMITS, SoundFit::Whole)?)
}

/// A part of an online copy, as the server sends it.
fn part(reader: &ArchiveReader, key: &StreamKey, from: i64, to: i64) -> Result<Vec<u8>> {
    let range = reader.bind(key, BASE + from, BASE + to)?;
    let export = range.export_skipping_gaps(LIMITS)?;
    let begins = export.start_us;
    let fit = SoundPart {
        zero_us: BASE,
        from_us: begins.min(BASE + from),
        until_us: BASE + to,
    };
    let mut part = whole(export.with_sound(LIMITS, SoundFit::Part(fit))?)?;
    sw_backup::mp4::shift(&mut part, begins - BASE)?;
    Ok(part)
}

fn whole(mut export: ExportStream) -> Result<Vec<u8>> {
    let (size, mut file) = (export.content_length, vec![]);
    while let Some(chunk) = export.next_chunk()? {
        file.extend_from_slice(&chunk);
    }
    anyhow::ensure!(file.len() as u64 == size, "another size than promised");
    Ok(file)
}

/// The version for every browser, where this computer makes one.
fn make_over(mut export: ExportStream, out: &Path) -> Result<()> {
    let maker = playable::maker();
    if !maker.available() {
        return Ok(());
    }
    let (_, parameters) = export.begin()?.context("no beginning")?;
    let sound = export.sound().cloned();
    let parts = std::iter::from_fn(|| export.next_part(&parameters).transpose());
    let mut recording = parts.flat_map(|part| match part {
        Ok((_, part)) => part.recorded().map(Ok).collect::<Vec<_>>(),
        Err(error) => vec![Err(std::io::Error::other(error))],
    });
    let mut file = vec![];
    maker.make(
        &mut recording,
        sound.as_ref(),
        &mut file,
        &Default::default(),
    )?;
    Ok(fs::write(out, file)?)
}
