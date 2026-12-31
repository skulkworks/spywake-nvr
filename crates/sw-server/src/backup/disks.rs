//! Which disk a folder is on, and the look at a folder before it becomes a place for copies.
//!
//! A copy on the disk that holds the recordings or the server's database is lost with them, so such a folder is refused.
//! Disks are told apart by their file system's identity, and on a Mac also by the disk behind it: two volumes of one disk
//! fail together.
use super::helper::{Helper, Left};
use std::{
    fs::File,
    io,
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use sw_backup::{Fault, Folder, Queue, folder::Chosen};
use sw_control::{Authorized, Error, ResourceKind, Result};
use sw_store::drive::Identity;

/// The longest a look at a folder is waited for: a sleeping disk takes ten seconds to start, and a Mac's question whether the
/// server may use the disk waits for an answer.
const WAIT: Duration = Duration::from_secs(20);

/// A folder of what is copied.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Kept {
    pub path: PathBuf,
    /// The recordings are on it; otherwise the server's own data.
    pub recordings: bool,
}

/// The folders copies must not share a disk with.
pub fn home(data: &Path, a: &mut Authorized<'_>) -> Result<Vec<Kept>> {
    let mut kept = vec![Kept {
        path: data.to_owned(),
        recordings: false,
    }];
    let locations = a.resources(ResourceKind::Storage, 200, None)?;
    kept.extend(locations.items.iter().filter_map(|item| {
        let value = &item["value"];
        Some(Kept {
            path: value["directory"].as_str()?.into(),
            recordings: value["purpose"] == "footage",
        })
    }));
    Ok(kept)
}

/// The disk something is on.
#[derive(PartialEq, Eq)]
struct Disk {
    volume: Option<Identity>,
    /// `disk4` of `/dev/disk4s2`.
    #[cfg(target_os = "macos")]
    device: Option<String>,
}

impl Disk {
    fn of(dir: impl AsFd) -> Disk {
        Disk {
            volume: sw_store::drive::identity(&dir),
            #[cfg(target_os = "macos")]
            device: device(&dir),
        }
    }

    fn at(path: &Path) -> Option<Disk> {
        Some(Disk::of(File::open(path).ok()?))
    }

    fn same(&self, other: &Disk) -> bool {
        #[cfg(target_os = "macos")]
        if self.device.is_some() && self.device == other.device {
            return true;
        }
        self.volume.is_some() && self.volume == other.volume
    }
}

#[cfg(target_os = "macos")]
fn device(dir: impl AsFd) -> Option<String> {
    let from = rustix::fs::fstatfs(dir).ok()?.f_mntfromname;
    let name: Vec<u8> = from
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| c.cast_unsigned())
        .collect();
    whole_disk(std::str::from_utf8(&name).ok()?)
}

/// `disk4` of `/dev/disk4s2s1`; `None` for a network drive.
#[cfg(any(target_os = "macos", test))]
fn whole_disk(name: &str) -> Option<String> {
    let number = name.strip_prefix("/dev/disk")?;
    let digits = number.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0).then(|| format!("disk{}", &number[..digits]))
}

/// Whether `chosen` is on another disk than every folder in `kept`. Waits for the disks.
pub fn apart(chosen: &Chosen, kept: &[PathBuf]) -> bool {
    let disk = Disk::of(chosen.dir());
    !kept
        .iter()
        .any(|k| Disk::at(k).is_some_and(|other| other.same(&disk)))
}

/// A look at a folder.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Look {
    pub directory: String,
    pub home: Vec<Kept>,
    pub queue: PathBuf,
    /// The place that had another folder: the server's folder has to be in this one.
    pub moved: Option<String>,
}

/// Why a folder can't be used: the reason and what it says.
pub type Refusal = (String, String);

fn refused(reason: &str, message: &str) -> Refusal {
    (reason.into(), message.into())
}

/// The reasons a look gives, in `docs/api.md`.
const REASONS: [&str; 16] = [
    "drive_full",
    "folder_io_error",
    "folder_link",
    "folder_missing",
    "folder_no_access",
    "folder_not_answering",
    "folder_not_plain",
    "folder_not_writable",
    "folder_read_only",
    "folder_too_shallow",
    "markers_missing",
    "not_a_folder",
    "not_absolute",
    "same_drive",
    "system_folder",
    "volume_not_mounted",
];

/// The refusal of the setting.
fn invalid((reason, message): Refusal) -> Error {
    Error::Invalid {
        reason: REASONS
            .into_iter()
            .find(|r| *r == reason)
            .unwrap_or("folder_io_error"),
        message,
        field: Some("settings.directory".into()),
    }
}

/// Whom the helper that looks at a folder is for: no place's ID.
const LOOK: &str = "look";

/// Looks at a folder in a process of its own, one at a time, and waits only so long for it.
pub fn check(looking: &AtomicBool, left: &Arc<Left>, look: &Look) -> Result<()> {
    let slow = || {
        invalid(refused(
            "folder_not_answering",
            "The disk doesn't answer. If the computer asks whether the server may use it, allow that, and try again.",
        ))
    };
    if looking.swap(true, Ordering::AcqRel) {
        return Err(slow());
    }
    let until = Instant::now() + WAIT;
    let answer = Helper::start(left, LOOK, &[], || Instant::now() < until)
        .map_err(|_| {
            // The last look is still held by a disk.
            if left.holds(LOOK) {
                slow()
            } else {
                Error::Unavailable
            }
        })
        .and_then(|mut helper| {
            let answer: io::Result<std::result::Result<(), Refusal>> =
                sw_backup::helper::send(&mut helper, look)
                    .and_then(|()| sw_backup::helper::receive(&mut helper));
            match answer {
                Ok(answer) => answer.map_err(invalid),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => Err(slow()),
                Err(_) => Err(Error::Unavailable),
            }
        });
    looking.store(false, Ordering::Release);
    answer
}

/// The look itself, in the helper. Waits for the disk.
pub fn look_at(look: &Look) -> std::result::Result<(), Refusal> {
    let said = |e: Error| match e {
        Error::Invalid {
            reason, message, ..
        } => (reason.to_owned(), message),
        _ => refused("folder_io_error", "The folder could not be looked at."),
    };
    let path = Path::new(&look.directory);
    sw_control::open_folder(path).map_err(said)?;
    let chosen = Chosen::open(&look.directory).map_err(|fault| match fault {
        Fault::NotConnected => refused(
            "volume_not_mounted",
            "The drive this folder belongs on isn't connected: the folder is on the system drive.",
        ),
        _ => refused("folder_io_error", "The folder could not be looked at."),
    })?;
    let disk = Disk::of(chosen.dir());
    let shares = |k: &&Kept| Disk::at(&k.path).is_some_and(|other| other.same(&disk));
    if let Some(kept) = look.home.iter().find(shares) {
        return Err(refused(
            "same_drive",
            if kept.recordings {
                "The recordings are on this disk, and copies on it would be lost with them. Choose a folder on another disk."
            } else {
                "The server keeps its own data on this disk, and copies on it would be lost with it. Choose a folder on another disk."
            },
        ));
    }
    if let Some(place) = &look.moved {
        let made = Queue::open(&look.queue).and_then(|queue| queue.made(place));
        let made = made.map_err(|_| said(Error::Unavailable))?;
        if let Some(made) = made
            && Folder::open(&chosen, &made).is_err()
        {
            return Err(refused(
                "markers_missing",
                "The copies made so far aren't in this folder. Add it as another place instead.",
            ));
        }
    }
    chosen
        .try_out()
        .map_err(|e| said(sw_control::unwritable_folder(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_of_one_disk_are_one_disk() {
        assert_eq!(whole_disk("/dev/disk4s2").as_deref(), Some("disk4"));
        assert_eq!(whole_disk("/dev/disk13s1s1").as_deref(), Some("disk13"));
        assert_eq!(whole_disk("//me@nas/share"), None);
        assert_eq!(whole_disk("/dev/disk"), None);
    }

    #[test]
    fn a_folder_beside_the_servers_data_is_refused_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["data", "footage", "copies"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let kept = |name: &str, recordings| Kept {
            path: root.join(name),
            recordings,
        };
        let look = |home| Look {
            directory: root.join("copies").to_str().unwrap().into(),
            home,
            queue: root.join("backup.sqlite"),
            moved: None,
        };
        for (home, says) in [
            (kept("data", false), "its own data"),
            (kept("footage", true), "recordings"),
        ] {
            let (reason, message) = look_at(&look(vec![home])).unwrap_err();
            assert_eq!(reason, "same_drive");
            assert!(message.contains(says));
        }
        look_at(&look(vec![])).unwrap();
        assert_eq!(std::fs::read_dir(root.join("copies")).unwrap().count(), 0);
    }
}
