//! The folder the server makes for itself inside the one the owner chose, and everything done in it.
//!
//! - It is told by its mark: a file holding a random ID that only this server's `backup.sqlite` knows. A folder with the
//!   same name and another mark, or none, is somebody else's, and the server makes itself another beside it.
//! - It is opened once for a turn, and everything is reached from that open folder, never through a link. A disk that goes
//!   away in the middle can't lead a write to another disk mounted at the same path, or to an empty mount point.
//! - A copy is written into a hidden folder first, each file flushed, and that folder then gets its name. It never takes
//!   a name that is in use.
//! - A file is deleted only when it is the one the server wrote: at its place, a plain file, with the size and the
//!   contents recorded.
use crate::{Fault, queue::Made, queue::StoredFile};
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, openat},
    io::Errno,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

/// What the server calls its folder, with a number behind it when that is taken.
pub const NAME: &str = "Spywake Backup";
/// The file that says whose the folder is.
const MARK: &str = ".spywake-backup.json";
/// The file for whoever finds the folder.
const READ_ME: &str = "Read me.txt";
const READ_ME_TEXT: &str = "Spywake keeps copies of your cameras' events here, in case the computer it records on is stolen or its disk fails.

There is a folder for each day, and in it one for each event with its video, its pictures and details.json, which says when and where it was and what was seen. They are ordinary files: open or copy them as you like.

Spywake deletes old copies by itself. It only deletes files it wrote and that haven't been changed. Files of your own are left alone.
";
/// What a copy being written is called.
const DRAFT: &str = ".copying-";
/// The file with the event's data. It is written last and deleted last.
pub const DETAILS: &str = "details.json";
/// How many names are tried before giving up.
const NAMES: u32 = 99;

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// What the mark holds.
#[derive(serde::Serialize, serde::Deserialize)]
struct Mark {
    /// The version of how the folder is laid out.
    spywake_backup: u32,
    /// Random, one for each folder.
    id: String,
    /// The installation that made it.
    server: String,
}

fn open_dir(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, Errno> {
    openat(parent, name, DIRECTORY, Mode::empty())
}

fn open_file(dir: &OwnedFd, name: &str) -> io::Result<File> {
    Ok(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

fn new_file(dir: &OwnedFd, name: &str) -> io::Result<File> {
    Ok(openat(
        dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o644),
    )?
    .into())
}

fn new_dir(parent: &OwnedFd, name: &str) -> Result<(), Errno> {
    rustix::fs::mkdirat(parent, name, Mode::from_bits_truncate(0o755))
}

/// Puts a file's bytes on the disk. Network drives often know only the ordinary flush, not the Mac's full one.
fn flush(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Err(e) if unsupported(&e) => match rustix::fs::fsync(file).map_err(io::Error::from) {
            Err(e) if unsupported(&e) => Ok(()),
            other => other,
        },
        other => other,
    }
}

fn unsupported(e: &io::Error) -> bool {
    [
        Errno::NOTSUP,
        Errno::OPNOTSUPP,
        Errno::INVAL,
        Errno::NOTTY,
        Errno::NOSYS,
    ]
    .iter()
    .any(|errno| e.raw_os_error() == Some(errno.raw_os_error()))
}

/// Puts a folder's entries on the disk, where the disk can do that for a folder.
fn flush_dir(dir: &OwnedFd) {
    let _ = rustix::fs::fsync(dir);
}

/// Gives `from` the name `to` unless something has it. `Ok(false)` when something does.
fn rename_new(from: &OwnedFd, name: &str, to: &OwnedFd, new: &str) -> io::Result<bool> {
    match rustix::fs::renameat_with(from, name, to, new, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(true),
        Err(Errno::EXIST | Errno::NOTEMPTY) => Ok(false),
        // Network drives often can't do both at once: look first. Nothing but the server writes in its folder.
        Err(e) if unsupported(&e.into()) => {
            match rustix::fs::statat(to, new, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => Ok(false),
                Err(Errno::NOENT) => match rustix::fs::renameat(from, name, to, new) {
                    Ok(()) => Ok(true),
                    Err(Errno::EXIST | Errno::NOTEMPTY) => Ok(false),
                    Err(e) => Err(e.into()),
                },
                Err(e) => Err(e.into()),
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// `name`, then `name 2`, `name 3` and so on.
fn numbered(name: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(name.to_owned()).chain((2..=NAMES).map(move |n| format!("{name} {n}")))
}

/// The folder's mark, when it has one. An error is the disk's: it says nothing about whose the folder is.
fn mark_of(dir: &OwnedFd) -> io::Result<Option<Mark>> {
    let file = match open_file(dir, MARK) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(Errno::LOOP.raw_os_error()) => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut text = vec![];
    file.take(1024).read_to_end(&mut text)?;
    Ok(serde_json::from_slice(&text).ok())
}

/// The folder the owner chose, opened. It may not be there, and then it isn't connected.
pub struct Chosen {
    dir: OwnedFd,
    path: String,
    on_system: bool,
}

/// Where a disk that isn't connected leaves its folder behind on Linux.
const MOUNTS: [&str; 3] = ["/mnt", "/media", "/run/media"];

fn device(dir: &OwnedFd) -> Result<u64, Errno> {
    Ok(rustix::fs::fstat(dir)?.st_dev as u64)
}

/// The folders disks are mounted on, by `/etc/fstab`. One that shows a folder of the same disk elsewhere isn't a disk's.
fn mount_points(fstab: &str) -> Vec<PathBuf> {
    fstab
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (what, on) = (fields.next()?, fields.next()?);
            let options = fields.nth(1).unwrap_or_default();
            let bound = options.split(',').any(|o| o == "bind" || o == "rbind");
            (!what.starts_with('#') && on.starts_with('/') && on != "/" && !bound)
                .then(|| on.replace("\\040", " ").into())
        })
        .collect()
}

/// Whether the last of `folders` is on a disk that isn't mounted: what is there is the folder it is mounted on. They are each
/// folder of a path from `/` down, with its device.
fn unmounted(folders: &[(PathBuf, u64)], mount_points: &[PathBuf]) -> bool {
    let (Some((_, root)), Some((path, device))) = (folders.first(), folders.last()) else {
        return false;
    };
    // `at` is on the same disk as the folder it is in.
    let empty = |at: &Path| {
        let n = folders.iter().position(|(folder, _)| folder == at);
        n.is_some_and(|n| n > 0 && folders[n].1 == folders[n - 1].1)
    };
    let volume = folders.get(2).filter(|_| path.starts_with("/Volumes"));
    volume.is_some_and(|(at, _)| empty(at))
        || (device == root && MOUNTS.iter().any(|m| path.starts_with(m)))
        || mount_points.iter().any(|at| empty(at))
}

impl Chosen {
    /// Opens it from `/` down, following no link, however its name is written on a disk that takes `Café` and `café` for the
    /// same. Waits for the disk.
    pub fn open(path: &str) -> Result<Chosen, Fault> {
        let missing = |e: Errno| match e {
            Errno::NOENT | Errno::NOTDIR | Errno::LOOP => Fault::NotConnected,
            e => e.into(),
        };
        let mut dir = rustix::fs::open("/", DIRECTORY, Mode::empty())?;
        let mut at = PathBuf::from("/");
        let mut folders = vec![(at.clone(), device(&dir)?)];
        for part in Path::new(path).components().skip(1) {
            let Component::Normal(name) = part else {
                return Err(Fault::NotConnected);
            };
            dir = open_dir(&dir, name).map_err(missing)?;
            at.push(name);
            folders.push((at.clone(), device(&dir)?));
        }
        let fstab = std::fs::read_to_string("/etc/fstab").unwrap_or_default();
        if unmounted(&folders, &mount_points(&fstab)) {
            return Err(Fault::NotConnected);
        }
        let here = device(&dir)?;
        let data = rustix::fs::stat("/System/Volumes/Data").map(|s| s.st_dev as u64);
        Ok(Chosen {
            dir,
            path: path.into(),
            on_system: here == folders[0].1 || data == Ok(here),
        })
    }

    /// The open folder.
    pub fn dir(&self) -> &OwnedFd {
        &self.dir
    }

    /// Whether it is on the disk the computer starts from: what is left of a mount point without its disk is.
    pub fn on_system(&self) -> bool {
        self.on_system
    }

    /// Whether files can be added, read and deleted here: does so with one of its own.
    pub fn try_out(&self) -> io::Result<()> {
        let name = format!(".spywake-check-{}", random()?);
        let mut file = new_file(&self.dir, &name)?;
        let tried = file.write_all(b"Spywake").and_then(|()| flush(&file));
        drop(file);
        let tried = tried.and_then(|()| {
            let mut text = String::new();
            open_file(&self.dir, &name)?.read_to_string(&mut text)?;
            if text == "Spywake" {
                Ok(())
            } else {
                Err(io::Error::other("a file came back different"))
            }
        });
        rustix::fs::unlinkat(&self.dir, &name, AtFlags::empty())?;
        tried
    }

    /// Makes the server's folder here, or takes one it `knows` by its mark. Returns what to record of it.
    pub fn make(
        &self,
        server: &str,
        knows: &dyn Fn(&str) -> rusqlite::Result<bool>,
    ) -> Result<Made, Fault> {
        let made = |name: String, mark: String| Made {
            mark,
            parent: self.path.clone(),
            name,
            on_system: self.on_system,
        };
        let mut free = None;
        for name in numbered(NAME) {
            match open_dir(&self.dir, OsStr::new(&name)) {
                Ok(dir) => {
                    match mark_of(&dir) {
                        Ok(Some(mark)) if knows(&mark.id)? => return Ok(made(name, mark.id)),
                        Ok(_) => {}
                        // Another's, which this server may not read.
                        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(Errno::NOENT) => {
                    free = Some(name);
                    break;
                }
                // A file or a link has the name.
                Err(Errno::NOTDIR | Errno::LOOP) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let id = random()?;
        let draft = format!(".spywake-new-{id}");
        new_dir(&self.dir, &draft)?;
        let placed = self.fill_and_name(&draft, &id, server, free);
        if placed.is_err() {
            // Nobody else can have put anything there.
            if let Ok(dir) = open_dir(&self.dir, OsStr::new(&draft)) {
                for name in [MARK, READ_ME] {
                    let _ = rustix::fs::unlinkat(&dir, name, AtFlags::empty());
                }
                let _ = rustix::fs::unlinkat(&self.dir, &draft, AtFlags::REMOVEDIR);
            }
        }
        Ok(made(placed?, id))
    }

    fn fill_and_name(
        &self,
        draft: &str,
        id: &str,
        server: &str,
        free: Option<String>,
    ) -> Result<String, Fault> {
        let dir = open_dir(&self.dir, OsStr::new(draft))?;
        let mark = Mark {
            spywake_backup: 1,
            id: id.into(),
            server: server.into(),
        };
        let mark = serde_json::to_vec(&mark).map_err(io::Error::from)?;
        for (name, text) in [(MARK, mark.as_slice()), (READ_ME, READ_ME_TEXT.as_bytes())] {
            let mut file = new_file(&dir, name)?;
            file.write_all(text)?;
            flush(&file)?;
        }
        flush_dir(&dir);
        for name in free.into_iter().chain(numbered(NAME)) {
            if rename_new(&self.dir, draft, &self.dir, &name)? {
                flush_dir(&self.dir);
                return Ok(name);
            }
        }
        Err(Fault::Disk(io::Error::other("every name is taken")))
    }
}

fn random() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no randomness"))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The server's own folder, open and found holding its mark.
pub struct Folder {
    dir: OwnedFd,
}

impl Folder {
    /// Opens the folder `made` at a place.
    pub fn open(chosen: &Chosen, made: &Made) -> Result<Folder, Fault> {
        let dir = match open_dir(&chosen.dir, OsStr::new(&made.name)) {
            Ok(dir) => dir,
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Err(Fault::FolderGone),
            Err(e) => return Err(e.into()),
        };
        match mark_of(&dir)? {
            Some(mark) if mark.id == made.mark => Ok(Folder { dir }),
            _ => Err(Fault::FolderGone),
        }
    }

    /// Free and total bytes of the disk.
    pub fn space(&self) -> io::Result<(u64, u64)> {
        sw_store::drive::space(&self.dir)
    }

    /// Starts writing the copy of `event`, after removing what an earlier try of it left.
    pub fn draft(&self, event: &str) -> Result<Draft<'_>, Fault> {
        let name = format!("{DRAFT}{event}");
        self.discard(event)?;
        new_dir(&self.dir, &name)?;
        Ok(Draft {
            dir: open_dir(&self.dir, OsStr::new(&name))?,
            root: self,
            name,
            files: vec![],
            writing: None,
        })
    }

    /// Removes what a try at copying `event` left behind.
    pub fn discard(&self, event: &str) -> Result<(), Fault> {
        let name = format!("{DRAFT}{event}");
        let dir = match open_dir(&self.dir, OsStr::new(&name)) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        // Nothing with this name is made by anyone but the server, which puts only plain files in it.
        for entry in Dir::read_from(&dir)? {
            let entry = entry?;
            if !matches!(entry.file_name().to_bytes(), b"." | b"..")
                && entry.file_type() != FileType::Directory
            {
                match rustix::fs::unlinkat(&dir, entry.file_name(), AtFlags::empty()) {
                    // A Mac's companion file (`._name`) on a disk that isn't the Mac's own goes with its file.
                    Ok(()) | Err(Errno::NOENT) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(rustix::fs::unlinkat(&self.dir, &name, AtFlags::REMOVEDIR)?)
    }

    /// A copy's folder, given as `day/event`; `None` when it isn't there.
    fn event_dir(&self, folder: &str) -> Result<Option<(OwnedFd, OwnedFd)>, Fault> {
        let Some((day, event)) = folder.split_once('/') else {
            return Ok(None);
        };
        let gone = |e: Errno| match e {
            Errno::NOENT | Errno::NOTDIR | Errno::LOOP => Ok(None),
            e => Err(e.into()),
        };
        let day = match open_dir(&self.dir, OsStr::new(day)) {
            Ok(dir) => dir,
            Err(e) => return gone(e),
        };
        match open_dir(&day, OsStr::new(event)) {
            Ok(dir) => Ok(Some((day, dir))),
            Err(e) => gone(e),
        }
    }

    /// Whether the copy `folder` is there with every one of its files.
    pub fn holds(&self, folder: &str, files: &[StoredFile]) -> Result<bool, Fault> {
        let Some((_, dir)) = self.event_dir(folder)? else {
            return Ok(false);
        };
        for file in files {
            if !same(&dir, file)? {
                return Ok(false);
            }
        }
        Ok(!files.is_empty())
    }

    /// Deletes the copy `folder`: each of `files` that is still as the server wrote it, and the folder and its day once
    /// nothing is left in them. Returns whether every one of its files is gone.
    pub fn remove(&self, folder: &str, files: &[StoredFile]) -> Result<bool, Fault> {
        let Some((day, dir)) = self.event_dir(folder)? else {
            return Ok(true);
        };
        let mut all = true;
        let last = |f: &&StoredFile| f.name == DETAILS;
        let order = files
            .iter()
            .filter(|f| !last(f))
            .chain(files.iter().filter(last));
        for file in order {
            if same(&dir, file)? {
                rustix::fs::unlinkat(&dir, file.name.as_str(), AtFlags::empty())?;
            } else {
                all &= !exists(&dir, &file.name)?;
            }
        }
        let (day_name, event_name) = folder.split_once('/').unwrap_or_default();
        // Refused, and right so, while anything is in it.
        if rustix::fs::unlinkat(&day, event_name, AtFlags::REMOVEDIR).is_ok() {
            let _ = rustix::fs::unlinkat(&self.dir, day_name, AtFlags::REMOVEDIR);
        }
        Ok(all)
    }
}

fn exists(dir: &OwnedFd, name: &str) -> Result<bool, Fault> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Whether `file` is in `dir` as it was written: a plain file with its size and contents.
fn same(dir: &OwnedFd, file: &StoredFile) -> Result<bool, Fault> {
    let mut opened = match open_file(dir, &file.name) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        // A link or something else that can't be a file of ours.
        Err(e) if e.raw_os_error() == Some(Errno::LOOP.raw_os_error()) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let meta = opened.metadata()?;
    if !meta.is_file() || meta.len() != file.size {
        return Ok(false);
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match opened.read(&mut buffer)? {
            0 => break,
            n => hash.update(&buffer[..n]),
        }
    }
    Ok(hash.finalize().as_slice() == file.sha256)
}

/// Takes the files of a copy, one after another.
pub trait Files {
    /// Starts a file.
    fn start(&mut self, name: &str) -> Result<(), Fault>;
    /// Adds to it.
    fn write(&mut self, bytes: &[u8]) -> Result<(), Fault>;
    /// Ends it.
    fn end(&mut self) -> Result<(), Fault>;

    /// Writes a file in one go.
    fn file(&mut self, name: &str, bytes: &[u8]) -> Result<(), Fault> {
        self.start(name)?;
        self.write(bytes)?;
        self.end()
    }
}

/// A copy being written.
pub struct Draft<'a> {
    root: &'a Folder,
    dir: OwnedFd,
    name: String,
    files: Vec<StoredFile>,
    writing: Option<Writing>,
}

fn no_file() -> Fault {
    Fault::Disk(io::Error::other("no file was started"))
}

impl Files for Draft<'_> {
    fn start(&mut self, name: &str) -> Result<(), Fault> {
        // The names come from the server itself; one with a path in it would leave the copy's folder all the same.
        if name.is_empty() || name.starts_with('.') || name.contains('/') {
            return Err(Fault::Disk(io::Error::other("not a file's name")));
        }
        self.writing = Some(Writing {
            file: new_file(&self.dir, name)?,
            name: name.into(),
            hash: Sha256::new(),
            size: 0,
            held: Vec::with_capacity(PIECE),
        });
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        self.writing.as_mut().ok_or_else(no_file)?.write(bytes)
    }

    /// Flushes the file to the disk and counts it to the copy.
    fn end(&mut self) -> Result<(), Fault> {
        let mut writing = self.writing.take().ok_or_else(no_file)?;
        writing.put()?;
        flush(&writing.file)?;
        self.files.push(StoredFile {
            name: writing.name,
            size: writing.size,
            sha256: writing.hash.finalize().into(),
        });
        Ok(())
    }
}

impl Draft<'_> {
    /// Gives the finished copy its place: `day/name`, with a number behind the name when that is taken. `placing` is told
    /// where it is about to go, before it goes there.
    pub fn place(
        self,
        day: &str,
        name: &str,
        mut placing: impl FnMut(&str, &[StoredFile]) -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        flush_dir(&self.dir);
        let root = &self.root.dir;
        // Something else may have the day's name: a link, or a file.
        for day in numbered(day).take(3) {
            match new_dir(root, &day) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
            let to = match open_dir(root, OsStr::from_bytes(day.as_bytes())) {
                Ok(dir) => dir,
                Err(Errno::NOTDIR | Errno::LOOP) => continue,
                Err(e) => return Err(e.into()),
            };
            for name in numbered(name) {
                if exists(&to, &name)? {
                    continue;
                }
                placing(&format!("{day}/{name}"), &self.files)?;
                if rename_new(root, &self.name, &to, &name)? {
                    flush_dir(&to);
                    flush_dir(root);
                    return Ok(());
                }
            }
        }
        Err(Fault::Disk(io::Error::other("every name is taken")))
    }
}

/// How much is written at a time.
const PIECE: usize = 1 << 20;

/// A file of a copy while it is written.
struct Writing {
    file: File,
    name: String,
    hash: Sha256,
    size: u64,
    held: Vec<u8>,
}

impl Writing {
    fn write(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        self.hash.update(bytes);
        self.size += bytes.len() as u64;
        self.held.extend_from_slice(bytes);
        if self.held.len() >= PIECE {
            self.put()?;
        }
        Ok(())
    }

    fn put(&mut self) -> Result<(), Fault> {
        self.file.write_all(&self.held)?;
        self.held.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mount_point_without_its_disk_is_told_from_a_folder_on_it() {
        let gone = |path: &str, devices: &[u64], fstab: &str| {
            let mut all: Vec<PathBuf> = Path::new(path).ancestors().map(Into::into).collect();
            all.reverse();
            assert_eq!(all.len(), devices.len());
            let folders: Vec<_> = all.into_iter().zip(devices.iter().copied()).collect();
            unmounted(&folders, &mount_points(fstab))
        };
        assert!(gone("/Volumes/Attic/copies", &[1, 1, 1, 1], ""));
        assert!(!gone("/Volumes/Attic/copies", &[1, 1, 7, 7], ""));
        assert!(gone("/mnt/attic", &[1, 1, 1], ""));
        assert!(!gone("/mnt/attic", &[1, 1, 7], "") && !gone("/mnt/attic", &[1, 7, 7], ""));
        // Anywhere else the system's own list of disks says so.
        let fstab = "# /srv/old\nUUID=1 / ext4\nnas:/x /srv/my\\040nas nfs rw 0 0\n/a /srv/b none ro,bind 0 0\n";
        assert!(gone("/srv/my nas/copies", &[1, 1, 1, 1], fstab));
        assert!(!gone("/srv/my nas/copies", &[1, 1, 7, 7], fstab));
        assert!(!gone("/srv/b", &[1, 1, 1], fstab) && !gone("/srv/old", &[1, 1, 1], fstab));
    }
}
