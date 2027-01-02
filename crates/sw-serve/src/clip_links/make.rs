//! Reads a stretch of a recording and locks what is sent of it: the version every browser plays, and the recording as the
//! camera made it. Everything is locked as it is made, so nothing that can be watched is ever written anywhere, and it lies
//! beside the footage, where a large clip has room. All of it blocks, on a thread of its own.
use super::lock::{File, Lock, Locker, Sizes};
use crate::{PLAYABLE_BITS, PLAYABLE_LONG, PLAYABLE_SHORT, PlayableError, PlayableMaker};
use serde_json::json;
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use sw_control::Error;
use sw_media::{Codec, Parameters, Recorded, SoundTrack, StreamKey};
use sw_store::{ArchiveReader, ExportLimits, ExportStream, SoundFit};
use tokio_util::sync::CancellationToken;

/// What has to stay free on the drive beside a clip: footage comes first.
const SPARE: u64 = 1 << 30;

/// About how many bytes the version for every browser takes, as it is made for this many a second.
pub(super) fn play_bytes(length_us: u64) -> u64 {
    length_us.saturating_mul(u64::from(PLAYABLE_BITS)) / 8_000_000
}

/// Why a clip wasn't made.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Cancelled,
    /// The recording was deleted, or its drive taken away.
    Gone,
    NoSpace,
    /// Something else, for the log.
    Failed(String),
}

/// What is waiting to be sent.
pub(super) struct Made {
    pub key: String,
    pub files: Vec<(File, u64)>,
    pub start_us: i64,
    pub end_us: i64,
    pub plays_everywhere: bool,
    /// Whether any sound was recorded there, and is in it.
    pub sound: bool,
}

/// What a clip is made from.
pub(super) struct Order {
    /// The names of its files begin with this.
    pub id: String,
    pub start_us: i64,
    pub end_us: i64,
    pub camera: String,
    pub zone: String,
}

/// The name of a clip's file beside the footage.
pub(super) fn file_name(id: &str, file: File) -> String {
    format!("{id}.{}", file.name())
}

/// The recording, from the first location that has its beginning, as an export finds it, with its sound when `sound` says so.
/// Time without one is left out.
pub(super) fn find<T>(
    readers: impl IntoIterator<Item = (T, ArchiveReader)>,
    stream: &StreamKey,
    (start_us, end_us): (i64, i64),
    limits: ExportLimits,
    sound: bool,
) -> Result<Result<(T, ArchiveReader, ExportStream), i64>, Error> {
    let mut unreadable = false;
    for (place, reader) in readers {
        let found = reader
            .bind(stream, start_us, end_us)
            .and_then(|range| range.export_skipping_gaps(limits))
            .and_then(|export| match sound {
                true => export.with_sound(limits, SoundFit::Whole),
                false => Ok(export),
            });
        match found {
            Ok(export) => return Ok(Ok((place, reader, export))),
            Err(sw_store::Error::RangeGap) => {}
            Err(sw_store::Error::LimitExceeded) => return Err(Error::Rule("too_large")),
            Err(sw_store::Error::Pruned) => return Err(Error::Rule("expired")),
            Err(sw_store::Error::FormatChange { at_us }) => return Ok(Err(at_us)),
            Err(error) => {
                eprintln!("a clip skips a storage location that cannot be read: {error}");
                unreadable = true;
            }
        }
    }
    Err(match unreadable {
        true => Error::Unavailable,
        false => Error::Rule("range_gap"),
    })
}

/// The decoder's own record in a sample entry: what follows the box's name.
fn record<'a>(entry: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let at = entry.windows(4).position(|w| w == name)?;
    entry.get(at + 4..)
}

/// Whether browsers play the recording as it is: H.264 of one of the ordinary profiles, no larger than what is made
/// otherwise. One picture in each fragment, as the recorder writes it, is fine with them.
pub(super) fn plays_as_it_is(p: &Parameters) -> bool {
    let (long, short) = (p.width.max(p.height), p.width.min(p.height));
    let ordinary = |avc: &[u8]| matches!(avc.get(1), Some(66 | 77 | 100));
    p.codec == Codec::H264
        && long <= PLAYABLE_LONG
        && short <= PLAYABLE_SHORT
        && record(&p.sample_entry, b"avcC").is_some_and(ordinary)
}

/// What browsers are asked about a file with these pictures and this sound: `avc1.640028,mp4a.40.2`.
fn with_sound(pictures: &str, sound: Option<&SoundTrack>) -> String {
    match sound {
        Some(track) => format!("{pictures},{}", track.codec),
        None => pictures.to_owned(),
    }
}

/// The codec as browsers ask for it: `avc1.640028`, `hvc1.1.6.L153.B0`.
fn codec(p: &Parameters) -> Option<String> {
    match p.codec {
        Codec::H264 => {
            let avc = record(&p.sample_entry, b"avcC")?.get(1..4)?;
            Some(format!("avc1.{:02X}{:02X}{:02X}", avc[0], avc[1], avc[2]))
        }
        Codec::H265 => {
            let hevc = record(&p.sample_entry, b"hvcC")?.get(..13)?;
            let space = ["", "A", "B", "C"][usize::from(hevc[1] >> 6)];
            let tier = if hevc[1] & 0x20 == 0 { 'L' } else { 'H' };
            let compatible = u32::from_be_bytes(hevc[2..6].try_into().ok()?).reverse_bits();
            let limits = &hevc[6..12];
            let used = limits.iter().rposition(|b| *b != 0).map_or(1, |at| at + 1);
            let limits: String = limits[..used].iter().map(|b| format!(".{b:X}")).collect();
            let (profile, level) = (hevc[1] & 31, hevc[12]);
            Some(format!(
                "hvc1.{space}{profile}.{compatible:X}.{tier}{level}{limits}"
            ))
        }
    }
}

fn stopped(error: io::Error, cancel: &CancellationToken) -> Stop {
    match error.kind() {
        _ if cancel.is_cancelled() => Stop::Cancelled,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Stop::NoSpace,
        _ => Stop::Failed(error.to_string()),
    }
}

/// What is in the recording, one picture or fragment of sound after another, each written to the locked original, if there is
/// one, as it goes by.
struct Parts<'a, W: Write> {
    export: &'a mut ExportStream,
    parameters: &'a Arc<Parameters>,
    original: Option<Locker<W>>,
    cancel: &'a CancellationToken,
    /// What was in the last fragment and is still to be given out.
    ready: VecDeque<Recorded>,
    /// How many were read, for whoever waits for a drive that no longer answers.
    read: &'a AtomicU64,
    /// Why it ended early.
    stop: Option<Stop>,
}

impl<W: Write> Parts<'_, W> {
    fn step(&mut self) -> Result<Option<Recorded>, Stop> {
        loop {
            if let Some(ready) = self.ready.pop_front() {
                return Ok(Some(ready));
            }
            if self.cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let next = self.export.next_part(self.parameters);
            self.read.fetch_add(1, Ordering::Relaxed);
            let Some((fragment, part)) = next.map_err(|error| match error {
                sw_store::Error::Pruned => Stop::Gone,
                error => Stop::Failed(format!("reading the recording: {error}")),
            })?
            else {
                return Ok(None);
            };
            if let Some(original) = &mut self.original {
                original
                    .write_all(&fragment)
                    .map_err(|e| stopped(e, self.cancel))?;
            }
            self.ready.extend(part.recorded());
        }
    }
}

impl<W: Write> Iterator for Parts<'_, W> {
    type Item = io::Result<Recorded>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.stop.is_some() {
            return None;
        }
        self.step()
            .map_err(|stop| {
                self.stop = Some(stop);
                io::Error::other("the recording ended early")
            })
            .transpose()
    }
}

/// Makes the files of a clip and locks them under a new key. Nothing is left behind when it fails.
pub(super) fn make(
    order: &Order,
    reader: &ArchiveReader,
    export: ExportStream,
    maker: Option<&dyn PlayableMaker>,
    cancel: &CancellationToken,
    read: &AtomicU64,
) -> Result<Made, Stop> {
    let made = lock_all(order, reader, export, maker, cancel, read);
    if made.is_err() {
        clear(reader, &order.id);
    }
    made
}

/// Deletes what there is of a clip. False when that couldn't be done, as on a drive that is away.
pub(super) fn clear(reader: &ArchiveReader, id: &str) -> bool {
    let files = [File::About, File::Play, File::Original];
    let gone = files.map(|file| reader.remove_beside(&file_name(id, file)).is_ok());
    gone == [true; 3]
}

fn lock_all(
    order: &Order,
    reader: &ArchiveReader,
    mut export: ExportStream,
    maker: Option<&dyn PlayableMaker>,
    cancel: &CancellationToken,
    read: &AtomicU64,
) -> Result<Made, Stop> {
    let io = |error| stopped(error, cancel);
    let (init, parameters) = export
        .begin()
        .map_err(|error| Stop::Failed(format!("reading the recording: {error}")))?
        .ok_or_else(|| Stop::Failed("the recording has no beginning".into()))?;
    let sound = export.sound().cloned();
    let as_it_is = plays_as_it_is(&parameters);
    let maker = maker.filter(|maker| !as_it_is && maker.available());

    // The encoder may take a little more than it was told to.
    let made_bytes = play_bytes(order.end_us.abs_diff(order.start_us)) * 5 / 4;
    let made_bytes = made_bytes + export.sound_bytes();
    let needed = export.content_length + maker.map_or(0, |_| made_bytes);
    if reader.free_bytes().map_err(io)? < needed + SPARE {
        return Err(Stop::NoSpace);
    }

    let mut lock = Lock::new().map_err(io)?;
    let new = |file| reader.create_beside(&file_name(&order.id, file));
    let (start_us, end_us) = (export.start_us, export.end_us);
    let mut original = lock
        .file(File::Original, new(File::Original).map_err(io)?)
        .map_err(io)?;
    original.write_all(&init).map_err(io)?;
    let mut recording = Parts {
        export: &mut export,
        parameters: &parameters,
        original: Some(original),
        cancel,
        ready: VecDeque::new(),
        read,
        stop: None,
    };

    let mut play = None;
    if let Some(maker) = maker {
        let mut out = lock
            .file(File::Play, new(File::Play).map_err(io)?)
            .map_err(io)?;
        match maker.make(&mut recording, sound.as_ref(), &mut out, cancel) {
            Ok(playable) => {
                let (sizes, _) = out.finish().map_err(io)?;
                play = Some((playable, sizes));
            }
            Err(_) if cancel.is_cancelled() => return Err(Stop::Cancelled),
            Err(PlayableError::Cancelled) => return Err(Stop::Cancelled),
            Err(PlayableError::Io(error)) => {
                return Err(recording.stop.take().unwrap_or_else(|| io(error)));
            }
            // The recording alone is worth sending too.
            Err(error) => {
                if let Some(stop) = recording.stop.take() {
                    return Err(stop);
                }
                eprintln!("a clip has no version for every browser: {error}");
                drop(out);
                let _ = reader.remove_beside(&file_name(&order.id, File::Play));
            }
        }
    }
    // What the maker left, which is all of it without one.
    for part in recording.by_ref() {
        drop(part);
    }
    if let Some(stop) = recording.stop.take() {
        return Err(stop);
    }
    let original = recording.original.take();
    let original = original.ok_or_else(|| Stop::Failed("the original is missing".into()))?;
    let (sizes, _) = original.finish().map_err(io)?;
    let duration_us = export.played_us();

    let pictures = codec(&parameters).ok_or_else(|| Stop::Failed("an unknown format".into()))?;
    let recorded = json!({
        "bytes": sizes.plain,
        "codec": with_sound(&pictures, sound.as_ref()),
        "width": parameters.width,
        "height": parameters.height,
        "duration_us": duration_us,
    });
    let made = play.as_ref().map(|(playable, sizes): &(_, Sizes)| {
        json!({
            "bytes": sizes.plain,
            "codec": with_sound(&playable.codec, sound.as_ref()),
            "width": playable.width,
            "height": playable.height,
            "duration_us": playable.duration_us,
        })
    });
    let about = json!({
        "v": 1,
        "camera": order.camera,
        "start_us": start_us,
        "end_us": end_us,
        "zone": order.zone,
        "play": made,
        "original": recorded,
    });
    let mut out = lock
        .file(File::About, new(File::About).map_err(io)?)
        .map_err(io)?;
    out.write_all(about.to_string().as_bytes()).map_err(io)?;
    let (about, _) = out.finish().map_err(io)?;

    let mut files = vec![(File::About, about.locked)];
    files.extend(play.map(|(_, sizes)| (File::Play, sizes.locked)));
    files.push((File::Original, sizes.locked));
    Ok(Made {
        key: lock.into_text(),
        plays_everywhere: as_it_is || files.len() > 2,
        files,
        start_us,
        end_us,
        sound: sound.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameters(codec: Codec, width: u16, height: u16, record: &[u8]) -> Parameters {
        let name: &[u8] = match codec {
            Codec::H264 => b"avcC",
            Codec::H265 => b"hvcC",
        };
        Parameters {
            codec,
            sample_entry: [b"....", name, record].concat().into(),
            width,
            height,
        }
    }

    #[test]
    fn a_recording_plays_as_it_is_when_it_is_ordinary_h264_and_small_enough() {
        let high = [1, 100, 0, 40, 255];
        let plays = |w, h, record: &[u8]| plays_as_it_is(&parameters(Codec::H264, w, h, record));
        assert!(plays(1920, 1080, &high));
        assert!(plays(1080, 1920, &high));
        assert!(!plays(2560, 1440, &high));
        assert!(!plays(1440, 1440, &high));
        // Ten bits for each colour.
        assert!(!plays(1280, 720, &[1, 110, 0, 40, 255]));
        assert!(!plays_as_it_is(&parameters(
            Codec::H265,
            640,
            360,
            &[0; 13]
        )));
    }

    #[test]
    fn codecs_are_named_as_browsers_ask_for_them() {
        let avc = parameters(Codec::H264, 1920, 1080, &[1, 0x64, 0, 0x28]);
        assert_eq!(codec(&avc).unwrap(), "avc1.640028");
        let hevc = [1, 1, 0x60, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 153];
        let hevc = parameters(Codec::H265, 3840, 2160, &hevc);
        assert_eq!(codec(&hevc).unwrap(), "hvc1.1.6.L153.B0");
        let high = [1, 0x22, 0x20, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 120];
        let high = parameters(Codec::H265, 1920, 1080, &high);
        assert_eq!(codec(&high).unwrap(), "hvc1.2.4.H120.90");
        assert!(codec(&parameters(Codec::H265, 1920, 1080, &[1, 1])).is_none());
    }
}
