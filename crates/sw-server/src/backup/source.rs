//! An event read from this server for its copy: its video out of the archive as it was recorded, its pictures and its data.
use super::worker::Watched;
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use sw_analysis_store::{IncidentRecord, StoreError, StoreReader, StoredImage};
use sw_api::Setting;
use sw_backup::{
    Copy, Fault, Files, Prepared, Ready, Source, folder::DETAILS, names, queue::Event,
};
use sw_control::{Authorized, ResourceKind};
use sw_media::{StreamKey, StreamKind};
use sw_store::{ArchiveReader, ExportLimits, ExportStream, SoundFit};
use uuid::Uuid;

/// Far beyond any event: the archive only refuses what can't be one.
pub const LIMITS: ExportLimits = ExportLimits {
    duration_us: 24 * 3600 * 1_000_000,
    bytes: 64 << 30,
    gaps: 10_000,
};
/// The most times a camera's format may change in one event: each change begins another file.
const FORMATS: usize = 32;
/// The most stored positions of a track that go into the data.
const SAMPLES: usize = 100_000;

/// An event's time isn't cut at pictures: this much of it may lie before the first and after the last.
pub const EDGES_US: i64 = 2_000_000;

/// What the configuration says of a camera.
pub struct Camera {
    pub name: String,
    /// What its footage is stored under.
    pub archive: String,
    /// How long its main stream is kept, when by age.
    max_age_us: Option<i64>,
    /// Whether its sound is recorded, as it is set now.
    pub records_sound: bool,
}

/// What a copy needs of the configuration.
pub struct Home {
    /// The event store and the pictures' folder.
    pub store: std::path::PathBuf,
    /// See `store`.
    pub images: std::path::PathBuf,
    zone: TimeZone,
    cameras: BTreeMap<String, Camera>,
    zones: BTreeMap<String, String>,
    /// The IDs of every recordings disk in the settings, whether it is there or not.
    footage: Vec<String>,
    /// Whether copies have the recorded sound.
    pub sound: bool,
}

impl Home {
    pub fn read(data: &Path, zone: &TimeZone, a: &mut Authorized<'_>) -> sw_control::Result<Home> {
        let mut cameras = BTreeMap::new();
        for (id, archive) in a.footage_cameras()? {
            let entry = a.resource(ResourceKind::Catalog, &id)?.value;
            let name = entry["name"].as_str().unwrap_or_default().to_owned();
            let mut max_age_us = None;
            for v in a.effective(&id)?.values.main {
                if let Ok(Setting::MaxAgeUs(age)) =
                    serde_json::from_value(serde_json::to_value(v.setting)?)
                {
                    max_age_us = i64::try_from(u64::from(age)).ok().filter(|age| *age > 0);
                }
            }
            cameras.insert(
                id.as_str().to_owned(),
                Camera {
                    name,
                    archive,
                    max_age_us,
                    records_sound: entry["sound"] == "recorded",
                },
            );
        }
        let zones = a
            .resources(ResourceKind::Zone, 200, None)?
            .items
            .iter()
            .filter_map(|z| {
                Some((
                    z["id"].as_str()?.into(),
                    z["value"]["name"].as_str()?.into(),
                ))
            })
            .collect();
        let footage = a
            .resources(ResourceKind::Storage, 200, None)?
            .items
            .iter()
            .filter(|s| s["value"]["purpose"] == "footage")
            .filter_map(|s| Some(s["id"].as_str()?.to_owned()))
            .collect();
        Ok(Home {
            store: crate::analysis_config::store_paths(data).0,
            images: crate::analysis_config::images(data, a)?.root.dir,
            zone: zone.clone(),
            cameras,
            zones,
            footage,
            sound: a.backup_settings()?.value.sound,
        })
    }

    /// A server with one camera, `gate`, for tests.
    #[cfg(test)]
    pub fn of_gate(store: &Path, images: &Path) -> Home {
        let gate = Camera {
            name: "Gate".into(),
            archive: "gate".into(),
            max_age_us: None,
            records_sound: true,
        };
        Home {
            store: store.into(),
            images: images.into(),
            zone: TimeZone::UTC,
            cameras: BTreeMap::from([("gate".into(), gate)]),
            zones: BTreeMap::new(),
            footage: vec![],
            sound: true,
        }
    }

    /// Whether the camera is still on this server.
    pub fn has(&self, camera: &str) -> bool {
        self.cameras.contains_key(camera)
    }

    /// The camera, while it is on this server.
    pub fn camera(&self, id: &str) -> Option<&Camera> {
        self.cameras.get(id)
    }

    /// Every camera on this server, by its ID.
    pub fn cameras(&self) -> impl Iterator<Item = (&String, &Camera)> {
        self.cameras.iter()
    }

    /// What an event's folder in a bucket is called.
    pub fn online(&self, record: &IncidentRecord, id: &str) -> String {
        names::online(record.row.activity_start_us, &self.zone, id)
    }

    /// When the event is deleted here by its age.
    pub fn deleted_at(&self, event: &Event) -> Option<i64> {
        let age = self.cameras.get(&event.camera)?.max_age_us?;
        Some(event.start_us.saturating_add(age))
    }

    fn local(&self, at_us: i64) -> String {
        let at = Timestamp::from_microsecond(at_us).unwrap_or(Timestamp::UNIX_EPOCH);
        at.display_with_offset(self.zone.to_offset(at)).to_string()
    }
}

pub fn unread(e: impl std::fmt::Display) -> Fault {
    Fault::Home(e.to_string())
}

/// What was seen, for the folder's name.
fn seen(record: &IncidentRecord) -> Vec<&'static str> {
    match record.row.kind.as_str() {
        "motion" => return vec!["motion"],
        "left_object" => return vec!["left object"],
        "object_removed" => return vec!["object removed"],
        _ => {}
    }
    static CLASSES: std::sync::LazyLock<Vec<sw_geom::ClassEntry>> =
        std::sync::LazyLock::new(sw_geom::builtin_classes);
    let names = record.row.classes.iter().filter_map(|(code, _)| {
        CLASSES
            .iter()
            .find(|c| c.code == *code && c.code != sw_geom::UNKNOWN)
            .map(|c| c.name.as_str())
    });
    names.take(3).collect()
}

/// A stretch of an event's video in one format.
struct Piece {
    file: String,
    stream: StreamKind,
    export: ExportStream,
}

/// Reads the events of one place's copies.
pub struct Reader<'a> {
    pub home: &'a Home,
    pub recorder: &'a sw_serve::Recorder,
    pub watched: &'a Watched,
}

impl Reader<'_> {
    /// An event as it is stored now, with the store it is in; `None` when it is gone.
    pub fn record(&self, event: &Event) -> Result<Option<(StoreReader, IncidentRecord)>, Fault> {
        let reader = StoreReader::open(&self.home.store, &self.home.images).map_err(unread)?;
        let id = Uuid::parse_str(&event.id).map_err(unread)?;
        let record = reader.incident(id).map_err(unread)?;
        Ok(record.map(|record| (reader, record)))
    }

    /// Everything readable now, and whether a recordings disk is away.
    pub fn archives(&self) -> Result<(Vec<ArchiveReader>, bool), Fault> {
        let archives = self.recorder.readable_archives().map_err(unread)?;
        let there = self.recorder.readable_locations().map_err(unread)?;
        let away = archives.is_empty()
            || self
                .home
                .footage
                .iter()
                .any(|id| !there.iter().any(|l| l.id.as_str() == id));
        Ok((archives, away))
    }

    /// The event's video in full quality, or in the small one where only that was recorded. None when nothing was; `Gone`
    /// when it was and has been deleted since. While a recordings disk is away only a whole video in full quality will do:
    /// anything else may be on that disk.
    fn video(&self, camera: &Camera, event: &Event) -> Result<Option<Vec<Piece>>, Fault> {
        let (archives, away) = self.archives()?;
        let mut earliest: Option<i64> = None;
        for stream in [StreamKind::Main, StreamKind::Sub] {
            let key = StreamKey::new(&camera.archive, stream).map_err(unread)?;
            // The disk that has the most of it.
            let mut best: (i64, Vec<Piece>) = (0, vec![]);
            for archive in &archives {
                let pieces = pieces(archive, &key, stream, event, self.home.sound)?;
                let spans = pieces
                    .iter()
                    .map(|p| (p.export.start_us, p.export.end_us, &*p.export.gaps));
                let covered = covered(spans, event);
                if !pieces.is_empty() && (covered > best.0 || best.1.is_empty()) {
                    best = (covered, pieces);
                }
                let footage = archive
                    .index_reader()
                    .and_then(|mut r| r.footage(&key, event.end_us))
                    .map_err(unread)?;
                if let Some(footage) = footage {
                    earliest =
                        Some(earliest.map_or(footage.earliest_us, |e| e.min(footage.earliest_us)));
                }
            }
            if away && !whole(best.0, event) {
                return Err(Fault::Home("a recordings disk is away".into()));
            }
            if !best.1.is_empty() {
                return Ok(Some(best.1));
            }
        }
        // Later footage and none of this: retention took it.
        Ok(earliest.is_none_or(|e| e < event.end_us).then(Vec::new))
    }

    /// The event's data, as `details.json` has it but for its video.
    pub fn details(
        &self,
        camera: &str,
        record: &IncidentRecord,
        reader: &StoreReader,
    ) -> Result<Value, Fault> {
        let row = &record.row;
        let mut tracks = vec![];
        for id in &row.tracks {
            if let Some((track, samples)) = reader
                .track_with_samples(*id, i64::MIN, SAMPLES)
                .map_err(unread)?
            {
                tracks.push(sw_serve::track_to_api(&track, Some(&samples)));
            }
        }
        let zones: Vec<Value> = row
            .zones
            .iter()
            .map(|id| json!({"id": id, "name": self.home.zones.get(id)}))
            .collect();
        Ok(json!({
            "spywake_event": 1,
            "camera": camera,
            "seen": seen(record),
            "began": self.home.local(row.activity_start_us),
            "ended": self.home.local(row.activity_end_us),
            "time_zone": self.home.zone.iana_name(),
            "zones": zones,
            "event": sw_serve::incident_to_api(record),
            "tracks": tracks,
        }))
    }
}

/// A stretch of video: its start, its end and the gaps in it.
type Span<'a> = (i64, i64, &'a [(i64, i64)]);

/// How much of an event is in stretches of video.
fn covered<'a>(spans: impl Iterator<Item = Span<'a>>, event: &Event) -> i64 {
    let inside = |from: i64, to: i64| (to.min(event.end_us) - from.max(event.start_us)).max(0);
    spans
        .map(|(from, to, gaps)| {
            inside(from, to)
                - gaps
                    .iter()
                    .map(|(from, to)| inside(*from, *to))
                    .sum::<i64>()
        })
        .sum()
}

/// Whether that is all of it, but for the moments before the first picture and after the last.
pub fn whole(covered_us: i64, event: &Event) -> bool {
    covered_us > 0 && event.end_us - event.start_us - covered_us <= EDGES_US
}

/// The event's stretch of a stream, a piece for each format it was recorded in.
fn pieces(
    archive: &ArchiveReader,
    key: &StreamKey,
    stream: StreamKind,
    event: &Event,
    sound: bool,
) -> Result<Vec<Piece>, Fault> {
    let mut pieces = vec![];
    let (mut from, mut to) = (event.start_us, event.end_us);
    while pieces.len() < FORMATS && from < to {
        let pictures = || {
            let range = archive.bind(key, from, to)?;
            range.export_skipping_gaps(LIMITS)
        };
        let export = pictures().and_then(|export| match sound {
            // Whatever is wrong with the sound, the pictures are copied.
            true => (export.with_sound(LIMITS, SoundFit::Whole)).or_else(|_| pictures()),
            false => Ok(export),
        });
        match export {
            Ok(export) => {
                let file = match pieces.len() {
                    0 => "video.mp4".to_owned(),
                    n => format!("video-{}.mp4", n + 1),
                };
                pieces.push(Piece {
                    file,
                    stream,
                    export,
                });
                (from, to) = (to, event.end_us);
            }
            Err(sw_store::Error::RangeGap) => (from, to) = (to, event.end_us),
            Err(sw_store::Error::FormatChange { at_us }) if at_us > from && at_us < to => {
                to = at_us
            }
            Err(e) => return Err(unread(e)),
        }
    }
    Ok(pieces)
}

fn picture(read: Result<Option<StoredImage>, StoreError>) -> Result<Option<StoredImage>, Fault> {
    read.map_err(unread)
}

/// A picture's best image and what was seen in it cut out, those that are there.
pub fn images(
    reader: &StoreReader,
    snapshot: Uuid,
) -> Result<Vec<(&'static str, StoredImage)>, Fault> {
    let best = picture(reader.snapshot_image(snapshot, None))?;
    let crop = picture(reader.snapshot_subject_image(snapshot))?;
    let both = [("picture", best), ("close-up", crop)];
    Ok(both
        .into_iter()
        .filter_map(|(name, image)| Some((name, image?)))
        .collect())
}

/// `.webp` or `.jpg`.
pub fn ending(image: &StoredImage) -> &'static str {
    match image.media_type.as_str() {
        "image/webp" => ".webp",
        _ => ".jpg",
    }
}

fn write_video(files: &mut dyn Files, piece: Piece, watched: &Watched) -> Result<Value, Fault> {
    let mut export = piece.export;
    files.start(&piece.file)?;
    while let Some(chunk) = export.next_chunk().map_err(unread)? {
        if watched.stopped() {
            return Err(Fault::Stopped);
        }
        files.write(&chunk)?;
        watched.beat();
    }
    files.end()?;
    watched.beat();
    let gaps: Vec<Value> = export
        .gaps
        .iter()
        .map(|(from, to)| json!({"start_us": from, "end_us": to}))
        .collect();
    Ok(json!({
        "file": piece.file,
        "quality": if piece.stream == StreamKind::Main { "full" } else { "small" },
        "start_us": export.start_us,
        "end_us": export.end_us,
        "missing": gaps,
    }))
}

impl Source for Reader<'_> {
    fn prepare(&mut self, copy: &Copy) -> Result<Ready<'_>, Fault> {
        let event = &copy.event;
        let Some(camera) = self.home.cameras.get(&event.camera) else {
            return Ok(Ready::Gone);
        };
        let reader = StoreReader::open(&self.home.store, &self.home.images).map_err(unread)?;
        let id = Uuid::parse_str(&event.id).map_err(unread)?;
        let Some(record) = reader.incident(id).map_err(unread)? else {
            return Ok(Ready::Gone);
        };
        let Some(video) = self.video(camera, event)? else {
            return Ok(Ready::Gone);
        };
        let mut pictures = vec![];
        if let Some(snapshot) = record.row.snapshot {
            for (name, image) in images(&reader, snapshot)? {
                pictures.push((format!("{name}{}", ending(&image)), image));
            }
        }
        let mut details = self.details(&camera.name, &record, &reader)?;
        let (day, name) = names::event(
            record.row.activity_start_us,
            &self.home.zone,
            &camera.name,
            &seen(&record),
        );
        let size = |bytes: usize| bytes as u64;
        let bytes = video.iter().map(|p| p.export.content_length).sum::<u64>()
            + pictures
                .iter()
                .map(|(_, i)| size(i.bytes.len()))
                .sum::<u64>()
            + size(details.to_string().len());
        let watched = self.watched;
        Ok(Ready::Copy(Prepared {
            bytes,
            day,
            name,
            write: Box::new(move |draft| {
                for (name, image) in &pictures {
                    draft.file(name, &image.bytes)?;
                }
                let mut files = vec![];
                for piece in video {
                    files.push(write_video(draft, piece, watched)?);
                }
                details["video"] = files.into();
                details["picture_at_us"] = pictures.first().map(|(_, i)| i.at_us).into();
                let text = serde_json::to_vec_pretty(&details).map_err(unread)?;
                draft.file(DETAILS, &text)
            }),
        }))
    }

    fn stopped(&mut self) -> bool {
        self.watched.beat();
        self.watched.stopped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_with_a_hole_or_an_end_missing_is_not_whole() {
        const S: i64 = 1_000_000;
        let event = Event {
            id: String::new(),
            camera: String::new(),
            start_us: 10 * S,
            end_us: 40 * S,
        };
        let is_whole = |spans: &[Span<'_>]| {
            let spans = spans
                .iter()
                .map(|(from, to, gaps)| (from * S, to * S, *gaps));
            whole(covered(spans, &event), &event)
        };
        assert!(is_whole(&[(9, 39, &[])]) && is_whole(&[(10, 20, &[]), (20, 40, &[])]));
        assert!(!is_whole(&[]) && !is_whole(&[(10, 30, &[])]) && !is_whole(&[(20, 40, &[])]));
        assert!(!is_whole(&[(10, 40, &[(15 * S, 20 * S)])]));
        // Another event's time.
        assert!(!is_whole(&[(50, 90, &[])]));
    }
}
