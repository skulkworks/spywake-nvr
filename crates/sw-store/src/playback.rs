//! Capture an index snapshot, then copy only selected access units outside the writer lock.
use crate::{
    Error, Result,
    mp4::{self, Sample},
};
use bytes::Bytes;
use rusqlite::{Connection, params};
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub(super) enum Payload {
    Disk(u64),
    Buffered { bytes: Bytes, init: Arc<Vec<u8>> },
}
#[derive(Clone)]
pub(super) struct Picture {
    pub camera_tick: i64,
    pub sequence: u64,
    pub byte_end: u64,
    pub wall: i64,
    pub sample: Sample,
    pub payload: Payload,
}
impl Picture {
    pub fn end(&self) -> i64 {
        self.wall + (i64::from(self.sample.duration) * 1_000_000 + 89999) / 90000
    }
}
#[derive(Clone, Default)]
pub(super) struct Tail {
    pub format_id: Option<i64>,
    // Flushed fragments retain only offsets until the shared SQLite commit.
    pub written: Vec<Picture>,
    // The current fragment shares payload allocations with its writer.
    pub pending: Vec<Picture>,
}
pub(super) type Recent = BTreeMap<(i64, PathBuf), Tail>;

// Positive clock slew can separate adjoining samples by microseconds.
pub(super) const CONTIGUITY_US: i64 = 2000;
#[derive(Default)]
struct Segment {
    committed: Option<(i64, i64)>,
    tail: Tail,
}
pub(super) struct Selection {
    groups: BTreeMap<(i64, PathBuf), Segment>,
    start: i64,
    end: i64,
}

// Capture segment IDs and byte watermarks in the same SQLite snapshot as the
// in-memory tail. A day-long export then needs sample metadata for one segment at a time.
pub(super) fn plan(
    db: &Connection,
    root: &Path,
    stream: &str,
    start: i64,
    end: i64,
    recent: Recent,
) -> Result<Selection> {
    ensure!(start < end, "empty interval");
    let mut groups: BTreeMap<_, Segment> = BTreeMap::new();
    let mut q=db.prepare("SELECT id,path,wall,bytes,end_us FROM segments
        WHERE stream=?1 AND wall>=coalesce((SELECT max(wall) FROM segments WHERE stream=?1 AND wall<=?2),-9223372036854775808)
        AND wall<?3 ORDER BY wall,id")?;
    for row in q.query_map(params![stream, start, end], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, Option<i64>>(4)?,
        ))
    })? {
        let (id, path, wall, bytes, last) = row?;
        let entry = (wall, root.join(path));
        if last.is_some_and(|t| t > start) || recent.contains_key(&entry) {
            groups.entry(entry).or_default().committed = Some((id, bytes));
        }
    }
    for (key, tail) in recent {
        groups.entry(key).or_default().tail = tail;
    }
    Ok(Selection { groups, start, end })
}

impl Segment {
    fn pictures(self, db: &Connection, wall: i64, start: i64, end: i64) -> Result<Vec<Picture>> {
        let mut pictures = Vec::new();
        if let Some((id, bytes)) = self.committed {
            let mut frames=db.prepare_cached("SELECT wall,off,size,duration,key,tick,seq,byte_end FROM frames
                WHERE segment=?1 AND off<?4 AND wall<?3 AND (wall,off)>=(SELECT wall,off FROM frames
                WHERE segment=?1 AND key=1 AND wall<=?2 AND off<?4 ORDER BY wall DESC,off ASC LIMIT 1)
                ORDER BY wall,off")?;
            for row in frames.query_map(params![id, start.max(wall), end, bytes], |r| {
                Ok(Picture {
                    camera_tick: r.get(5)?,
                    sequence: r.get::<_, Option<i64>>(6)?.unwrap_or_default() as u64,
                    byte_end: r.get::<_, Option<i64>>(7)?.unwrap_or_default() as u64,
                    wall: r.get(0)?,
                    payload: Payload::Disk(r.get::<_, i64>(1)? as u64),
                    sample: Sample {
                        size: r.get(2)?,
                        duration: r.get(3)?,
                        key: r.get(4)?,
                    },
                })
            })? {
                pictures.push(row?);
            }
        }
        pictures.extend(
            self.tail
                .written
                .into_iter()
                .chain(self.tail.pending)
                .filter(|p| p.wall < end),
        );
        if pictures.last().is_none_or(|p| p.end() <= start) {
            return Ok(Vec::new());
        }
        let preceding = pictures
            .iter()
            .rev()
            .find(|p| p.sample.key && p.wall <= start)
            .map(|p| p.wall);
        let first = pictures
            .iter()
            .position(|p| p.sample.key && preceding.is_none_or(|at| at == p.wall))
            .ok_or(Error::State("no preceding keyframe"))?;
        pictures.drain(..first);
        Ok(pictures)
    }
}

pub(super) fn write(
    selection: Selection,
    db: &mut Connection,
    config: &crate::Config,
    out: &Path,
) -> Result<u64> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut dest = tempfile::NamedTempFile::new_in(parent)?;
    let mut init: Option<Vec<u8>> = None;
    let mut elapsed = 0;
    let mut seq = 1;
    let mut count = 0;
    for ((wall, path), segment) in selection.groups {
        let tx = db.transaction()?;
        if let Some((id, watermark)) = segment.committed {
            let rel = path
                .strip_prefix(&config.root)?
                .to_str()
                .ok_or(Error::State("invalid segment path"))?;
            let unchanged = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM segments WHERE id=? AND path=? AND bytes>=?)",
                params![id, rel, watermark],
                |r| r.get::<_, bool>(0),
            )?;
            ensure!(unchanged, "selected segment disappeared during export");
        }
        let frames = segment.pictures(&tx, wall, selection.start, selection.end)?;
        tx.commit()?;
        if frames.is_empty() {
            continue;
        }
        let mut file = None;
        let header = match &frames[0].payload {
            Payload::Buffered { init, .. } => init.as_ref().clone(),
            Payload::Disk(_) => {
                let mut f = config.open_segment(path.strip_prefix(&config.root)?, false)?;
                let header = mp4::read_init(&mut f)?;
                file = Some(f);
                header
            }
        };
        if let Some(old) = &init {
            ensure!(
                *old == header,
                "codec configuration changed within interval"
            );
        } else {
            dest.write_all(&header)?;
            init = Some(header);
        }
        for chunk in frames.chunks(20) {
            let samples: Vec<_> = chunk.iter().map(|f| f.sample).collect();
            dest.write_all(&mp4::fragment(seq, elapsed, &samples)?)?;
            for p in chunk {
                match &p.payload {
                    Payload::Buffered { bytes, .. } => dest.write_all(bytes)?,
                    Payload::Disk(off) => {
                        let file = file.as_mut().ok_or(Error::State("missing media file"))?;
                        file.seek(SeekFrom::Start(*off))?;
                        let size = u64::from(p.sample.size);
                        ensure!(
                            std::io::copy(&mut file.take(size), &mut dest)? == size,
                            "short indexed sample"
                        );
                    }
                }
                elapsed += u64::from(p.sample.duration);
                count += 1;
            }
            seq += 1;
        }
    }
    ensure!(count > 0, "no footage in interval");
    dest.persist_noclobber(out).map_err(|e| e.error)?;
    Ok(count)
}
