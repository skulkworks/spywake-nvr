//! What tells one filesystem from another, so two storage locations on one drive can be shown as one drive. It is
//! read only by a drive's own prober, with its space:
//!
//! - on macOS, the volume's UUID (`fgetattrlist`, `ATTR_VOL_UUID`), which the filesystem keeps until it is erased, so
//!   it holds across restarts and remounts;
//! - where a filesystem has no UUID (some network shares), and on other systems, the filesystem ID from `fstatvfs`
//!   (on Linux taken from the filesystem's own UUID for ext4, XFS and Btrfs; otherwise, as on macOS, it holds only while
//!   the filesystem stays mounted);
//! - where that is zero too, the device number, which holds only while the filesystem stays mounted.
//!
//! The identity is raw: it never leaves the server as it is. The API sends a keyed digest of it
//! (`sw_control::VolumeIds`).
use std::os::fd::AsFd;

/// A filesystem's identity: two directories with equal identities are on the same filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Identity([u8; 17]);

impl Identity {
    /// Its bytes: which kind of value it is, then the value.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    fn tagged(kind: u8, value: &[u8]) -> Identity {
        let mut bytes = [0; 17];
        bytes[0] = kind;
        bytes[1..=value.len()].copy_from_slice(value);
        Identity(bytes)
    }
}

#[cfg(target_os = "macos")]
const VOLUME_UUID: u8 = 1;
const FILESYSTEM_ID: u8 = 2;
const DEVICE: u8 = 3;

/// The identity of the filesystem holding the opened directory `dir`; `None` when it cannot be read. Calls the drive:
/// only for a drive's prober.
pub fn identity(dir: impl AsFd) -> Option<Identity> {
    let dir = dir.as_fd();
    #[cfg(target_os = "macos")]
    if let Some(uuid) = apple::volume_uuid(dir) {
        return Some(Identity::tagged(VOLUME_UUID, &uuid));
    }
    let stat = rustix::fs::fstatvfs(dir).ok()?;
    if stat.f_fsid != 0 {
        return Some(Identity::tagged(FILESYSTEM_ID, &stat.f_fsid.to_le_bytes()));
    }
    let stat = rustix::fs::fstat(dir).ok()?;
    // `st_dev` is a signed 32-bit number on macOS and an unsigned 64-bit one on Linux: only its bits matter here.
    #[allow(clippy::unnecessary_cast)]
    let device = stat.st_dev as u64;
    Some(Identity::tagged(DEVICE, &device.to_le_bytes()))
}

/// [`identity`] of the directory at `path`, opened for it. Calls the drive: only for a drive's prober.
pub fn identity_of(path: &std::path::Path) -> Option<Identity> {
    let dir = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .ok()?;
    identity(dir)
}

/// Opens the directory at `path` and checks, through that open directory, that it holds `marker`: a regular file (not
/// a link) whose text, trimmed, is `expected`. What is read from the returned directory ([`space`], [`identity`]) is
/// then of the directory that was checked, whatever comes to be at `path` meanwhile. Calls the
/// drive: only for a drive's prober.
pub fn open_marked(
    path: &std::path::Path,
    marker: &str,
    expected: &str,
) -> std::io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    use std::io::Read;
    let dir = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let file = std::fs::File::from(rustix::fs::openat(
        &dir,
        marker,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    file.take(64).read_to_string(&mut text)?;
    if text.trim() != expected {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(dir)
}

/// Available and total bytes of the filesystem holding the opened directory `dir`. Calls the drive: only for a
/// drive's prober.
pub fn space(dir: impl AsFd) -> std::io::Result<(u64, u64)> {
    let stat = rustix::fs::fstatvfs(dir)?;
    Ok((
        stat.f_bavail.saturating_mul(stat.f_frsize),
        stat.f_blocks.saturating_mul(stat.f_frsize),
    ))
}

#[cfg(target_os = "macos")]
mod apple {
    use std::os::fd::{AsRawFd, BorrowedFd};

    /// `struct attrlist` from `<sys/attr.h>`.
    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    /// What `fgetattrlist` writes for `ATTR_VOL_UUID`: the length of what it wrote, then the UUID.
    #[repr(C)]
    struct Answer {
        length: u32,
        uuid: [u8; 16],
    }

    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_VOL_INFO: u32 = 0x8000_0000;
    const ATTR_VOL_UUID: u32 = 0x0004_0000;

    unsafe extern "C" {
        fn fgetattrlist(
            fd: i32,
            list: *mut AttrList,
            buffer: *mut std::ffi::c_void,
            size: usize,
            options: u32,
        ) -> i32;
    }

    /// The UUID of the volume holding `dir`; `None` when the call fails or the filesystem has none (all zeros). Works on
    /// any directory of the volume, not only its root.
    pub(super) fn volume_uuid(dir: BorrowedFd<'_>) -> Option<[u8; 16]> {
        let mut list = AttrList {
            bitmapcount: ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: 0,
            volattr: ATTR_VOL_INFO | ATTR_VOL_UUID,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut answer = Answer {
            length: 0,
            uuid: [0; 16],
        };
        // SAFETY: `list` and `answer` are live for the whole call and `size` is `answer`'s size, the most the kernel
        // writes into it; `dir` is an open descriptor borrowed for the call.
        let done = unsafe {
            fgetattrlist(
                dir.as_raw_fd(),
                &mut list,
                (&mut answer as *mut Answer).cast(),
                size_of::<Answer>(),
                0,
            )
        };
        let whole = usize::try_from(answer.length).is_ok_and(|n| n >= size_of::<Answer>());
        (done == 0 && whole && answer.uuid != [0; 16]).then_some(answer.uuid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_directories_on_one_filesystem_have_one_identity_and_it_is_read_again_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b/c"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let first = identity_of(&a).expect("an identity");
        assert_eq!(identity_of(&b), Some(first));
        assert_eq!(identity_of(&a), Some(first));
        assert_eq!(identity_of(&dir.path().join("missing")), None);
    }

    /// A directory is opened only while it holds its marker with the expected text, read through
    /// the open directory; the space and identity read from it are those of that directory's filesystem.
    #[test]
    fn a_marked_directory_opens_only_with_its_marker_and_answers_for_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("images");
        std::fs::create_dir(&root).unwrap();
        assert!(open_marked(&root, ".mark", "abc").is_err());
        std::fs::write(root.join(".mark"), "abc\n").unwrap();
        let opened = open_marked(&root, ".mark", "abc").unwrap();
        assert_eq!(identity(&opened), identity_of(&root));
        let (free, total) = space(&opened).unwrap();
        assert!(total > 0 && free <= total);
        assert!(open_marked(&root, ".mark", "abd").is_err());
        assert!(open_marked(&dir.path().join("missing"), ".mark", "abc").is_err());
        // A marker that is a link to a file holding the text is not the marker.
        std::fs::rename(root.join(".mark"), dir.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), root.join(".mark")).unwrap();
        assert!(open_marked(&root, ".mark", "abc").is_err());
    }

    /// macOS: the temporary directory is on the data volume, `/` on the sealed system volume, each with its own UUID.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_volume_and_the_data_volume_differ_by_their_uuids() {
        let dir = tempfile::tempdir().unwrap();
        let data = identity_of(dir.path()).unwrap();
        let system = identity_of(std::path::Path::new("/")).unwrap();
        assert_eq!(
            (data.bytes()[0], system.bytes()[0]),
            (VOLUME_UUID, VOLUME_UUID)
        );
        assert_ne!(data, system);
    }
}
