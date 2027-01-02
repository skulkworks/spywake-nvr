//! Files that lie beside the footage for a while: what is made from a recording and waits to be sent. They are for the
//! owner's eyes only, in a folder that is no camera's, and every call goes through the checked volume, so that nothing is
//! written to the system disk in the place of a drive that was taken away. Blocking, as every call to a drive.
use super::ArchiveReader;
use crate::volume;
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, Dir, Mode, OFlags, mkdirat, openat, unlinkat},
    io::Errno,
};
use std::{fs::File, io};

/// The folder. No camera can be called that.
const FOLDER: &str = ".sw-sending";

fn plain(name: &str) -> io::Result<&str> {
    let good = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.');
    match !name.is_empty() && !name.starts_with('.') && name.chars().all(good) {
        true => Ok(name),
        false => Err(io::ErrorKind::InvalidInput.into()),
    }
}

impl ArchiveReader {
    fn beside(&self, create: bool) -> io::Result<OwnedFd> {
        let root = self.cfg.verified_root()?;
        if create {
            match mkdirat(&root, FOLDER, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(root, FOLDER, flags, Mode::empty())?)
    }

    /// A new file beside the footage, in the place of one of the same name.
    pub fn create_beside(&self, name: &str) -> io::Result<File> {
        match self.create_in_folder(name) {
            // The folder goes with the last file in it, which may have been deleted just now.
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.create_in_folder(name),
            created => created,
        }
    }

    fn create_in_folder(&self, name: &str) -> io::Result<File> {
        let dir = self.beside(true)?;
        let name = plain(name)?;
        match unlinkat(&dir, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
        let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(dir, name, flags, Mode::RUSR | Mode::WUSR)?.into())
    }

    /// Opens such a file to read it.
    pub fn open_beside(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(self.beside(false)?, plain(name)?, flags, Mode::empty())?.into())
    }

    /// Deletes such a file, and the folder with the last one. One that is gone already is fine.
    pub fn remove_beside(&self, name: &str) -> io::Result<()> {
        let dir = match self.beside(false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            dir => dir?,
        };
        match unlinkat(&dir, plain(name)?, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
        // Refused while there is another file in it.
        let _ = unlinkat(self.cfg.verified_root()?, FOLDER, AtFlags::REMOVEDIR);
        Ok(())
    }

    /// The names of the files beside the footage.
    pub fn names_beside(&self) -> io::Result<Vec<String>> {
        let dir = match self.beside(false) {
            // Without the drive there is no telling.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return self.cfg.verified_root().map(|_| vec![]);
            }
            dir => dir?,
        };
        let mut names = vec![];
        for entry in Dir::read_from(dir)? {
            if let Ok(name) = entry?.file_name().to_str()
                && plain(name).is_ok()
            {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    /// The free bytes of the drive the footage is on.
    pub fn free_bytes(&self) -> io::Result<u64> {
        volume::space_at(&self.cfg.verified_root()?).map(|(free, _)| free)
    }
}
