//! Camera passwords and notification channel settings live in private files referenced by opaque names in SQLite,
//! never in the database, the journal or a response. The recorder and the notification delivery read them; the API only
//! writes and removes them.
use crate::{Error, Result};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Create `dir` owner-only if needed and require that it is an owner-only directory of this user.
pub fn private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| Error::Unavailable)?;
    let m = dir.symlink_metadata().map_err(|_| Error::Unavailable)?;
    if m.is_dir()
        && m.permissions().mode() & 0o777 == 0o700
        && m.uid() == rustix::process::geteuid().as_raw()
    {
        Ok(())
    } else {
        Err(Error::Unavailable)
    }
}

/// The name prefix of a camera login's file.
const LOGIN: &str = "login-";
/// The name prefix of a notification channel's settings file.
const CHANNEL: &str = "channel-";
/// The name prefix of an online storage key's file.
const BACKUP: &str = "backup-";

fn ours(name: &str) -> bool {
    [LOGIN, CHANNEL, BACKUP].iter().any(|p| name.starts_with(p))
}

/// One mode 0600 file per camera login, notification channel or online storage key, in an owner-only directory.
pub struct FileSecrets(PathBuf);
impl FileSecrets {
    /// Open the `secrets` directory under the data directory.
    pub fn open(data: &Path) -> Result<Self> {
        let dir = data.join("secrets");
        private_dir(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self, name: &str) -> Result<PathBuf> {
        if ours(name) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            Ok(self.0.join(name))
        } else {
            Err(Error::Unavailable)
        }
    }
    /// Store a username and password in a new file and return its reference.
    pub fn put(&self, user: &str, pass: &str) -> Result<String> {
        let text = serde_json::to_vec(&(user, pass))?;
        self.put_with(LOGIN, &text, |dir| File::open(dir)?.sync_all())
    }
    /// Store a notification channel's settings (their JSON text, as the caller wrote it) in a new file and return its
    /// reference.
    pub fn put_channel(&self, settings: &str) -> Result<String> {
        self.put_with(CHANNEL, settings.as_bytes(), |dir| {
            File::open(dir)?.sync_all()
        })
    }
    /// Store an online storage key in a new file and return its reference.
    pub fn put_backup(&self, key: &str) -> Result<String> {
        self.put_with(BACKUP, key.as_bytes(), |dir| File::open(dir)?.sync_all())
    }
    /// Read a notification channel's settings behind a reference.
    pub fn get_channel(&self, r: &str) -> Result<String> {
        self.text(CHANNEL, r)
    }
    /// Read an online storage key behind a reference.
    pub fn get_backup(&self, r: &str) -> Result<String> {
        self.text(BACKUP, r)
    }
    fn text(&self, prefix: &str, r: &str) -> Result<String> {
        if !r.starts_with(prefix) {
            return Err(Error::Unavailable);
        }
        let mut text = String::new();
        std::io::Read::read_to_string(&mut self.open_private(r)?, &mut text)
            .map_err(|_| Error::Unavailable)?;
        Ok(text)
    }
    /// A new file named with `prefix` holding `content`, with the directory sync given, so a test can make it fail.
    fn put_with(
        &self,
        prefix: &str,
        content: &[u8],
        sync_dir: impl Fn(&Path) -> std::io::Result<()>,
    ) -> Result<String> {
        let write = || -> std::io::Result<PathBuf> {
            let mut file = tempfile::Builder::new()
                .prefix(prefix)
                .tempfile_in(&self.0)?;
            file.write_all(content)?;
            file.flush()?;
            file.as_file().sync_all()?;
            let (_, path) = file.keep().map_err(|e| e.error)?;
            // A file kept without a durable directory entry is unlinked, so a failed write leaves no password behind.
            if let Err(e) = sync_dir(&self.0) {
                let _ = fs::remove_file(&path);
                return Err(e);
            }
            Ok(path)
        };
        write()
            .ok()
            .and_then(|p| p.file_name().and_then(|s| s.to_str()).map(str::to_owned))
            .ok_or(Error::Unavailable)
    }
    /// A private file behind a reference: a regular file that only its owner may read.
    fn open_private(&self, r: &str) -> Result<File> {
        let p = self.path(r)?;
        let m = p.symlink_metadata().map_err(|_| Error::Unavailable)?;
        if !m.is_file() || m.permissions().mode() & 0o077 != 0 {
            return Err(Error::Unavailable);
        }
        File::open(p).map_err(|_| Error::Unavailable)
    }
    /// Read the username and password behind a reference.
    pub fn get(&self, r: &str) -> Result<(String, String)> {
        if !r.starts_with(LOGIN) {
            return Err(Error::Unavailable);
        }
        serde_json::from_reader(self.open_private(r)?).map_err(|_| Error::Unavailable)
    }
    /// Every secret file name in the directory, including temporary files a crash left behind.
    pub fn names(&self) -> Result<Vec<String>> {
        let mut out = vec![];
        for entry in fs::read_dir(&self.0).map_err(|_| Error::Unavailable)? {
            let entry = entry.map_err(|_| Error::Unavailable)?;
            if let Some(name) = entry.file_name().to_str()
                && ours(name)
            {
                out.push(name.to_owned());
            }
        }
        Ok(out)
    }
    /// Remove a reference's file; an absent file is already removed.
    pub fn remove(&self, r: &str) -> Result<()> {
        match fs::remove_file(self.path(r)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Error::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_only_and_reference_validation() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileSecrets::open(dir.path()).unwrap();
        let r = s.put("viewer", "synthetic").unwrap();
        assert_eq!(s.get(&r).unwrap(), ("viewer".into(), "synthetic".into()));
        let path = s.path(&r).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(s.get(&r).is_err());
        assert!(s.path("../login-bad").is_err());
        s.remove(&r).unwrap();
        s.remove(&r).unwrap();
    }
    #[test]
    fn a_file_kept_before_its_directory_sync_failed_is_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileSecrets::open(dir.path()).unwrap();
        let failed = s.put_with(LOGIN, b"synthetic", |_| {
            Err(std::io::Error::other("sync refused"))
        });
        assert!(failed.is_err());
        assert_eq!(s.names().unwrap(), Vec::<String>::new());
    }
    #[test]
    fn channel_settings_files_are_private_and_kept_apart_from_logins() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileSecrets::open(dir.path()).unwrap();
        let r = s.put_channel(r#"{"topic":"synthetic"}"#).unwrap();
        assert!(r.starts_with(CHANNEL));
        assert_eq!(s.get_channel(&r).unwrap(), r#"{"topic":"synthetic"}"#);
        let path = s.path(&r).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        // A login is never read as channel settings, nor channel settings as a login.
        let login = s.put("viewer", "synthetic").unwrap();
        assert!(s.get_channel(&login).is_err());
        assert!(s.get(&r).is_err());
        let backup = s.put_backup("synthetic").unwrap();
        assert_eq!(s.get_backup(&backup).unwrap(), "synthetic");
        assert!(s.get_backup(&r).is_err() && s.get_channel(&backup).is_err());
        s.remove(&backup).unwrap();
        let mut names = s.names().unwrap();
        names.sort();
        let mut expected = vec![r.clone(), login];
        expected.sort();
        assert_eq!(names, expected);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(s.get_channel(&r).is_err());
        s.remove(&r).unwrap();
    }
}
