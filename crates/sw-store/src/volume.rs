//! Bind an archive to a marker on its intended volume. A bare mount point is never writable.
use crate::{Error, Result};
use rustix::{
    fd::OwnedFd,
    fs::{Mode, OFlags, openat},
};
use std::ffi::OsStr;
use std::sync::atomic::AtomicBool;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Identity of a specifically initialized footage directory.
#[derive(Clone)]
pub struct VolumeId(String);
impl VolumeId {
    /// Restore the opaque identifier kept in the configuration database.
    pub fn parse(value: &str) -> Result<Self> {
        ensure!(
            value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid footage volume identifier"
        );
        Ok(Self(value.into()))
    }
    /// Value suitable for persistence across service restarts.
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Check whether the expected volume is mounted at this directory.
    pub fn is_present(&self, root: &Path) -> bool {
        self.open_root(root).is_ok()
    }
    /// The directory at `root`, opened and found holding this volume's marker through that same descriptor, for
    /// reading its space and identity ([`crate::drive::space`], [`crate::drive::identity`]). Calls the drive:
    /// only for a drive's prober.
    pub fn open_verified(&self, root: &Path) -> std::io::Result<OwnedFd> {
        self.open_root(root)
    }
    fn open_root(&self, root: &Path) -> std::io::Result<OwnedFd> {
        let dir = open_root(root)?;
        regular_file(&dir, &format!(".sw-volume-{}", self.0))?;
        Ok(dir)
    }
    #[cfg(test)]
    pub(crate) fn marker(&self, root: &Path) -> PathBuf {
        root.join(format!(".sw-volume-{}", self.0))
    }
}
/// Initialize an existing dedicated directory, or read its existing identity.
pub fn initialize(root: &Path) -> Result<VolumeId> {
    use rustix::fs::{AtFlags, linkat, unlinkat};
    let dir = open_root(root)?;
    let read_id = || -> Result<VolumeId> {
        let mut text = String::new();
        regular_file(&dir, ".sw-volume")?
            .take(65)
            .read_to_string(&mut text)?;
        VolumeId::parse(text.trim())
    };
    let id = match read_id() {
        Ok(id) => id,
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut bytes = [0u8; 16];
            getrandom::getrandom(&mut bytes)
                .map_err(|_| Error::State("volume identifier unavailable"))?;
            let id = VolumeId(format!("{:032x}", u128::from_ne_bytes(bytes)));
            let temp = format!(".sw-init-{}", id.as_str());
            let mut file = fs::File::from(
                openat(
                    &dir,
                    temp.as_str(),
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                    Mode::from_bits_truncate(0o640),
                )
                .map_err(std::io::Error::from)?,
            );
            let published = (|| -> Result<VolumeId> {
                writeln!(file, "{}", id.as_str())?;
                file.sync_all()?;
                match linkat(&dir, temp.as_str(), &dir, ".sw-volume", AtFlags::empty()) {
                    Ok(()) => Ok(id),
                    Err(rustix::io::Errno::EXIST) => read_id(),
                    Err(e) => Err(std::io::Error::from(e).into()),
                }
            })();
            unlinkat(&dir, temp.as_str(), AtFlags::empty()).map_err(std::io::Error::from)?;
            published?
        }
        Err(e) => return Err(e),
    };
    let tag = format!(".sw-volume-{}", id.as_str());
    match openat(
        &dir,
        tag.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o640),
    ) {
        Ok(_) => {}
        Err(rustix::io::Errno::EXIST) => {
            regular_file(&dir, &tag)?;
        }
        Err(e) => return Err(std::io::Error::from(e).into()),
    }
    Ok(id)
}

fn open_root(path: &Path) -> std::io::Result<OwnedFd> {
    #[cfg(any(test, feature = "test-fixtures"))]
    stall(path);
    let normalized: PathBuf = path.components().collect();
    Ok(rustix::fs::open(normalized, DIR_FLAGS, Mode::empty())?)
}

/// Test builds only (`test-fixtures`): a footage drive that does not answer. While the file `SW_TEST_FOOTAGE_STALL`
/// names exists, every call on a footage directory waits (on every directory while the file is empty, or only on those
/// under the path it holds, so one location can stall while another answers): opening it (and with it every marker read, free-space
/// measure, segment creation, removal, quarantine and listing, which all start there) and every write to an open
/// segment. The server must not wait on it anywhere but on the threads that make those calls. The crate's own
/// tests stall one root at a time instead ([`stalled`]), so tests running beside them are not held. With
/// `SW_TEST_DRIVE_DELAY_MS` set, the drive is slow instead of stuck: while the file exists each such
/// call waits that long once, and then goes on. A release build has neither this nor its calls.
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn stall(path: &Path) {
    #[cfg(feature = "test-fixtures")]
    if let Some(stall) = std::env::var_os("SW_TEST_FOOTAGE_STALL") {
        let delay = std::env::var("SW_TEST_DRIVE_DELAY_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .map(std::time::Duration::from_millis);
        while let Ok(only) = fs::read_to_string(&stall) {
            let only = only.trim();
            if !only.is_empty() && !path.starts_with(only) {
                break;
            }
            if let Some(delay) = delay {
                std::thread::sleep(delay);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    #[cfg(test)]
    if let Ok(mut touched) = TOUCHED.lock() {
        touched.push(path.to_path_buf());
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    while STALLED
        .lock()
        .is_ok_and(|roots| roots.iter().any(|root| path.starts_with(root)))
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
static STALLED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Unit tests: every path a call on a footage directory was made for.
#[cfg(test)]
static TOUCHED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Unit tests: forget the calls made under `root` so far.
#[cfg(test)]
pub(crate) fn forget_touches(root: &Path) {
    if let Ok(mut paths) = TOUCHED.lock() {
        paths.retain(|p| !p.starts_with(root));
    }
}

/// Unit tests: whether any call on a footage directory has been made under `root`.
#[cfg(test)]
pub(crate) fn touched(root: &Path) -> bool {
    TOUCHED
        .lock()
        .is_ok_and(|paths| paths.iter().any(|p| p.starts_with(root)))
}

/// Tests and `test-fixtures`: calls on `root` wait as [`stall`] describes until the returned guard drops.
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn stalled(root: &Path) -> impl Drop {
    struct Unstall(PathBuf);
    impl Drop for Unstall {
        fn drop(&mut self) {
            if let Ok(mut roots) = STALLED.lock() {
                roots.retain(|r| r != &self.0);
            }
        }
    }
    STALLED.lock().unwrap().push(root.to_path_buf());
    Unstall(root.to_path_buf())
}

fn regular_file(dir: &OwnedFd, name: &str) -> std::io::Result<fs::File> {
    let file = fs::File::from(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Opens `parent`'s child directory `name`; with `create`, a deletion mark checked just before it is made when missing.
fn child_directory(
    parent: &OwnedFd,
    name: &OsStr,
    create: Option<&AtomicBool>,
) -> std::io::Result<OwnedFd> {
    match openat(parent, name, DIR_FLAGS, Mode::empty()) {
        Err(rustix::io::Errno::NOENT) if create.is_some() => {
            if let Some(deleted) = create {
                refuse_if_deleted(deleted)?;
            }
            match rustix::fs::mkdirat(parent, name, Mode::from_bits_truncate(0o750)) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
            Ok(openat(parent, name, DIR_FLAGS, Mode::empty())?)
        }
        result => Ok(result?),
    }
}

#[cfg(test)]
thread_local! {pub(crate) static SEGMENT_OPENS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};}
impl crate::Config {
    pub(crate) fn verified_root(&self) -> std::io::Result<OwnedFd> {
        self.volume
            .as_ref()
            .ok_or(std::io::ErrorKind::NotFound)?
            .open_root(&self.root)
    }

    pub(crate) fn volume_space(&self) -> std::io::Result<(u64, u64)> {
        #[cfg(test)]
        if let Some(simulated) = crate::store::holds::space() {
            return Ok(simulated);
        }
        space_at(&self.verified_root()?)
    }

    // Walk from an opened, verified volume directory. A detach between the marker
    // check and mkdir/open cannot redirect the write onto the system disk. `create` makes missing directories, each
    // only while the location's deletion mark is clear.
    fn segment_parent(
        &self,
        relative: &Path,
        create: Option<&AtomicBool>,
        quarantine: bool,
    ) -> std::io::Result<(OwnedFd, std::ffi::OsString)> {
        let mut parent = self.verified_root()?;
        let mut parts = relative.components();
        let Some(std::path::Component::Normal(name)) = parts.next_back() else {
            return Err(std::io::ErrorKind::InvalidInput.into());
        };
        let ours = |x: &OsStr| x == "mp4" || x == "m4a";
        if parts.clone().count() != 3 || !Path::new(name).extension().is_some_and(ours) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        if quarantine {
            parent = child_directory(&parent, OsStr::new("quarantine"), create)?;
        }
        for part in parts {
            let std::path::Component::Normal(dir) = part else {
                return Err(std::io::ErrorKind::InvalidInput.into());
            };
            parent = child_directory(&parent, dir, create)?;
        }
        Ok((parent, name.into()))
    }

    pub(crate) fn create_segment(
        &self,
        relative: &Path,
        init: &[u8],
        deleted: &AtomicBool,
    ) -> std::io::Result<fs::File> {
        use rustix::fs::{AtFlags, Mode, OFlags, openat, unlinkat};
        let (dir, name) = self.segment_parent(relative, Some(deleted), false)?;
        refuse_if_deleted(deleted)?;
        let fd = openat(
            &dir,
            &name,
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::EXCL
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o640),
        )?;
        let mut file = fs::File::from(fd);
        // A mark that landed while the file was created leaves it empty: nothing new starts after it.
        refuse_if_deleted(deleted)?;
        if let Err(e) = file.write_all(init) {
            let _ = unlinkat(dir, name, AtFlags::empty());
            return Err(e);
        }
        Ok(file)
    }

    pub(crate) fn open_segment(
        &self,
        relative: &Path,
        writable: bool,
    ) -> std::io::Result<fs::File> {
        #[cfg(test)]
        SEGMENT_OPENS.set(SEGMENT_OPENS.get() + 1);
        let (dir, name) = self.segment_parent(relative, None, false)?;
        let mode = if writable {
            OFlags::RDWR
        } else {
            OFlags::RDONLY
        };
        Ok(fs::File::from(openat(
            dir,
            name,
            mode | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }

    pub(crate) fn quarantine_segment(
        &self,
        relative: &Path,
        deleted: &AtomicBool,
    ) -> std::io::Result<()> {
        let (source, name) = self.segment_parent(relative, None, false)?;
        let (destination, _) = self.segment_parent(relative, Some(deleted), true)?;
        refuse_if_deleted(deleted)?;
        let mut target = PathBuf::from(&name);
        for suffix in 1u64.. {
            match rustix::fs::renameat_with(
                &source,
                &name,
                &destination,
                &target,
                rustix::fs::RenameFlags::NOREPLACE,
            ) {
                Err(rustix::io::Errno::EXIST) => {
                    let kind = relative.extension().and_then(OsStr::to_str);
                    let kind = kind.unwrap_or("mp4");
                    target = Path::new(&name).with_extension(format!("{suffix}.{kind}"));
                }
                result => return Ok(result?),
            }
        }
        Err(std::io::Error::other("quarantine name space exhausted"))
    }

    /// Whether a file of this name was set aside as damaged.
    pub(crate) fn is_quarantined(&self, relative: &Path) -> std::io::Result<bool> {
        let there = self
            .segment_parent(relative, None, true)
            .and_then(|(dir, name)| regular_file(&dir, name.to_str().unwrap_or_default()));
        match there {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Deletes a camera's damaged files of sound from before a time.
    pub(crate) fn delete_quarantined_sound(
        &self,
        camera: &str,
        before: i64,
        deleted: &AtomicBool,
    ) -> std::io::Result<()> {
        use rustix::fs::{AtFlags, Dir, unlinkat};
        let open = |parent: &OwnedFd, name: &OsStr| match child_directory(parent, name, None) {
            Ok(dir) => Ok(Some(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => Ok(None),
            Err(e) => Err(e),
        };
        let names = |dir: &OwnedFd| -> std::io::Result<Vec<String>> {
            let mut names = vec![];
            for entry in Dir::read_from(dir)? {
                names.extend(entry?.file_name().to_str().map(str::to_owned));
            }
            Ok(names)
        };
        let root = self.verified_root()?;
        let Some(quarantine) = open(&root, OsStr::new("quarantine"))? else {
            return Ok(());
        };
        let Some(camera) = open(&quarantine, OsStr::new(camera))? else {
            return Ok(());
        };
        for kind in ["main", "sub"] {
            let Some(kind) = open(&camera, OsStr::new(kind))? else {
                continue;
            };
            for day in names(&kind)?.iter().filter(|n| !n.starts_with('.')) {
                let Some(day) = open(&kind, OsStr::new(day))? else {
                    continue;
                };
                for name in names(&day)?.iter().filter(|n| n.ends_with(".m4a")) {
                    let wall = name.split('_').next().and_then(|w| w.parse::<i64>().ok());
                    if wall.is_some_and(|wall| wall < before) {
                        refuse_if_deleted(deleted)?;
                        unlinkat(&day, name.as_str(), AtFlags::empty())?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn remove_segment(
        &self,
        relative: &Path,
        deleted: &AtomicBool,
    ) -> std::io::Result<()> {
        let (dir, name) = self.segment_parent(relative, None, false)?;
        refuse_if_deleted(deleted)?;
        Ok(rustix::fs::unlinkat(
            dir,
            name,
            rustix::fs::AtFlags::empty(),
        )?)
    }
}

/// The free and total bytes of the filesystem holding the opened directory `root`.
pub(crate) fn space_at(root: &OwnedFd) -> std::io::Result<(u64, u64)> {
    crate::drive::space(root)
}

/// A deleted location's archive writes and unlinks nothing more: checked immediately before every
/// write, truncation, directory creation, rename and unlink. A call already in the system when the
/// mark lands may finish; nothing new starts after it.
pub(crate) fn refuse_if_deleted(deleted: &AtomicBool) -> std::io::Result<()> {
    if deleted.load(std::sync::atomic::Ordering::Acquire) {
        return Err(std::io::Error::other(
            "the location was deleted: nothing more is written or removed on it",
        ));
    }
    Ok(())
}

// Recovery never traverses a symlink or parent reference, including a path recovered from SQLite.
pub(crate) fn check_directories(root: &Path, dir: &Path) -> Result<()> {
    let mut parent = root.to_path_buf();
    for part in dir.strip_prefix(root)?.components() {
        let std::path::Component::Normal(name) = part else {
            return Err(Error::State("invalid archive directory"));
        };
        parent.push(name);
        match parent.symlink_metadata() {
            Ok(m) => ensure!(m.is_dir(), "archive directory replaced by a non-directory"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
