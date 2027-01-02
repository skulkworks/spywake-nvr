//! What a removed camera's footage holds on one location: read from the index and
//! the run table coverage reads, and a read-only listing of its quarantine folder. Nothing here deletes.
use super::*;
use std::os::unix::ffi::OsStrExt;
use sw_media::StreamKind;

/// The portable time range (the API's exact integers): all of a stream's coverage.
const EXACT: i64 = 9_007_199_254_740_991;

/// A camera's footage on one location, by its archive name, main and sub joined.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamFigures {
    /// Indexed segments.
    pub segments: u64,
    /// Their bytes, with those of their sound.
    pub bytes: u64,
    /// Recorded time: the union of the main and sub coverage, so an hour recorded on both counts once.
    pub recorded_us: u64,
    /// Start of the oldest footage, or `None` with none.
    pub first_us: Option<i64>,
    /// End of the newest footage, or `None` with none.
    pub last_us: Option<i64>,
    /// The recorded time as disjoint ranges, oldest first, `[start, end)`: what `recorded_us` adds up, so the time
    /// recorded on several locations can be joined.
    pub intervals: Vec<(i64, i64)>,
}

/// The length of the union of `ranges` (`[start, end)`), and the union itself as disjoint ranges, oldest first.
pub fn join_ranges(mut ranges: Vec<(i64, i64)>) -> (u64, Vec<(i64, i64)>) {
    ranges.sort_unstable();
    let mut joined: Vec<(i64, i64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match joined.last_mut() {
            Some((_, e)) if start <= *e => *e = (*e).max(end),
            _ => joined.push((start, end)),
        }
    }
    let length = joined.iter().fold(0u64, |n, (s, e)| {
        n.saturating_add(u64::try_from(e - s).unwrap_or(0))
    });
    (length, joined)
}

impl ArchiveReader {
    /// The footage of the archive name `name` (its `main` and `sub` streams) this location's index holds now.
    pub fn stream_figures(&self, name: &str) -> Result<StreamFigures> {
        let db = index::reader(&self.cfg.index)?;
        let (segments, mut bytes) = db.query_row(
            "SELECT count(*), coalesce(sum(bytes),0) FROM segments WHERE stream IN (?1 || '/main', ?1 || '/sub')",
            [name],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        if index::has_sounds(&db)? {
            bytes += db.query_row(
                "SELECT coalesce(sum(bytes),0) FROM sounds WHERE stream IN (?1 || '/main', ?1 || '/sub')",
                [name],
                |r| r.get::<_, i64>(0),
            )?;
        }
        let mut intervals = vec![];
        for kind in [StreamKind::Main, StreamKind::Sub] {
            let key =
                StreamKey::new(name, kind).map_err(|_| Error::State("invalid archive name"))?;
            intervals.extend(self.coverage(&key, -EXACT, EXACT)?);
        }
        let (recorded, intervals) = join_ranges(intervals);
        Ok(StreamFigures {
            segments: u64::try_from(segments).unwrap_or(0),
            bytes: u64::try_from(bytes).unwrap_or(0),
            recorded_us: recorded,
            first_us: intervals.first().map(|i| i.0),
            last_us: intervals.iter().map(|i| i.1).max(),
            intervals,
        })
    }

    /// The damaged files recovery moved to `quarantine/<name>/<kind>/<day>/` on this location: a read-only listing
    /// from the verified root, by descriptor, following no link. The server never deletes them. This opens the
    /// location's drive on the caller's thread: only for a reader opened while the server is stopped. The running
    /// server takes the counts from the drive's prober ([`crate::StorageStatus::quarantined`]).
    pub fn quarantined(&self, name: &str) -> Result<u64> {
        let root = self.cfg.verified_root()?;
        let Some(quarantine) = open_dir(&root, std::ffi::OsStr::new("quarantine"))? else {
            return Ok(0);
        };
        let Some(camera) = open_dir(&quarantine, std::ffi::OsStr::new(name))? else {
            return Ok(0);
        };
        count_camera(&camera)
    }
}

fn open_dir(
    parent: &rustix::fd::OwnedFd,
    child: &std::ffi::OsStr,
) -> Result<Option<rustix::fd::OwnedFd>> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match openat(parent, child, flags, Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
            Ok(None)
        }
        Err(e) => Err(std::io::Error::from(e).into()),
    }
}

/// The regular files in one camera's quarantine folder, `<kind>/<day>/<file>`.
fn count_camera(camera: &rustix::fd::OwnedFd) -> Result<u64> {
    use rustix::fs::{Dir, FileType};
    let mut files = 0u64;
    for kind in ["main", "sub"] {
        let Some(kind) = open_dir(camera, std::ffi::OsStr::new(kind))? else {
            continue;
        };
        for day in Dir::read_from(&kind).map_err(std::io::Error::from)? {
            let day = day.map_err(std::io::Error::from)?;
            let day_name = day.file_name();
            if day.file_type() != FileType::Directory || day_name.to_bytes().starts_with(b".") {
                continue;
            }
            let Some(day) = open_dir(&kind, std::ffi::OsStr::from_bytes(day_name.to_bytes()))?
            else {
                continue;
            };
            for file in Dir::read_from(&day).map_err(std::io::Error::from)? {
                let file = file.map_err(std::io::Error::from)?;
                // Sound that was set aside with its pictures isn't counted beside them.
                if file.file_type() == FileType::RegularFile
                    && !file.file_name().to_bytes().ends_with(b".m4a")
                {
                    files += 1;
                }
            }
        }
    }
    Ok(files)
}

/// Every camera's quarantined files under the footage directory `root`, already opened and verified, by archive name
/// (cameras with none left out): the listing [`ArchiveReader::quarantined`] makes for one camera, made for all of them
/// by the drive's prober.
pub(crate) fn quarantine_counts_at(root: &rustix::fd::OwnedFd) -> Result<BTreeMap<String, u64>> {
    use rustix::fs::{Dir, FileType};
    let mut counts = BTreeMap::new();
    let Some(quarantine) = open_dir(root, std::ffi::OsStr::new("quarantine"))? else {
        return Ok(counts);
    };
    for entry in Dir::read_from(&quarantine).map_err(std::io::Error::from)? {
        let entry = entry.map_err(std::io::Error::from)?;
        let name = entry.file_name().to_bytes();
        if entry.file_type() != FileType::Directory || name.starts_with(b".") {
            continue;
        }
        let Ok(camera_name) = std::str::from_utf8(name) else {
            continue;
        };
        let camera_name = camera_name.to_owned();
        let Some(camera) = open_dir(&quarantine, std::ffi::OsStr::new(&camera_name))? else {
            continue;
        };
        let n = count_camera(&camera)?;
        if n > 0 {
            counts.insert(camera_name, n);
        }
    }
    Ok(counts)
}
