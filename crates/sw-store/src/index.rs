use crate::mp4::{RATE, Sample};
use crate::{Error, Result};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

pub fn reader(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(db)
}
pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    const APPLICATION_ID: i32 = 0x53574931;
    let kind: i32 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let tables: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get(0),
    )?;
    let legacy = kind == 0
        && version == 3
        && db.column_exists(None, "segments", "clean")?
        && db.column_exists(None, "segments", "end_us")?;
    ensure!(
        (kind == APPLICATION_ID && matches!(version, 4..=10))
            || (kind == 0 && tables == 0)
            || legacy,
        "unrecognized or newer archive index"
    );
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA checkpoint_fullfsync=ON; PRAGMA foreign_keys=ON")?;
    let pages = 1000;
    let page_size: i64 = db.pragma_query_value(None, "page_size", |r| r.get(0))?;
    db.pragma_update(None, "wal_autocheckpoint", pages)?;
    db.pragma_update(None, "journal_size_limit", i64::from(pages) * page_size)?;
    if version != 10 {
        let tx = db.unchecked_transaction()?;
        if legacy && !tx.column_exists(None, "segments", "incident")? {
            tx.execute_batch(
                "ALTER TABLE segments ADD COLUMN incident INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        if legacy && !tx.column_exists(None, "segments", "priority")? {
            tx.execute_batch("ALTER TABLE segments ADD COLUMN priority INTEGER GENERATED ALWAYS AS
                (CASE WHEN incident THEN 2 WHEN substr(stream,-4)='/sub' THEN 1 ELSE 0 END) VIRTUAL")?;
        }
        if tables > 0 && !tx.column_exists(None, "frames", "seq")? {
            tx.execute_batch("ALTER TABLE frames ADD COLUMN seq INTEGER; ALTER TABLE frames ADD COLUMN byte_end INTEGER;")?;
        }
        if tables > 0 && !tx.column_exists(None, "segments", "format_id")? {
            tx.execute_batch(
                "ALTER TABLE segments ADD COLUMN format_id INTEGER REFERENCES formats(id)",
            )?;
        }
        // Version 10 replaces the run table's delete trigger; runs are rebuilt below in any case.
        tx.execute_batch("DROP VIEW IF EXISTS gaps; DROP TRIGGER IF EXISTS runs_delete;")?;
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        // Version 9 adds the run table, built once from the segments already indexed. Version 10 builds it again, since
        // version 9 could store a wrong run.
        crate::runs::rebuild(&tx)?;
        tx.pragma_update(None, "user_version", 10)?;
        tx.commit()?;
    }
    db.execute_batch(include_str!("sound.sql"))?;
    Ok(db)
}
/// Whether the index has the tables of recorded sound: one that only an older server has written has none.
pub(crate) fn has_sounds(db: &Connection) -> Result<bool> {
    Ok(db.table_exists(None, "sounds")?)
}
pub(super) fn intern_format(db: &Connection, init: &[u8]) -> Result<i64> {
    db.prepare_cached("INSERT INTO formats(init) VALUES(?) ON CONFLICT(init) DO NOTHING")?
        .execute([init])?;
    Ok(db
        .prepare_cached("SELECT id FROM formats WHERE init=?")?
        .query_row([init], |r| r.get(0))?)
}
fn wall_at(wall: i64, tick: u64) -> Result<i64> {
    Ok((i128::from(wall) + i128::from(tick) * 1_000_000 / i128::from(RATE)).try_into()?)
}

// New files preserve the first ingest sequence in their name. The original files
// have no sequence field; their recording-local sequence starts at the segment time.
pub(super) fn base_sequence(relative: &Path, wall: i64) -> u64 {
    relative
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| {
            s.split('~')
                .skip(1)
                .find_map(|part| part.strip_prefix('s')?.parse().ok())
        })
        .unwrap_or(wall.max(0) as u64)
}
pub struct Row {
    pub sequence: u64,
    pub byte_end: u64,
    pub off: u64,
    pub tick: u64,
    pub sample: Sample,
    pub wall: Option<i64>,
}
pub fn insert(
    db: &Connection,
    id: i64,
    wall: i64,
    rtp: i64,
    rows: &[Row],
    bytes: u64,
) -> Result<()> {
    let mut previous = wall;
    let mut stmt = db.prepare_cached("INSERT INTO frames(segment,off,size,tick,wall,duration,key,seq,byte_end) VALUES(?,?,?,?,?,?,?,?,?)")?;
    for r in rows {
        let lookup = match r.wall {
            Some(wall) => wall,
            None => wall_at(wall, r.tick)?,
        };
        previous = lookup;
        stmt.execute(params![
            id,
            i64::try_from(r.off)?,
            r.sample.size,
            rtp.checked_add_unsigned(r.tick)
                .ok_or(Error::State("RTP timestamp overflow"))?,
            lookup,
            r.sample.duration,
            r.sample.key,
            i64::try_from(r.sequence)?,
            i64::try_from(r.byte_end)?
        ])?;
    }
    db.prepare_cached("UPDATE segments SET bytes=?,end_us=? WHERE id=?")?
        .execute(params![
            i64::try_from(bytes)?,
            previous
                .checked_add(
                    rows.last()
                        .map_or(0, |r| (i64::from(r.sample.duration) * 1_000_000 + 89999)
                            / 90000)
                )
                .ok_or(Error::State("frame time overflow"))?,
            id
        ])?;
    Ok(())
}

pub fn indexed_streams(db: &Connection) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut next = db.prepare("SELECT min(stream) FROM segments WHERE stream>?")?;
    let mut previous = String::new();
    while let Some(name) = next.query_row([&previous], |r| r.get::<_, Option<String>>(0))? {
        previous.clone_from(&name);
        names.push(name);
    }
    Ok(names)
}
pub fn disk_streams(cfg: &crate::Config) -> Result<Vec<String>> {
    use rustix::fs::{Dir, Mode, OFlags, openat};
    let root = cfg.verified_root()?;
    let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut names = vec![];
    for camera in Dir::read_from(&root).map_err(std::io::Error::from)? {
        let camera = camera.map_err(std::io::Error::from)?;
        let name = camera.file_name();
        let Ok(label) = name.to_str() else { continue };
        if label.starts_with('.') || label == "quarantine" {
            continue;
        }
        let dir = match openat(&root, name, flags, Mode::empty()) {
            Ok(d) => d,
            Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP | rustix::io::Errno::NOENT) => {
                continue;
            }
            Err(e) => return Err(std::io::Error::from(e).into()),
        };
        for kind in ["main", "sub"] {
            // Only a stream that is not there (or is not a directory) is left out: one that cannot be opened now
            // (permission denied, an I/O error) fails the listing, which is tried again.
            match openat(&dir, kind, flags, Mode::empty()) {
                Ok(_) => names.push(format!("{label}/{kind}")),
                Err(
                    rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP | rustix::io::Errno::NOENT,
                ) => {}
                Err(e) => return Err(std::io::Error::from(e).into()),
            }
        }
    }
    Ok(names)
}

pub type Heads = std::collections::BTreeMap<String, (i64, i64)>;

// Advance past pruned paths without picking up a segment created by a live lane.
pub fn newest_files(
    db: &Connection,
    root: &Path,
    stream: &str,
    head: Option<(i64, i64)>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Vec<PathBuf>> {
    let mut found = vec![];
    let mut cursor = head;
    while let Some((wall, id)) = cursor {
        ensure!(
            !stop.load(std::sync::atomic::Ordering::Relaxed),
            "archive check interrupted"
        );
        let sql = "SELECT wall,id,path FROM segments WHERE stream=? AND (wall,id)<=(?,?)
                   ORDER BY wall DESC,id DESC LIMIT 16";
        let batch = db
            .prepare_cached(sql)?
            .query_map(params![stream, wall, id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        for (wall, id, path) in batch {
            cursor = Some((wall, id - 1));
            let path = root.join(path);
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                found.push(path);
                if found.len() == 2 {
                    return Ok(found);
                }
            }
        }
    }
    Ok(found)
}
pub fn seed_floor(db: &Connection, name: &str) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO pending_floors SELECT ?1,max(wall)-3600000000 FROM segments WHERE stream=?1 AND clean=1",[name])?;
    Ok(())
}

#[derive(Default)]
pub struct StreamCheck {
    pub paths: Vec<PathBuf>,
    /// Files of sound the index doesn't know as they are, and those it knows that aren't there.
    pub sounds: Vec<PathBuf>,
    pub days: usize,
}
pub fn stream_check(
    db: &Connection,
    root: &Path,
    stream: &str,
    floor: Option<i64>,
    stop: &std::sync::atomic::AtomicBool,
    examined: &std::sync::atomic::AtomicU64,
) -> Result<StreamCheck> {
    let check = || {
        ensure!(
            !stop.load(std::sync::atomic::Ordering::Relaxed),
            "archive walk interrupted"
        );
        examined.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok::<_, Error>(())
    };
    let since = floor.map(|w| w.div_euclid(86_400_000_000) * 86_400_000_000);
    let first_day = since
        .map(|w| {
            time::OffsetDateTime::from_unix_timestamp(w / 1_000_000).map(|t| t.date().to_string())
        })
        .transpose()?;
    let mut indexed = std::collections::HashMap::new();
    let mut stmt = db.prepare(
        "SELECT path,bytes,clean FROM segments WHERE stream=?1 AND wall>=?2
         UNION ALL SELECT path,bytes,clean FROM segments INDEXED BY dirty_segments
         WHERE clean=0 AND stream=?1 AND wall<?2",
    )?;
    let mut rows = stmt.query(params![stream, since.unwrap_or(i64::MIN)])?;
    while let Some(row) = rows.next()? {
        check()?;
        indexed.insert(
            root.join(row.get::<_, String>(0)?),
            (row.get::<_, i64>(1)?, row.get::<_, bool>(2)?),
        );
    }
    drop(rows);
    drop(stmt);
    let mut sounds = std::collections::HashMap::new();
    // The `+` keeps the second half off the stream's index, where it would go through all of its past.
    let mut stmt = db.prepare(
        "SELECT path,bytes,clean FROM sounds WHERE stream=?1 AND wall>=?2
         UNION ALL SELECT path,bytes,clean FROM sounds WHERE clean=0 AND +stream=?1 AND +wall<?2",
    )?;
    let mut rows = stmt.query(params![stream, since.unwrap_or(i64::MIN)])?;
    while let Some(row) = rows.next()? {
        check()?;
        sounds.insert(
            root.join(row.get::<_, String>(0)?),
            (row.get::<_, i64>(1)?, row.get::<_, bool>(2)?),
        );
    }
    drop(rows);
    drop(stmt);
    let mut result = StreamCheck::default();
    let dir = root.join(stream);
    if dir.try_exists()? {
        crate::volume::check_directories(root, &dir)?;
        for day in fs::read_dir(dir)? {
            check()?;
            let day = day?;
            if !day.file_type()?.is_dir()
                || first_day
                    .as_ref()
                    .is_some_and(|d| day.file_name().to_string_lossy().as_ref() < d.as_str())
            {
                continue;
            }
            result.days += 1;
            for file in fs::read_dir(day.path())? {
                check()?;
                let file = file?;
                let path = file.path();
                let extension = path.extension().and_then(|x| x.to_str());
                let (indexed, found) = match extension {
                    Some("mp4") => (&mut indexed, &mut result.paths),
                    Some("m4a") => (&mut sounds, &mut result.sounds),
                    _ => continue,
                };
                let old = indexed.remove(&path);
                match file.metadata() {
                    Ok(m) if !m.is_file() || old != Some((i64::try_from(m.len())?, true)) => {
                        found.push(path)
                    }
                    Err(_) => found.push(path),
                    _ => {}
                }
            }
        }
    }
    result.paths.extend(indexed.into_keys());
    result.paths.sort_unstable();
    result.sounds.extend(sounds.into_keys());
    result.sounds.sort_unstable();
    Ok(result)
}

pub type SegmentState = (i64, u64, bool);
pub fn segment_state(db: &Connection, relative: &str) -> Result<Option<SegmentState>> {
    use rusqlite::OptionalExtension;
    Ok(db
        .query_row(
            "SELECT id,bytes,clean FROM segments WHERE path=?",
            [relative],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)),
        )
        .optional()?)
}
/// The files of sound whose segment the index doesn't have, as an older server leaves them when it deletes old video.
pub fn lone_sounds(db: &Connection) -> Result<Vec<String>> {
    let mut q = db.prepare(
        "SELECT path FROM sounds WHERE NOT EXISTS(SELECT 1 FROM segments WHERE segments.path=sounds.video)",
    )?;
    let rows = q.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
/// A file of sound, read back.
pub struct ScannedSound {
    pub header: Vec<u8>,
    pub wall: i64,
    pub end: i64,
    /// Its longest break.
    pub gap: i64,
    /// The bytes up to the end of its last whole fragment.
    pub valid: u64,
    /// Start, end, place of the first block and packed blocks of each fragment.
    pub fragments: Vec<(i64, i64, u64, Vec<u8>)>,
}
/// Reads a file of sound back. None when there isn't one whole fragment of sound of ours in it.
pub fn scan_sound(
    config: &crate::Config,
    relative: &Path,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Option<ScannedSound>> {
    use crate::sound_mp4::{Block, format, micros, pack};
    let mut file = config.open_segment(relative, false)?;
    let mut blocks: Vec<(u64, Block)> = vec![];
    let mut timed = true;
    let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
    let scanned = crate::mp4::scan_timed_until(
        &mut file,
        |off, _, sample, wall| {
            timed &= wall.is_some();
            let block = Block {
                wall: wall.unwrap_or_default(),
                length: sample.duration,
                size: sample.size,
            };
            blocks.push((off, block));
        },
        stopped,
    );
    ensure!(!stopped(), "archive repair interrupted");
    let valid = match scanned {
        Ok(n) => n,
        Err(crate::mp4::MuxError::Io(e)) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
            return Err(e.into());
        }
        Err(_) => return Ok(None),
    };
    let ordered = blocks.is_sorted_by(|a, b| a.1.wall < b.1.wall);
    let (Some((_, first)), true, true) = (blocks.first(), timed, ordered) else {
        return Ok(None);
    };
    let first = first.wall;
    let header = crate::mp4::read_init(&mut file)?;
    let Some(format) = format(&header) else {
        return Ok(None);
    };
    let ends = |b: &Block| b.wall.saturating_add(micros(b.length, format.rate).into());
    let (mut end, mut gap, mut fragments) = (first, 0, vec![]);
    // The blocks of a fragment follow each other in the file, and between two fragments there are their headers.
    for run in blocks.chunk_by(|a, b| a.0 + u64::from(a.1.size) == b.0) {
        let of: Vec<Block> = run.iter().map(|(_, b)| *b).collect();
        let (Some(head), Some(tail)) = (of.first(), of.last()) else {
            continue;
        };
        gap = gap.max(head.wall - end);
        end = ends(tail);
        fragments.push((head.wall, end, run[0].0, pack(&of, format.rate)));
    }
    Ok(Some(ScannedSound {
        header,
        wall: first,
        end,
        gap,
        valid,
        fragments,
    }))
}
pub struct Scanned {
    init: Vec<u8>,
    file: File,
    relative: String,
    stream: String,
    wall: i64,
    rtp: i64,
    pub len: u64,
    pub valid: u64,
    rows: Vec<Row>,
}
pub fn scan_media(
    config: &crate::Config,
    path: &Path,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Scanned> {
    let relative = path
        .strip_prefix(&config.root)?
        .to_str()
        .ok_or(Error::State("invalid path"))?;
    let parts: Vec<_> = relative.split('/').collect();
    ensure!(
        parts.len() == 4 && matches!(parts[1], "main" | "sub"),
        "foreign recording layout"
    );
    let (wall, rtp) = parts[3]
        .strip_suffix(".mp4")
        .and_then(|s| s.split('~').next())
        .and_then(|s| s.split_once('_'))
        .ok_or(Error::State("foreign recording name"))?;
    let (wall, rtp): (i64, i64) = (wall.parse()?, rtp.parse()?);
    let mut file = config.open_segment(Path::new(relative), true)?;
    let len = file.metadata()?.len();
    #[cfg(test)]
    crate::tests::hold_operation(&config.root, "scan")?;
    let mut rows = vec![];
    let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
    let base = base_sequence(path, wall);
    let mut byte_end = 0u64;
    let scanned = crate::mp4::scan_timed_until(
        &mut file,
        |off, tick, sample, wall| {
            byte_end += u64::from(sample.size);
            rows.push(Row {
                sequence: base.saturating_add(rows.len() as u64),
                byte_end,
                off,
                tick,
                sample,
                wall,
            })
        },
        stopped,
    );
    ensure!(!stopped(), "archive repair interrupted");
    let mut valid = match scanned {
        Ok(n) => n,
        Err(crate::mp4::MuxError::Io(e)) => return Err(e.into()),
        Err(_) => 0,
    };
    // Malformed timestamps must not kill the recovery worker or poison future seeks.
    let mut previous = None;
    for frame in &rows {
        let at = match frame.wall {
            Some(value) => Ok(value),
            None => wall_at(wall, frame.tick),
        };
        if !at.is_ok_and(|at| {
            previous.is_none_or(|last| at >= last)
                && at
                    .checked_add((i64::from(frame.sample.duration) * 1_000_000 + 89999) / 90000)
                    .is_some()
        }) || rtp.checked_add_unsigned(frame.tick).is_none()
        {
            valid = 0;
            break;
        }
        previous = frame.wall.or_else(|| wall_at(wall, frame.tick).ok());
    }
    if rows.first().is_some_and(|f| !f.sample.key) {
        valid = 0;
    }
    let init = if valid > 0 {
        crate::mp4::read_init(&mut file)?
    } else {
        Vec::new()
    };
    Ok(Scanned {
        init,
        file,
        relative: relative.to_owned(),
        stream: format!("{}/{}", parts[0], parts[1]),
        wall,
        rtp,
        len,
        valid,
        rows,
    })
}
impl Scanned {
    pub fn finish_media(
        self,
        config: &crate::Config,
        deleted: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<Self>> {
        ensure!(
            self.file.metadata()?.len() == self.len,
            "file changed during scan"
        );
        if self.valid == 0 {
            config.quarantine_segment(Path::new(&self.relative), deleted)?;
            eprintln!("quarantined damaged recording {}", self.relative);
            return Ok(None);
        }
        if self.rows.is_empty() {
            config.remove_segment(Path::new(&self.relative), deleted)?;
            return Ok(None);
        }
        if self.valid != self.len {
            crate::volume::refuse_if_deleted(deleted)?;
            self.file.set_len(self.valid)?;
        }
        Ok(Some(self))
    }
}
pub fn apply_repair(
    db: &mut Connection,
    relative: &str,
    scan: Option<&Scanned>,
    clean: bool,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    let tx = db.savepoint()?;
    tx.execute("DELETE FROM segments WHERE path=?", [relative])?;
    if let Some(s) = scan {
        tx.execute(
            "INSERT INTO segments(stream,path,wall,rtp,clean,incident,format_id) VALUES(?,?,?,?,?,?,?)",
            params![
                s.stream,
                relative,
                s.wall,
                s.rtp,
                clean,
                relative.ends_with("~i.mp4"), intern_format(&tx,&s.init)?
            ],
        )?;
        let id = tx.last_insert_rowid();
        for rows in s.rows.chunks(512) {
            ensure!(
                !stop.load(std::sync::atomic::Ordering::Relaxed),
                "archive repair interrupted"
            );
            insert(&tx, id, s.wall, s.rtp, rows, s.valid)?;
        }
    }
    tx.commit()?;
    Ok(())
}
