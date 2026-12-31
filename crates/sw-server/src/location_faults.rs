//! What is wrong with each storage location that is not there, for its row in `/status`: a short code from
//! what the sample already knows, and when that fault began.
use std::collections::BTreeMap;
use sw_api::{Id, Space, StorageFault, TimeUs};

/// Its drive isn't connected, or its folder isn't marked as the location's.
pub const NOT_MOUNTED: &str = "not_mounted";
/// Its drive doesn't answer.
pub const NOT_ANSWERING: &str = "not_answering";
/// No look at its drive has answered yet.
pub const CHECKING: &str = "checking";
/// It couldn't be opened: the server may not write to it.
pub const NOT_WRITABLE: &str = "not_writable";
/// It couldn't be opened: its drive is full.
pub const FULL: &str = "full";
/// It couldn't be opened, for another reason.
pub const IO_ERROR: &str = "io_error";
/// A footage location whose index location's drive isn't connected.
pub const INDEX_NOT_MOUNTED: &str = "index_not_mounted";

/// The fault of an open footage location, from its archive's status: none while it is online.
pub fn footage(status: &sw_store::StorageStatus) -> Option<&'static str> {
    footage_look(
        status.online,
        status.answered,
        status.not_answering,
        status.look_failed,
    )
}

/// [`footage`] from the parts of the status it reads: `checking` only while no look has finished since the location
/// was opened; a finished look that failed is `not_writable` for a permission error, otherwise `io_error`.
/// The index location's looks are read the same way.
pub fn footage_look(
    online: bool,
    answered: bool,
    not_answering: bool,
    failed: Option<sw_store::LookFailure>,
) -> Option<&'static str> {
    if online {
        return None;
    }
    match (not_answering, failed) {
        (false, Some(sw_store::LookFailure::NoPermission)) => Some(NOT_WRITABLE),
        (false, Some(sw_store::LookFailure::Other)) => Some(IO_ERROR),
        _ => probed(answered.then_some(false), not_answering),
    }
}

/// The fault of a planned footage location that could not be opened, from the error that stopped it.
pub fn unopened(error: &sw_store::Error) -> &'static str {
    use std::io::ErrorKind;
    match error {
        sw_store::Error::State(state)
            if state.contains("index location's volume is not mounted") =>
        {
            INDEX_NOT_MOUNTED
        }
        sw_store::Error::Io(e) => match e.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => NOT_WRITABLE,
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => FULL,
            _ => IO_ERROR,
        },
        sw_store::Error::Database(rusqlite::Error::SqliteFailure(e, _)) => match e.code {
            rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::PermissionDenied => NOT_WRITABLE,
            rusqlite::ErrorCode::DiskFull => FULL,
            _ => IO_ERROR,
        },
        _ => IO_ERROR,
    }
}

/// The fault of a row whose drive is read by a prober (the images and index locations): none while it was there at
/// the last answer, `checking` before any answer.
pub fn probed(answered: Option<bool>, not_answering: bool) -> Option<&'static str> {
    match (answered, not_answering) {
        (_, true) => Some(NOT_ANSWERING),
        (Some(true), false) => None,
        (Some(false), false) => Some(NOT_MOUNTED),
        (None, false) => Some(CHECKING),
    }
}

/// When each location's fault began: kept from sample to sample while the same fault stands.
#[derive(Default)]
pub struct Since(BTreeMap<Id, (&'static str, TimeUs)>);

impl Since {
    /// Give each row of this sample its fault (`faults`, in the rows' order), beginning `now` unless the row had the
    /// same fault at the last sample; forget every fault that no longer stands.
    pub fn stamp(&mut self, rows: &mut [Space], faults: &[Option<&'static str>], now: TimeUs) {
        let mut next = BTreeMap::new();
        for (row, fault) in rows.iter_mut().zip(faults) {
            row.fault = fault.map(|code| {
                let since = match self.0.get(&row.id) {
                    Some((before, at)) if *before == code => *at,
                    _ => now,
                };
                next.insert(row.id.clone(), (code, since));
                StorageFault {
                    code: code.to_owned(),
                    since_us: since,
                }
            });
        }
        self.0 = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str) -> Space {
        Space {
            id: Id::try_from(id.to_owned()).unwrap(),
            mounted: false,
            used_bytes: None,
            free_bytes: None,
            footage_bytes: None,
            write_bytes_per_second: None,
            estimated_days: None,
            volume_id: None,
            footage_partial: false,
            written_24h_bytes: None,
            images_bytes: None,
            fault: None,
        }
    }

    fn at(us: i64) -> TimeUs {
        TimeUs::try_from(us).unwrap()
    }

    /// A footage look that fails, injected where the prober produces it, read through the
    /// archive's `status()` into the row's fault: `not_writable` for a permission error, kept from when it began
    /// while the looks keep failing so; `io_error` from when another error begins; none once a look answers again.
    #[test]
    fn a_failing_footage_look_reaches_the_row_through_the_archive_status() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let fail = index.with_added_extension("fail-look");
        let id = "00000000-0000-4000-8000-000000000184";
        let mut since = Since::default();
        let mut now = 0;
        // One sample of the row, as the engine takes it: the archive's status, its fault, stamped.
        let mut sample = || {
            now += 1_000;
            let status = archive.status().unwrap();
            let mut rows = [row(id)];
            since.stamp(&mut rows, &[footage(&status)], at(now));
            rows[0].fault.clone().map(|f| (f.code, f.since_us))
        };
        // Samples until the row's fault is `code` (none for `None`), and returns when it began.
        let mut until = |code: Option<&str>| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let fault = sample();
                if fault.as_ref().map(|f| f.0.as_str()) == code {
                    return fault.map(|f| f.1);
                }
                assert!(
                    Instant::now() < deadline,
                    "wanted {code:?}, the row says {fault:?}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        until(None);
        std::fs::write(&fail, "permission").unwrap();
        let began = until(Some(NOT_WRITABLE));
        // A repeat: more looks, each failing the same way, over more than the prober's second between looks.
        let end = Instant::now() + Duration::from_millis(1_500);
        while Instant::now() < end {
            assert_eq!(until(Some(NOT_WRITABLE)), began);
        }
        std::fs::write(&fail, "other").unwrap();
        let other = until(Some(IO_ERROR));
        assert!(other > began, "{other:?} {began:?}");
        std::fs::remove_file(&fail).unwrap();
        until(None);
    }

    #[test]
    fn a_location_that_could_not_be_opened_says_why() {
        let io = |kind| sw_store::Error::Io(std::io::Error::from(kind));
        assert_eq!(
            unopened(&io(std::io::ErrorKind::PermissionDenied)),
            NOT_WRITABLE
        );
        assert_eq!(
            unopened(&io(std::io::ErrorKind::ReadOnlyFilesystem)),
            NOT_WRITABLE
        );
        assert_eq!(unopened(&io(std::io::ErrorKind::StorageFull)), FULL);
        assert_eq!(unopened(&io(std::io::ErrorKind::Other)), IO_ERROR);
        let sqlite = |code| {
            sw_store::Error::Database(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                None,
            ))
        };
        assert_eq!(
            unopened(&sqlite(rusqlite::ffi::SQLITE_READONLY)),
            NOT_WRITABLE
        );
        assert_eq!(unopened(&sqlite(rusqlite::ffi::SQLITE_FULL)), FULL);
        assert_eq!(unopened(&sqlite(rusqlite::ffi::SQLITE_CANTOPEN)), IO_ERROR);
        assert_eq!(
            unopened(&sw_store::Error::State(
                "the index location's volume is not mounted"
            )),
            INDEX_NOT_MOUNTED
        );
    }

    #[test]
    fn a_probed_location_is_checking_until_its_first_answer() {
        assert_eq!(probed(None, false), Some(CHECKING));
        assert_eq!(probed(Some(true), false), None);
        assert_eq!(probed(Some(false), false), Some(NOT_MOUNTED));
        assert_eq!(probed(Some(true), true), Some(NOT_ANSWERING));
    }

    /// A footage location whose looks finish with an error is not "checking": its fault
    /// says the error, keeps when it began while the looks keep failing the same way, and clears once one answers.
    #[test]
    fn a_footage_look_that_fails_says_so_until_one_answers() {
        use sw_store::LookFailure::{NoPermission, Other};
        let id = "00000000-0000-4000-8000-000000000030";
        let mut since = Since::default();
        let mut sample = |online, answered, failed, now| {
            let mut rows = [row(id)];
            since.stamp(
                &mut rows,
                &[footage_look(online, answered, false, failed)],
                at(now),
            );
            rows[0].fault.clone().map(|f| (f.code, f.since_us))
        };
        // No look has finished yet.
        assert_eq!(
            sample(false, false, None, 1_000),
            Some((CHECKING.to_owned(), at(1_000)))
        );
        // The first look fails: the server may not read the folder.
        assert_eq!(
            sample(false, false, Some(NoPermission), 2_000),
            Some((NOT_WRITABLE.to_owned(), at(2_000)))
        );
        assert_eq!(
            sample(false, false, Some(NoPermission), 3_000),
            Some((NOT_WRITABLE.to_owned(), at(2_000)))
        );
        // Another error: a different fault, from then.
        assert_eq!(
            sample(false, false, Some(Other), 4_000),
            Some((IO_ERROR.to_owned(), at(4_000)))
        );
        assert_eq!(
            sample(false, false, Some(Other), 5_000),
            Some((IO_ERROR.to_owned(), at(4_000)))
        );
        // A look answers and the location is there.
        assert_eq!(sample(true, true, None, 6_000), None);
        // A look that answers "not there" is not mounted, and not answering stays itself.
        assert_eq!(
            sample(false, true, None, 7_000),
            Some((NOT_MOUNTED.to_owned(), at(7_000)))
        );
        assert_eq!(
            footage_look(false, false, true, Some(Other)),
            Some(NOT_ANSWERING)
        );
    }

    /// A fault keeps the time it began while it stands; a different fault, or the same one after a break, begins
    /// again.
    #[test]
    fn a_fault_keeps_when_it_began_until_it_changes_or_clears() {
        let (a, b) = (
            "00000000-0000-4000-8000-000000000020",
            "00000000-0000-4000-8000-000000000021",
        );
        let mut since = Since::default();
        let mut rows = [row(a), row(b)];
        since.stamp(&mut rows, &[Some(CHECKING), None], at(1_000));
        assert_eq!(rows[0].fault.as_ref().unwrap().code, CHECKING);
        assert_eq!(rows[0].fault.as_ref().unwrap().since_us, at(1_000));
        assert!(rows[1].fault.is_none());

        let mut rows = [row(a), row(b)];
        since.stamp(&mut rows, &[Some(CHECKING), Some(IO_ERROR)], at(2_000));
        assert_eq!(rows[0].fault.as_ref().unwrap().since_us, at(1_000));
        assert_eq!(rows[1].fault.as_ref().unwrap().since_us, at(2_000));

        let mut rows = [row(a), row(b)];
        since.stamp(&mut rows, &[Some(NOT_MOUNTED), None], at(3_000));
        assert_eq!(rows[0].fault.as_ref().unwrap().code, NOT_MOUNTED);
        assert_eq!(rows[0].fault.as_ref().unwrap().since_us, at(3_000));
        assert!(rows[1].fault.is_none());

        let mut rows = [row(a), row(b)];
        since.stamp(&mut rows, &[Some(NOT_MOUNTED), Some(IO_ERROR)], at(4_000));
        assert_eq!(rows[0].fault.as_ref().unwrap().since_us, at(3_000));
        assert_eq!(
            rows[1].fault.as_ref().unwrap().since_us,
            at(4_000),
            "a fault that cleared and came back begins again"
        );
    }
}
