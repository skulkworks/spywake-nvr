//! A stream's kept video, read beside the recorder: by the replay command, from its own process, and by video checks.
//!
//! The reader is a read-only one. It takes no lock the recorder needs, and video that retention removes meanwhile is read
//! as a gap.

use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use sw_analysis::replay::{Footage, FootageItem};
use sw_control::recording::{ProfilePlan, RecordingPlan};
use sw_geom::Us;
use sw_media::StreamKey;
use sw_store::{ArchiveReader, Playback, PlaybackItem};

/// Where one stream of a camera is kept.
#[derive(Clone)]
pub(crate) struct KeptVideo {
    /// The camera, for errors.
    pub(crate) camera: String,
    /// The stream in the archive.
    pub(crate) stream: StreamKey,
    /// The archive.
    pub(crate) archive: sw_store::Config,
    /// The index location's folder and the marker bound to its volume, when it has one of its own.
    pub(crate) index_volume: Option<(PathBuf, Option<String>)>,
}

impl KeptVideo {
    /// Where `profile`'s stream is kept; `None` when it isn't.
    pub(crate) fn of(
        plan: &RecordingPlan,
        profile: &ProfilePlan,
        segment_seconds: i64,
    ) -> sw_control::Result<Option<KeptVideo>> {
        let of = |id| plan.locations.iter().find(|l| &l.id == id);
        let Some(location) = profile.location.as_ref().and_then(of) else {
            return Ok(None);
        };
        let volume = location
            .tag
            .as_deref()
            .map(sw_store::VolumeId::parse)
            .transpose()
            .map_err(|_| sw_control::Error::Unavailable)?;
        Ok(Some(KeptVideo {
            camera: profile.camera.as_str().to_owned(),
            stream: StreamKey::new(&profile.archive_name, profile.kind)
                .map_err(|_| sw_control::Error::Unavailable)?,
            archive: sw_store::Config {
                root: location.root.clone(),
                index: location.index.clone(),
                volume,
                quota_bytes: None,
                segment_seconds,
                retention: Default::default(),
                removing: Default::default(),
            },
            index_volume: location.index_volume.clone(),
        }))
    }

    fn reader(&self) -> Result<ArchiveReader> {
        if let Some((dir, tag)) = &self.index_volume {
            let mounted = tag
                .as_deref()
                .and_then(|t| sw_store::VolumeId::parse(t).ok())
                .is_some_and(|v| v.is_present(dir));
            ensure!(
                mounted,
                "the index location's volume for camera {} ({}) is not mounted",
                self.camera,
                dir.display()
            );
        }
        let mounted = self
            .archive
            .volume
            .as_ref()
            .is_some_and(|v| v.is_present(&self.archive.root));
        ensure!(
            mounted,
            "the footage location of camera {} ({}) is not mounted",
            self.camera,
            self.archive.root.display()
        );
        ArchiveReader::open_read_only(self.archive.clone()).with_context(|| {
            format!(
                "could not read the footage index of camera {} ({})",
                self.camera,
                self.archive.index.display()
            )
        })
    }

    /// The camera's stored footage from `start_us` to `end_us`.
    pub(crate) fn footage(&self, start_us: Us, end_us: Us) -> Result<ArchiveFootage> {
        ArchiveFootage::open(&self.reader()?, &self.stream, start_us, end_us)
            .with_context(|| format!("could not read the footage of camera {}", self.camera))
    }

    /// The stretches of `start_us` to `end_us` there is video of, in order.
    pub(crate) fn stretches(&self, start_us: Us, end_us: Us) -> Result<Vec<(Us, Us)>> {
        Ok(self.reader()?.coverage(&self.stream, start_us, end_us)?)
    }
}

/// Stored footage as replay items: pictures, decoder resets and gaps.
pub(crate) struct ArchiveFootage {
    playback: Option<Playback>,
    /// Whether parameters were announced since the start or the last gap.
    announced: bool,
}

impl ArchiveFootage {
    /// The footage of `stream` from `start_us` (decoded from the key before it) to `end_us`. A segment removed by
    /// retention, the first included, is read as a gap.
    pub(crate) fn open(
        reader: &ArchiveReader,
        stream: &StreamKey,
        start_us: Us,
        end_us: Us,
    ) -> Result<ArchiveFootage> {
        let range = reader.bind(stream, start_us, end_us)?;
        // The first picture at or after the start; playback decodes from the key before it, and the replay passes
        // on only pictures from the start.
        let playback = match range.at_or_after(start_us)? {
            Some(first) => Some(range.playback(first)?.skip_pruned()),
            None => None,
        };
        Ok(ArchiveFootage {
            playback,
            announced: false,
        })
    }

    /// Whether the stream has at least one recorded picture in the bound range.
    pub(crate) fn has_footage(&self) -> bool {
        self.playback.is_some()
    }
}

impl Footage for ArchiveFootage {
    fn next_item(&mut self) -> Result<Option<FootageItem>, String> {
        loop {
            let Some(playback) = self.playback.as_mut() else {
                return Ok(None);
            };
            match playback.next_item().map_err(|e| e.to_string())? {
                None => {
                    self.playback = None;
                    return Ok(None);
                }
                Some(PlaybackItem::Picture(unit)) => return Ok(Some(FootageItem::Unit(unit))),
                Some(PlaybackItem::Gap { start_us, end_us }) => {
                    // The recording restarted: the decoder starts again at the next key.
                    self.announced = false;
                    return Ok(Some(FootageItem::Gap { start_us, end_us }));
                }
                // Playback announces parameters at the start, after a gap, and where the decoder must start again: a
                // parameter change, a source reset or a break in the sequence. After the first, each is a reset,
                // whether or not the parameters changed.
                Some(PlaybackItem::Parameters(_)) => {
                    if std::mem::replace(&mut self.announced, true) {
                        return Ok(Some(FootageItem::Reset));
                    }
                }
            }
        }
    }
}
