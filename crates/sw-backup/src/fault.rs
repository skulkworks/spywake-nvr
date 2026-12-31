//! Why a copy couldn't be made.
use std::io;
use thiserror::Error;

/// What stopped a turn. All but [`Fault::Home`], [`Fault::Queue`] and [`Fault::Stopped`] are about the place.
#[derive(Debug, Error)]
pub enum Fault {
    /// The disk isn't connected, or the chosen folder isn't there.
    #[error("the disk or the folder isn't there")]
    NotConnected,
    /// The disk is there and the server's own folder on it isn't.
    #[error("the server's folder isn't there any more")]
    FolderGone,
    /// The operating system doesn't let the server use the disk (on a Mac, its privacy settings).
    #[error("the system doesn't let the server use this disk")]
    NotAllowed,
    /// The server may not write there, or the disk is read-only.
    #[error("the folder can't be written to")]
    NotWritable,
    /// There is no room, also not after clearing what may be cleared.
    #[error("the disk is full")]
    Full,
    /// The folder is on the disk copies are meant to survive.
    #[error("the folder is on the same disk as what is copied")]
    SameDrive,
    /// A read or write takes too long, and so did ending the process that waits for it.
    #[error("the disk doesn't answer")]
    NotAnswering,
    /// Another error of the disk.
    #[error("the disk answered with an error: {0}")]
    Disk(io::Error),
    /// Online storage: the key is refused, or may not do this.
    #[error("the store refuses the key")]
    Auth,
    /// Online storage: there is no such bucket.
    #[error("the store has no such bucket")]
    NoBucket,
    /// Online storage: no connection.
    #[error("the store can't be reached")]
    Connect,
    /// Online storage: it stopped answering.
    #[error("the store doesn't answer")]
    Timeout,
    /// Online storage: its certificate isn't good.
    #[error("the store's certificate isn't good")]
    Tls,
    /// Online storage: this computer's clock is wrong, which makes every signature wrong.
    #[error("the store says this computer's clock is wrong")]
    Clock,
    /// Online storage: it is busy or has trouble of its own.
    #[error("the store is busy")]
    Busy,
    /// Online storage: it refuses for another reason, with its own word for it.
    #[error("the store refuses the upload: {0}")]
    Refused(String),
    /// Online storage: the server hasn't got the storage key, after a settings file brought the place, say.
    #[error("the storage key is missing")]
    NeedsCredential,
    /// Online storage: there is no backup key to lock copies to.
    #[error("there is no backup key yet")]
    NeedsKey,
    /// The event couldn't be read here: its footage drive is away, say. It is tried again later, and the next goes first.
    #[error("the event couldn't be read: {0}")]
    Home(String),
    /// `backup.sqlite` couldn't be read or written.
    #[error("backup.sqlite: {0}")]
    Queue(String),
    /// The place was erased or switched off, or the server stops.
    #[error("stopped")]
    Stopped,
}

impl Fault {
    /// The code the status gives, `None` for what doesn't stop the place.
    pub fn code(&self) -> Option<&'static str> {
        Some(match self {
            Self::NotConnected => "not_connected",
            Self::FolderGone => "folder_gone",
            Self::NotAllowed => "not_allowed",
            Self::NotWritable => "not_writable",
            Self::Full => "full",
            Self::SameDrive => "same_drive",
            Self::NotAnswering => "not_answering",
            Self::Disk(_) => "io_error",
            Self::Auth => "auth",
            Self::NoBucket => "not_found",
            Self::Connect => "connect",
            Self::Timeout => "timeout",
            Self::Tls => "tls",
            Self::Clock => "clock",
            Self::Busy => "busy",
            Self::Refused(_) => "refused",
            Self::NeedsCredential => "needs_credential",
            Self::NeedsKey => "needs_key",
            Self::Queue(_) => "server_error",
            Self::Home(_) | Self::Stopped => return None,
        })
    }
}

impl From<rusqlite::Error> for Fault {
    fn from(e: rusqlite::Error) -> Self {
        Self::Queue(e.to_string())
    }
}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Self {
        use rustix::io::Errno;
        let is = |errno: Errno| e.raw_os_error() == Some(errno.raw_os_error());
        if is(Errno::PERM) {
            Self::NotAllowed
        } else if is(Errno::ACCESS) || is(Errno::ROFS) {
            Self::NotWritable
        } else if is(Errno::NOSPC) || is(Errno::DQUOT) {
            Self::Full
        } else if is(Errno::NODEV) || is(Errno::NXIO) || is(Errno::STALE) || is(Errno::NOTCONN) {
            Self::NotConnected
        } else {
            Self::Disk(e)
        }
    }
}

impl From<rustix::io::Errno> for Fault {
    fn from(e: rustix::io::Errno) -> Self {
        io::Error::from(e).into()
    }
}
