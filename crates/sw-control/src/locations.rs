//! Bind each configured location to an opened directory and an installation-specific marker.
use super::*;
use rusqlite::OptionalExtension;
use rustix::fs::{Mode, OFlags, openat};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};
use sw_api::Id;

const DIR: OFlags = OFlags::DIRECTORY
    .union(OFlags::RDONLY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
/// The field every refusal of a location's folder names.
const DIRECTORY: Option<&str> = Some("directory");

/// A refusal of the location's folder for `reason`, saying `message`.
fn refused(reason: &'static str, message: &str) -> Error {
    Error::invalid(reason, message, DIRECTORY)
}

/// The refusal for an error reading the folder or its markers.
fn unreadable<E: Into<std::io::Error>>(e: E) -> Error {
    io_refusal(e.into(), false)
}

/// The refusal for an error writing the location's markers into its folder.
fn unwritable<E: Into<std::io::Error>>(e: E) -> Error {
    io_refusal(e.into(), true)
}

/// What an error on the folder says: missing, a link, not a folder, no access, read-only, full, or another error.
fn io_refusal(e: std::io::Error, writing: bool) -> Error {
    use std::io::ErrorKind;
    match (e.kind(), e.raw_os_error()) {
        (ErrorKind::NotFound, _) => refused("folder_missing", "There is no folder at this path."),
        (_, Some(code)) if code == rustix::io::Errno::LOOP.raw_os_error() => refused(
            "folder_link",
            "The path goes through a link. Give the folder's real path.",
        ),
        (ErrorKind::NotADirectory, _) => {
            refused("not_a_folder", "The path is a file, not a folder.")
        }
        (ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem, _) if writing => refused(
            "folder_not_writable",
            "The server can't write to this folder.",
        ),
        (ErrorKind::PermissionDenied, _) => refused(
            "folder_no_access",
            "The server isn't allowed to open this folder.",
        ),
        (ErrorKind::StorageFull | ErrorKind::QuotaExceeded, _) => {
            refused("drive_full", "The drive this folder is on is full.")
        }
        _ => refused(
            "folder_io_error",
            "The folder couldn't be read or written: the drive answered with an error.",
        ),
    }
}

/// The longest a configuration change waits for work on a storage directory: its checks, and its sentinels with
/// their fsync. The API's writes do that work with no transaction open ([`Staging`]); for the
/// commands run with the server stopped the control database's write transaction is open meanwhile, so this bounds
/// how long a drive that stopped answering can hold it.
const DRIVE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Test builds only: while the file named by `SW_TEST_DRIVE_STALL` exists, hold work on a storage directory. An empty
/// file holds all of it; a file holding a path holds only the check of a directory under that path.
fn drive_hold(directory: Option<&str>) {
    #[cfg(feature = "test-fixtures")]
    if let Some(stall) = std::env::var_os("SW_TEST_DRIVE_STALL") {
        while let Ok(prefix) = fs::read_to_string(&stall) {
            let prefix = prefix.trim();
            if !prefix.is_empty() && !directory.is_some_and(|d| d.starts_with(prefix)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    #[cfg(not(feature = "test-fixtures"))]
    let _ = directory;
}

/// Run work on a storage directory on its own thread and wait at most `DRIVE_WAIT` for it. While work from an
/// earlier call is still running (a drive that stopped answering), a new call is refused at once, so at most one
/// thread ever waits on a stalled drive. Used by the commands run with the server stopped; the API's writes go through
/// [`DriveChecks::run`], whose job removes what it wrote when the write does not commit.
fn on_drive<T: Send + 'static>(
    busy: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    use std::sync::atomic::Ordering;
    if busy.swap(true, Ordering::AcqRel) {
        return Err(Error::Unavailable);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let flag = busy.clone();
    let spawned = std::thread::Builder::new()
        .name("sw-drive".into())
        .spawn(move || {
            drive_hold(None);
            let result = work();
            flag.store(false, Ordering::Release);
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        busy.store(false, Ordering::Release);
        return Err(Error::Unavailable);
    }
    rx.recv_timeout(DRIVE_WAIT)
        .map_err(|_| Error::Unavailable)?
}

/// The checks of a location's directory that need no drive: an absolute path, written plainly (no `.`, `..`,
/// repeated or trailing `/`), at least two folders deep, outside the system's own folders. The import's plan makes
/// them, so its preview refuses what the import would; [`open_dir`] makes them again before opening anything.
pub(crate) fn check_directory(directory: &str) -> Result<()> {
    let path = Path::new(directory);
    let plain = path
        .components()
        .skip(1)
        .all(|c| matches!(c, Component::Normal(_)))
        && path
            .components()
            .collect::<std::path::PathBuf>()
            .as_os_str()
            == path.as_os_str();
    if !path.is_absolute() {
        return Err(refused(
            "not_absolute",
            "The folder must be an absolute path, starting with /.",
        ));
    }
    if !plain {
        return Err(refused(
            "folder_not_plain",
            "The path must be written plainly: no . or .. parts, no repeated or trailing /.",
        ));
    }
    if path.components().count() < 3 {
        return Err(refused(
            "folder_too_shallow",
            "The folder must be at least two folders deep.",
        ));
    }
    if [
        "/System", "/bin", "/sbin", "/usr", "/dev", "/proc", "/sys", "/etc",
    ]
    .iter()
    .any(|p| path.starts_with(p))
    {
        return Err(refused(
            "system_folder",
            "The folder is inside one of the system's own folders.",
        ));
    }
    Ok(())
}

/// Opens a folder the owner names for the server's use, following no link, with the refusals a storage location's folder
/// gets. Its name may be written another way than on the drive, where the drive takes both for the same: other capitals, or
/// an accent as a letter of its own. Calls the drive, which may not answer: only for a thread that can wait.
pub fn open_folder(path: &Path) -> Result<fs::File> {
    check_directory(path.to_str().unwrap_or_default())?;
    walk(path)
}

/// The refusal for an error writing into such a folder.
pub fn unwritable_folder(e: std::io::Error) -> Error {
    unwritable(e)
}

fn open_dir(path: &Path) -> Result<fs::File> {
    check_directory(path.to_str().ok_or_else(|| {
        refused(
            "folder_not_plain",
            "The path must be written in plain text.",
        )
    })?)?;
    if path.canonicalize().map_err(unreadable)?.as_os_str() != path.as_os_str() {
        return Err(refused(
            "folder_link",
            "The path goes through a link. Give the folder's real path.",
        ));
    }
    walk(path)
}

/// Opens each folder of the path in the one before it, following no link.
fn walk(path: &Path) -> Result<fs::File> {
    let mut dir = rustix::fs::open("/", DIR, Mode::empty()).map_err(unreadable)?;
    for component in path.components().skip(1) {
        let Component::Normal(part) = component else {
            return Err(refused(
                "folder_not_plain",
                "The path must be written plainly: no . or .. parts, no repeated or trailing /.",
            ));
        };
        dir = openat(&dir, part, DIR, Mode::empty()).map_err(|e| {
            // A link is "not a folder" to some systems.
            let link = rustix::fs::statat(&dir, part, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|s| rustix::fs::FileType::from_raw_mode(s.st_mode).is_symlink());
            unreadable(if link { rustix::io::Errno::LOOP } else { e })
        })?;
    }
    if path.starts_with("/Volumes") {
        let mount = path
            .ancestors()
            .find(|p| p.parent() == Some(Path::new("/Volumes")))
            .ok_or_else(|| {
                refused(
                    "folder_too_shallow",
                    "The folder must be at least two folders deep.",
                )
            })?;
        volume_mounted(
            mount.metadata().map_err(unreadable)?.dev(),
            Path::new("/Volumes").metadata().map_err(unreadable)?.dev(),
        )?;
    }
    Ok(dir.into())
}

/// A folder under `/Volumes` whose mount folder is on the same device as `/Volumes` itself is on the system drive:
/// the drive it belongs on isn't connected.
fn volume_mounted(mount_device: u64, volumes_device: u64) -> Result<()> {
    if mount_device == volumes_device {
        return Err(refused(
            "volume_not_mounted",
            "The drive this folder belongs on isn't connected: the folder is on the system drive.",
        ));
    }
    Ok(())
}

fn marker(dir: &fs::File, name: &str) -> Result<Option<String>> {
    match openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => {
            let file = fs::File::from(fd);
            if !file.metadata().map_err(unreadable)?.is_file() {
                return Err(damaged_marker());
            }
            let mut text = String::new();
            file.take(256).read_to_string(&mut text).map_err(|e| {
                // A marker that isn't text is damaged, not an error of the drive.
                if e.kind() == std::io::ErrorKind::InvalidData {
                    damaged_marker()
                } else {
                    unreadable(e)
                }
            })?;
            Ok(Some(text))
        }
        Err(rustix::io::Errno::NOENT) => Ok(None),
        // The marker itself is a symbolic link (NOFOLLOW): damaged, while `folder_link` stays for the folder's own
        // path.
        Err(rustix::io::Errno::LOOP) => Err(damaged_marker()),
        Err(e) => Err(unreadable(e)),
    }
}

/// A marker that is there but isn't a plain text file.
fn damaged_marker() -> Error {
    refused(
        "markers_damaged",
        "The folder holds a file the server marks its locations with, but it isn't a plain file.",
    )
}

/// Write a marker unless an identical one exists. Returns whether this call created the file.
fn write_marker(dir: &fs::File, name: &str, contents: &str) -> Result<bool> {
    if let Some(existing) = marker(dir, name)? {
        return if existing == contents {
            Ok(false)
        } else {
            Err(other_location())
        };
    }
    let mut f = fs::File::from(
        openat(
            dir,
            name,
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(unwritable)?,
    );
    let written = f
        .write_all(contents.as_bytes())
        .and_then(|_| f.sync_all())
        .and_then(|_| dir.sync_all());
    if written.is_err() {
        let _ = rustix::fs::unlinkat(dir, name, rustix::fs::AtFlags::empty());
    }
    written.map_err(unwritable)?;
    Ok(true)
}

/// The refusal of a folder marked as another location's.
fn other_location() -> Error {
    refused(
        "folder_other_location",
        "The folder is marked as another storage location's.",
    )
}

/// The refusal of a new location's folder that holds something.
fn not_empty() -> Error {
    refused(
        "folder_not_empty",
        "The folder isn't empty. Choose an empty folder, or one this server used before.",
    )
}

fn empty(dir: &fs::File) -> Result<bool> {
    let mut entries = rustix::fs::Dir::read_from(dir).map_err(unreadable)?;
    for entry in &mut entries {
        if !matches!(
            entry.map_err(unreadable)?.file_name().to_bytes(),
            b"." | b".."
        ) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The name of the file that stamps a directory as location `id` of this installation; it holds the location's tag.
pub(crate) fn stamp_name(installation: &Id, id: &Id) -> String {
    format!(".sw-location-{}-{}", installation.as_str(), id.as_str())
}

/// How a write's storage registrations reach their drive.
#[derive(Clone, Copy)]
pub(crate) enum Staging<'a> {
    /// Checked and written on the drive's thread inside the transaction, waiting at most `DRIVE_WAIT`: the commands
    /// run with the server stopped, such as the images move.
    Off,
    /// A run that is rolled back: each registration only records what it would check, and nothing touches a drive.
    Planning(&'a std::cell::RefCell<Vec<Planned>>),
    /// The run after the drive work: each registration takes what was found before the transaction opened, provided
    /// its location still has the record it was checked against.
    Staged(&'a [Staged]),
}

/// What a registration needs from its directory, read from the configuration.
pub(crate) struct Planned {
    id: Id,
    path: String,
    tag: String,
    stamp: String,
    /// The location's record (device, inode and tag) when it was planned; `None` for a new location.
    record: Option<(i64, i64, String)>,
    adopt: bool,
}

/// A directory checked, and for a new location its sentinels written, before the write transaction opened. The
/// sentinels belong to the staging job, which removes them itself unless the write commits.
pub(crate) struct Staged {
    planned: Planned,
    dir: fs::File,
    dev: i64,
    ino: i64,
}

/// A storage location checked against its directory, ready to be recorded. Nothing has been written to the directory
/// yet, unless it was staged.
pub(crate) struct Registration {
    id: Id,
    path: String,
    /// `None` in a planning run.
    dir: Option<fs::File>,
    dev: i64,
    ino: i64,
    tag: String,
    stamp: String,
    /// The device and inode numbers recorded for a location seen before; `None` for a new one.
    stored: Option<(i64, i64)>,
    /// The offline move adopts this directory as the `images` location with the pictures already in it:
    /// it is registered although it is not empty.
    adopt: bool,
    /// Its sentinels were written before the transaction opened, or this is a planning run: nothing to write here.
    written: bool,
}

/// The configuration's side of a registration: the location's record, its tag and its stamp's name.
fn plan(a: &Authorized<'_>, id: &Id, value: &Value) -> Result<Planned> {
    let path = value["directory"]
        .as_str()
        .ok_or(Error::Rule("invalid_value"))?
        .to_owned();
    let stamp = stamp_name(a.installation, id);
    let record =
        a.tx.query_row(
            "SELECT dev,inode,tag FROM control_volumes WHERE location=? AND path=?",
            params![id.as_str(), path],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let tag = match &record {
        Some((_, _, tag)) => tag.clone(),
        None => {
            let digest = mac(
                a.digest_key,
                &[b"location", id.as_str().as_bytes(), path.as_bytes()],
            )?;
            digest[..16].iter().map(|b| format!("{b:02x}")).collect()
        }
    };
    Ok(Planned {
        id: id.clone(),
        path,
        tag,
        stamp,
        record,
        adopt: a.images_move.get() == super::access::ImagesMove::Adopt,
    })
}

/// Check a planned location's directory without writing to it: a known location must still carry its sentinels, a
/// new one must be empty or already stamped for this installation and location. Runs on the drive's thread.
fn check(p: &Planned) -> Result<(fs::File, i64, i64)> {
    let dir = open_dir(Path::new(&p.path))?;
    let info = dir.metadata().map_err(unreadable)?;
    let tag = &p.tag;
    if p.record.is_some() {
        // Device numbers change across reboots and replugging, so the drive is recognised by its sentinels alone.
        // A different drive mounted at the same path lacks them; a location stamp, when present, must name this tag.
        if marker(&dir, ".sw-volume")?.is_none_or(|s| s.trim() != tag)
            || marker(&dir, &format!(".sw-volume-{tag}"))?.is_none()
            || marker(&dir, &p.stamp)?.is_some_and(|s| s != *tag)
        {
            return Err(refused(
                "markers_missing",
                "The folder no longer has the files that mark it as this location's: it may be a different drive.",
            ));
        }
    } else {
        if marker(&dir, &p.stamp)?.as_deref() != Some(tag.as_str()) && !p.adopt && !empty(&dir)? {
            return Err(not_empty());
        }
        for (name, contents) in [
            (".sw-volume".to_owned(), format!("{tag}\n")),
            (format!(".sw-volume-{tag}"), String::new()),
        ] {
            if marker(&dir, &name)?.is_some_and(|m| m != contents) {
                return Err(other_location());
            }
        }
    }
    Ok((dir, info.dev() as i64, info.ino() as i64))
}

/// Write a new location's stamp and volume sentinels, returning the names this call created; on an error it removes
/// them again. Runs on the drive's thread. Once `cancelled` is set (the write it was for has already been answered)
/// it writes nothing more and fails.
fn write_sentinels(
    dir: &fs::File,
    tag: &str,
    stamp: &str,
    adopt: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let write = |name: &str, contents: &str| {
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        write_marker(dir, name, contents)
    };
    let written = (|| {
        if marker(dir, stamp)?.as_deref() != Some(tag) {
            // Checked again here: another location in the same document may have claimed this directory first.
            if !adopt && !empty(dir)? {
                return Err(not_empty());
            }
            if write(stamp, tag)? {
                names.push(stamp.to_owned());
            }
        }
        for (name, contents) in [
            (".sw-volume".to_owned(), format!("{tag}\n")),
            (format!(".sw-volume-{tag}"), String::new()),
        ] {
            if write(&name, &contents)? {
                names.push(name);
            }
        }
        Ok(())
    })();
    match written {
        Ok(()) => Ok(names),
        Err(e) => {
            remove(dir, &names);
            Err(e)
        }
    }
}

/// A write's storage checks, found by its planning run: run them with [`DriveChecks::run`], with no transaction open
/// and without holding the connection's writer.
pub struct DriveChecks {
    planned: Vec<Planned>,
    drive: Arc<AtomicBool>,
}

/// Directories checked, and new locations' sentinels written, by a staging job that is still waiting for the write's
/// verdict. The job owns the sentinels it wrote: unless [`CheckedDrives::committed`] is called, it removes them itself,
/// on its own thread, once this is dropped.
pub struct CheckedDrives {
    staged: Vec<Staged>,
    verdict: Option<SyncSender<bool>>,
}

impl DriveChecks {
    pub(crate) fn new(planned: Vec<Planned>, drive: Arc<AtomicBool>) -> Self {
        Self { planned, drive }
    }

    /// Check each planned directory and write a new location's sentinels, on one job thread, waiting at most
    /// `DRIVE_WAIT` in all, including for an earlier write's job on the drive to finish. The job writes nothing new
    /// once this call has given up, and whenever it finishes without the write committing (an error, a timeout, a
    /// refusal or rollback of the second write) it removes every sentinel it wrote.
    pub fn run(self) -> Result<CheckedDrives> {
        let Self { planned, drive } = self;
        let deadline = Instant::now() + DRIVE_WAIT;
        // One job on the drives at a time: a later write waits for an earlier one's job within its own bound.
        while drive.swap(true, Ordering::AcqRel) {
            if Instant::now() >= deadline {
                return Err(Error::Unavailable);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let (answer, answered) = sync_channel(1);
        let (verdict, decided) = sync_channel::<bool>(1);
        let (busy, stop) = (drive.clone(), cancelled.clone());
        let spawned = std::thread::Builder::new()
            .name("sw-drive".into())
            .spawn(move || {
                let mut created = Vec::new();
                let checked = staging_job(planned, &stop, &mut created);
                let ok = checked.is_ok();
                // Sent into a buffer of one, so this never blocks; it fails when the caller has already given up.
                let committed = answer.send(checked).is_ok() && ok && decided.recv() == Ok(true);
                if !committed {
                    for (dir, names) in &created {
                        remove(dir, names);
                    }
                }
                busy.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            drive.store(false, Ordering::Release);
            return Err(Error::Unavailable);
        }
        match answered.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(checked) => Ok(CheckedDrives {
                staged: checked?,
                verdict: Some(verdict),
            }),
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                Err(Error::Unavailable)
            }
        }
    }
}

impl CheckedDrives {
    pub(crate) fn staged(&self) -> &[Staged] {
        &self.staged
    }

    /// The write committed: the job keeps its sentinels.
    pub(crate) fn committed(mut self) {
        if let Some(verdict) = self.verdict.take() {
            let _ = verdict.send(true);
        }
    }
}

/// The staging job's work: each planned directory in turn, recording in `created` every sentinel it wrote.
fn staging_job(
    planned: Vec<Planned>,
    cancelled: &AtomicBool,
    created: &mut Vec<(fs::File, Vec<String>)>,
) -> Result<Vec<Staged>> {
    let mut staged = Vec::new();
    for p in planned {
        drive_hold(Some(&p.path));
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let (dir, dev, ino) = check(&p)?;
        if p.record.is_none() {
            let names = write_sentinels(&dir, &p.tag, &p.stamp, p.adopt, cancelled)?;
            if !names.is_empty() {
                match dir.try_clone() {
                    Ok(owned) => created.push((owned, names)),
                    Err(e) => {
                        remove(&dir, &names);
                        return Err(unreadable(e));
                    }
                }
            }
        }
        staged.push(Staged {
            planned: p,
            dir,
            dev,
            ino,
        });
    }
    Ok(staged)
}

/// The answer when a location's record changed between its check and the write.
fn changed() -> Error {
    Error::Detail {
        code: "conflict",
        message: "The storage configuration changed while the location's directory was being checked. Nothing \
                  changed; try again."
            .into(),
        field: None,
    }
}

/// Check a location's directory without writing to it, or take the check made before the transaction opened.
pub(crate) fn prepare(a: &Authorized<'_>, id: &Id, value: &Value) -> Result<Registration> {
    let p = plan(a, id, value)?;
    let registration = |dir, dev, ino, written| Registration {
        id: p.id.clone(),
        path: p.path.clone(),
        dir,
        dev,
        ino,
        tag: p.tag.clone(),
        stamp: p.stamp.clone(),
        stored: p.record.as_ref().map(|(dev, ino, _)| (*dev, *ino)),
        adopt: p.adopt,
        written,
    };
    match a.staging {
        Staging::Planning(planned) => {
            let r = registration(None, 0, 0, true);
            planned.borrow_mut().push(p);
            Ok(r)
        }
        Staging::Staged(staged) => {
            // Checked inside the transaction: the location must still have the record its directory was checked
            // against.
            let s = staged
                .iter()
                .find(|s| s.planned.id == p.id && s.planned.path == p.path)
                .filter(|s| s.planned.record == p.record && s.planned.tag == p.tag)
                .ok_or_else(changed)?;
            let dir = s.dir.try_clone().map_err(unreadable)?;
            Ok(registration(Some(dir), s.dev, s.ino, true))
        }
        Staging::Off => {
            let (dir, dev, ino) = {
                let planned = Planned {
                    id: p.id.clone(),
                    path: p.path.clone(),
                    tag: p.tag.clone(),
                    stamp: p.stamp.clone(),
                    record: p.record.clone(),
                    adopt: p.adopt,
                };
                on_drive(a.drive, move || check(&planned))?
            };
            Ok(registration(Some(dir), dev, ino, false))
        }
    }
}

impl Registration {
    fn write_into(&self, a: &Authorized<'_>, created: &mut Vec<String>) -> Result<()> {
        let Some(stored) = self.stored else {
            return self.write_new(a, created);
        };
        // Refresh the informational numbers, including the -1 an offline migration leaves for an unplugged drive.
        if self.dir.is_some() && stored != (self.dev, self.ino) {
            a.tx.execute(
                "UPDATE control_volumes SET dev=?,inode=? WHERE location=?",
                params![self.dev, self.ino, self.id.as_str()],
            )?;
        }
        Ok(())
    }

    fn write_new(&self, a: &Authorized<'_>, created: &mut Vec<String>) -> Result<()> {
        if !self.written {
            let (tag, stamp, adopt) = (self.tag.clone(), self.stamp.clone(), self.adopt);
            let dir = self
                .dir
                .as_ref()
                .ok_or(Error::Unavailable)?
                .try_clone()
                .map_err(unreadable)?;
            created.extend(on_drive(a.drive, move || {
                write_sentinels(&dir, &tag, &stamp, adopt, &AtomicBool::new(false))
            })?);
        }
        a.tx.execute(
            "INSERT OR REPLACE INTO control_volumes VALUES(?,?,?,?,?)",
            params![self.id.as_str(), self.path, self.dev, self.ino, &self.tag],
        )?;
        Ok(())
    }
}

/// Record prepared locations and write their sentinels. If any step fails, every file these calls created is removed again.
pub(crate) fn write_all(a: &Authorized<'_>, locations: &[Registration]) -> Result<()> {
    let mut created: Vec<(&Registration, Vec<String>)> = Vec::new();
    for location in locations {
        let mut names = Vec::new();
        let result = location.write_into(a, &mut names);
        created.push((location, names));
        if let Err(e) = result {
            // Best effort, on the drive thread: a drive that stopped answering keeps what it has.
            let created: Vec<_> = created
                .into_iter()
                .filter(|(_, names)| !names.is_empty())
                .filter_map(|(l, names)| Some((l.dir.as_ref()?.try_clone().ok()?, names)))
                .collect();
            if !created.is_empty() {
                let _ = on_drive(a.drive, move || {
                    for (dir, names) in &created {
                        remove(dir, names);
                    }
                    Ok(())
                });
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Remove sentinels this installation created in `dir`, then sync the directory.
fn remove(dir: &fs::File, names: &[String]) {
    for name in names {
        let _ = rustix::fs::unlinkat(dir, name.as_str(), rustix::fs::AtFlags::empty());
    }
    let _ = dir.sync_all();
}

pub(crate) fn register(a: &Authorized<'_>, id: &Id, value: &Value) -> Result<()> {
    write_all(a, &[prepare(a, id, value)?])
}

#[cfg(test)]
mod reason_tests {
    use super::*;

    fn reason(e: Error) -> (&'static str, Option<String>) {
        match e {
            Error::Invalid { reason, field, .. } => (reason, field),
            other => panic!("not a reasoned refusal: {other:?}"),
        }
    }

    /// The reasons no test can reach on a real drive without root or filling one, from
    /// injected errors and devices.
    #[test]
    fn the_reasons_of_a_drive_that_isnt_there_is_full_or_errs() {
        use std::io::{Error as IoError, ErrorKind};
        let directory = Some("directory".to_owned());
        // A folder under /Volumes on the system drive's device.
        assert_eq!(
            reason(volume_mounted(7, 7).unwrap_err()),
            ("volume_not_mounted", directory.clone())
        );
        assert!(volume_mounted(8, 7).is_ok());
        // A full drive, reading or writing; a quota counts as full.
        for writing in [false, true] {
            assert_eq!(
                reason(io_refusal(IoError::from(ErrorKind::StorageFull), writing)),
                ("drive_full", directory.clone())
            );
            assert_eq!(
                reason(io_refusal(IoError::from(ErrorKind::QuotaExceeded), writing)),
                ("drive_full", directory.clone())
            );
            // Any other error of the drive.
            assert_eq!(
                reason(io_refusal(
                    IoError::from_raw_os_error(rustix::io::Errno::IO.raw_os_error()),
                    writing
                )),
                ("folder_io_error", directory.clone())
            );
            assert_eq!(
                reason(io_refusal(IoError::from(ErrorKind::TimedOut), writing)),
                ("folder_io_error", directory.clone())
            );
        }
        // The same through the error types the folder checks get.
        assert_eq!(
            reason(unwritable(rustix::io::Errno::NOSPC)),
            ("drive_full", directory.clone())
        );
        assert_eq!(
            reason(unreadable(rustix::io::Errno::IO)),
            ("folder_io_error", directory)
        );
    }
}
