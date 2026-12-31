//! Retention floors and the evidence they rest on.
//!
//! Analysis retention removes a camera's tracks, incidents and previews from before its earliest retained footage. A
//! floor read from storage that is not all there would remove analysis of footage that is still on disk, so a floor
//! counts only when the engine's footage read had **complete evidence**: every planned location open, its volume
//! mounted (the footage itself, not only its index) and its startup check finished (no stream waiting for the
//! archive's recovery, and no full listing of the footage still to finish, as after the index was created or rebuilt:
//! either may import older footage). The engine records what it saw of the storage at every
//! footage read ([`StorageState`]); any change in it (a location added, moved, removed, reopened, gone away or come
//! back, a recovery started or finished) begins a new **epoch**, which drops every floor read before it. The floors
//! the engine hands analysis carry their epoch, and a retention pass queued on the analysis writer runs only while
//! its epoch is still the current, complete one ([`super::handle::Feed::current`]).
//!
//! The evidence is also dropped the moment it may stop holding, not only once the next read finds the change:
//! when the engine starts applying a configuration, when a status or index read fails
//! ([`FloorBook::invalidate`]), and when an archive starts a footage check, which each location's [`Checked`] watch
//! tells the writer without waiting for the engine. Every transaction of a retention turn commits only while its
//! epoch stands ([`super::handle::Feed::hold`]), so a turn whose evidence went stale while it waited deletes nothing.
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Each camera's retention floor as the engine read it in one epoch of complete evidence: its earliest retained
/// footage over both streams, `None` when it has none. A camera not read yet in the epoch is absent.
pub type Floors = BTreeMap<String, Option<i64>>;

/// One storage location as a footage read found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocationState {
    pub id: String,
    pub root: PathBuf,
    /// Its footage volume is mounted (its marker is in place), not only its index open.
    pub online: bool,
    /// Some stream still waits for, or is in, the archive's startup check, or a full listing is still to finish.
    pub recovering: bool,
    /// The location's footage cap (`LocationPlan::quota_bytes`), if it has one.
    pub quota_bytes: Option<u64>,
    /// The archive's footage checks as counted before its status was read; `None` in tests without an archive.
    pub checks: Option<Checked>,
}

/// An archive's count of footage checks started ([`sw_store::CheckWatch`]) as it stood when the evidence was read. A
/// check started since then can bring older footage into the index, so the evidence no longer stands.
#[derive(Clone, Debug)]
pub struct Checked {
    pub watch: sw_store::CheckWatch,
    pub started: u64,
}

impl Checked {
    /// Counts the checks `watch` has started so far.
    pub fn now(watch: sw_store::CheckWatch) -> Self {
        let started = watch.started();
        Self { watch, started }
    }

    /// No check has started since the count.
    pub fn stands(&self) -> bool {
        self.watch.started() == self.started
    }
}

/// Two counts are equal by their number: the rest of [`LocationState`] tells the locations apart, and a location
/// reopened in place is a change of its own ([`StorageState::changes`]).
impl PartialEq for Checked {
    fn eq(&self, other: &Self) -> bool {
        self.started == other.started
    }
}

impl Eq for Checked {}

/// What a footage read found of the storage.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct StorageState {
    /// The open locations.
    pub locations: Vec<LocationState>,
    /// Planned locations that could not be opened.
    pub unreadable: Vec<String>,
    /// How many times the engine has opened or closed a location: a location reopened in place is a change too.
    pub changes: u64,
}

impl StorageState {
    /// Every planned location is open, mounted and checked.
    pub fn complete(&self) -> bool {
        self.unreadable.is_empty() && self.locations.iter().all(|l| l.online && !l.recovering)
    }

    /// The footage's allocated size: the sum of the locations' caps, `None` when none has a cap.
    pub fn footage_cap(&self) -> Option<u64> {
        self.locations
            .iter()
            .filter_map(|l| l.quota_bytes)
            .reduce(u64::saturating_add)
    }
}

/// What the engine hands analysis after a footage read: the epoch, its accumulated floors for
/// ordinary retention while the evidence is complete, and the subset of cameras whose read
/// completed in this footage sample (`current_read`, used by timed-still age retention).
#[derive(Clone, Debug)]
pub struct Handover {
    pub epoch: u64,
    /// `None` while some location is away, unreadable or being checked: retention waits.
    pub floors: Option<Floors>,
    /// Cameras whose footage read completed in the current footage sample (`None` while evidence
    /// is incomplete). Timed-still age retention reads only this map so a camera skipped when a
    /// sample ran out of budget keeps every timed still.
    pub current_read: Option<Floors>,
    /// The footage's allocated size as this epoch's read found it ([`StorageState::footage_cap`]).
    pub footage_cap: Option<u64>,
    /// Each location's footage checks as counted for this epoch: the floors stand only while none has started since.
    pub checks: Vec<Checked>,
}

impl Handover {
    /// The floors of `epoch` still stand: this is that epoch, its evidence is complete, and no archive has started
    /// a footage check since it was read.
    pub fn stands(&self, epoch: u64) -> bool {
        self.epoch == epoch && self.floors.is_some() && self.checks.iter().all(Checked::stands)
    }
}

/// The engine's floors and the epoch they belong to.
#[derive(Default)]
pub struct FloorBook {
    epoch: u64,
    state: Option<StorageState>,
    floors: Floors,
    current_read: Floors,
}

impl FloorBook {
    /// Records what this footage read found of the storage. A change begins a new epoch and drops every floor read
    /// before it. Each new footage read starts with an empty `current_read`. Returns whether the evidence is complete,
    /// so floors may be read in this pass.
    pub fn storage(&mut self, state: StorageState) -> bool {
        self.current_read.clear();
        if self.state.as_ref() != Some(&state) {
            self.epoch = self.epoch.wrapping_add(1);
            self.floors.clear();
            self.state = Some(state);
        }
        self.complete()
    }

    /// Drops the evidence now: a new epoch without floors, until the next read finds the storage complete. The engine
    /// calls it as it starts applying a configuration and when a status or index read fails, as any of them may
    /// change or hide footage the floors rest on.
    pub fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.floors.clear();
        self.current_read.clear();
        self.state = None;
    }

    /// The evidence of the current epoch is complete.
    pub fn complete(&self) -> bool {
        self.state.as_ref().is_some_and(StorageState::complete)
    }

    /// `state`, read just now, is the complete evidence of the epoch already in force: nothing changed since the last
    /// read and nothing dropped the evidence meanwhile. A retired camera's catalog entry expires only on it.
    pub fn stands_on(&self, state: &StorageState) -> bool {
        self.complete() && self.state.as_ref() == Some(state)
    }

    /// Records a camera's floor, read in this epoch; ignored while the evidence is incomplete. Within an epoch a
    /// floor only rises: any other change of a camera's floor begins a new epoch, dropping every
    /// floor read before. That is one read lower than the floor already recorded (footage found earlier, as from a
    /// stream that started recording), footage gone (`Some` to `None`), and footage found for a camera that had none
    /// (`None` to `Some`: with no footage retention ages the camera, and its age cutoff may be
    /// later than the footage now found).
    ///
    /// Returns the handover to give analysis at once when the read began a new epoch, before the next camera is read:
    /// a retention commit holding the old epoch then finds it gone.
    pub fn record(&mut self, camera: &str, earliest_us: Option<i64>) -> Option<Handover> {
        if !self.complete() {
            return None;
        }
        let stands = match (self.floors.get(camera), earliest_us) {
            (None, _) | (Some(None), None) => true,
            (Some(Some(recorded)), Some(read)) => read >= *recorded,
            (Some(_), _) => false,
        };
        if !stands {
            self.epoch = self.epoch.wrapping_add(1);
            self.floors.clear();
            self.current_read.clear();
        }
        self.floors.insert(camera.to_owned(), earliest_us);
        self.current_read.insert(camera.to_owned(), earliest_us);
        (!stands).then(|| self.handover())
    }

    /// Keeps only the cameras `keep` names (the configured ones).
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.floors.retain(|camera, _| keep(camera));
        self.current_read.retain(|camera, _| keep(camera));
    }

    /// What to hand analysis.
    pub fn handover(&self) -> Handover {
        Handover {
            epoch: self.epoch,
            floors: self.complete().then(|| self.floors.clone()),
            current_read: self.complete().then(|| self.current_read.clone()),
            footage_cap: self.state.as_ref().and_then(StorageState::footage_cap),
            checks: self
                .state
                .iter()
                .flat_map(|s| &s.locations)
                .filter_map(|l| l.checks.clone())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(online: bool, recovering: bool) -> LocationState {
        LocationState {
            id: "a".into(),
            root: "/footage".into(),
            online,
            recovering,
            quota_bytes: None,
            checks: None,
        }
    }

    fn state(locations: Vec<LocationState>) -> StorageState {
        StorageState {
            locations,
            unreadable: vec![],
            changes: 1,
        }
    }

    /// A volume that is away while its index still opens gives no floors.
    #[test]
    fn a_location_whose_volume_is_away_gives_no_floors() {
        let mut book = FloorBook::default();
        assert!(!book.storage(state(vec![location(true, false), location(false, false)])));
        book.record("cam", Some(5));
        assert_eq!(book.handover().floors, None);
    }

    /// An index rebuilt at start answers before the archive's check has imported the older footage: nothing read
    /// while the check runs counts, and the floor read once it has finished (the older footage) is the one handed over.
    #[test]
    fn a_floor_read_while_recovery_runs_is_dropped_for_the_one_read_after_it() {
        let mut book = FloorBook::default();
        assert!(!book.storage(state(vec![location(true, true)])));
        book.record("cam", Some(900));
        let during = book.handover();
        assert_eq!(during.floors, None);
        assert!(book.storage(state(vec![location(true, false)])));
        assert_eq!(book.handover().floors, Some(Floors::new()));
        book.record("cam", Some(100));
        let after = book.handover();
        assert_ne!(after.epoch, during.epoch);
        assert_eq!(
            after.floors,
            Some(Floors::from([("cam".into(), Some(100))]))
        );
    }

    /// A storage change begins a new epoch: floors from before it are dropped, even when the new state is complete.
    #[test]
    fn a_storage_change_drops_the_floors_read_before_it() {
        let mut book = FloorBook::default();
        assert!(book.storage(state(vec![location(true, false)])));
        book.record("cam", Some(100));
        let before = book.handover();
        let mut moved = state(vec![location(true, false)]);
        moved.changes = 2;
        assert!(book.storage(moved.clone()));
        let after = book.handover();
        assert_ne!(after.epoch, before.epoch);
        assert_eq!(after.floors, Some(Floors::new()));
        // The same state again keeps the epoch and what was read in it.
        book.record("cam", Some(200));
        assert!(book.storage(moved));
        assert_eq!(book.handover().epoch, after.epoch);
        assert_eq!(
            book.handover().floors,
            Some(Floors::from([("cam".into(), Some(200))]))
        );
        // Starting a new sample in the same epoch resets current_read while keeping floors.
        assert_eq!(book.handover().current_read, Some(Floors::new()));
    }

    /// The first footage found for a camera retention was ageing (no footage, so its age cutoff
    /// applied) begins a new epoch, as does footage gone; a camera with no footage read again keeps it. A read that
    /// begins an epoch hands back the new handover, to give analysis at once.
    #[test]
    fn footage_found_for_a_camera_with_none_begins_a_new_epoch() {
        let mut book = FloorBook::default();
        assert!(book.storage(state(vec![location(true, false)])));
        assert!(book.record("cam", None).is_none());
        let ageing = book.handover();
        assert!(book.record("cam", None).is_none());
        assert_eq!(book.handover().epoch, ageing.epoch);
        let found = book.record("cam", Some(800)).expect("a new epoch");
        assert_ne!(found.epoch, ageing.epoch);
        assert_eq!(
            found.floors,
            Some(Floors::from([("cam".into(), Some(800))]))
        );
        let gone = book.record("cam", None).expect("a new epoch");
        assert_ne!(gone.epoch, found.epoch);
    }

    /// Within an epoch a floor only rises. One read lower (a stream that started recording with
    /// earlier footage, or no footage left) begins a new epoch, so a pass queued with the higher floor no longer
    /// stands; one read higher keeps the epoch.
    #[test]
    fn a_floor_read_lower_begins_a_new_epoch() {
        let mut book = FloorBook::default();
        assert!(book.storage(state(vec![location(true, false)])));
        book.record("cam", Some(100));
        book.record("other", Some(7));
        let first = book.handover();
        book.record("cam", Some(150));
        assert_eq!(book.handover().epoch, first.epoch);
        book.record("cam", Some(50));
        let lower = book.handover();
        assert_ne!(lower.epoch, first.epoch);
        assert_eq!(lower.floors, Some(Floors::from([("cam".into(), Some(50))])));
        book.record("cam", None);
        assert_ne!(book.handover().epoch, lower.epoch);
    }

    /// Dropping the evidence (a configuration being applied, a failed status or index read)
    /// begins a new epoch without floors at once, and the next read of the same storage begins another, with floors.
    #[test]
    fn invalidated_evidence_gives_no_floors_until_the_storage_is_read_again() {
        let mut book = FloorBook::default();
        let complete = state(vec![location(true, false)]);
        assert!(book.storage(complete.clone()));
        book.record("cam", Some(100));
        let before = book.handover();
        assert!(before.stands(before.epoch));
        book.invalidate();
        let dropped = book.handover();
        assert_ne!(dropped.epoch, before.epoch);
        assert_eq!(dropped.floors, None);
        assert!(!dropped.stands(before.epoch) && !dropped.stands(dropped.epoch));
        book.record("cam", Some(50));
        assert!(book.storage(complete));
        let again = book.handover();
        assert_ne!(again.epoch, dropped.epoch);
        assert_eq!(again.floors, Some(Floors::new()));
    }

    /// A retired camera's catalog expiry stands only on the complete evidence of the epoch in
    /// force, read again unchanged: not while a location is being checked, not on the first read of a new state, and
    /// not after the evidence was dropped.
    #[test]
    fn expiry_stands_only_on_unchanged_complete_evidence() {
        let mut book = FloorBook::default();
        let checking = state(vec![location(true, true)]);
        let complete = state(vec![location(true, false)]);
        assert!(!book.stands_on(&complete), "no evidence read yet");
        book.storage(checking.clone());
        assert!(!book.stands_on(&checking));
        assert!(
            !book.stands_on(&complete),
            "a new state read for the first time"
        );
        book.storage(complete.clone());
        assert!(book.stands_on(&complete));
        book.invalidate();
        assert!(!book.stands_on(&complete));
        book.storage(complete.clone());
        assert!(book.stands_on(&complete));
    }

    /// A planned location that could not be opened makes the evidence incomplete.
    #[test]
    fn an_unreadable_location_gives_no_floors() {
        let mut book = FloorBook::default();
        let mut s = state(vec![location(true, false)]);
        s.unreadable.push("b".into());
        assert!(!book.storage(s));
        assert_eq!(book.handover().floors, None);
    }
}
