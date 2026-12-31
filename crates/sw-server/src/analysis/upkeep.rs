//! Keeping the analysis store in step with the footage and the configuration:
//!
//! - **Retention**: [`retain`] runs `AnalysisStore::retain` with each camera's floor, the
//!   earliest retained footage over both its streams as the engine's footage read last saw it, so tracks,
//!   incidents, previews and the record of movement leave with the footage they describe, and preview packs stay under the stills space cap
//!   (`preview_max_bytes` in the analysis settings, read as each pass starts, so a new cap applies from the next pass;
//!   open packs may exceed it briefly; a pass that cannot read it prunes nothing by the cap)
//!   and the free-space reserve. It runs once the engine has handed over floors read with complete evidence
//!   ([`super::floors`]) and then every [`RETENTION_EVERY`]; while the evidence is incomplete it waits, logging so
//!   once, and a pass whose floors are stale by the time it runs does nothing. A camera the engine has not read yet
//!   is left out of the pass, so only the preview cap and the free-space step can reach it.
//! - **Age** (a camera with no footage keeps [`MAX_AGE_US`] of analysis) uses two values ([`AgeClock`]):
//!   a floor stored in the analysis store, which grows only by the monotonic time this process has run
//!   since it last advanced it, and the wall clock less [`MAX_AGE_US`]. A pass's age cutoff is the earlier of the
//!   two, so nothing younger than [`MAX_AGE_US`] by the wall clock goes, and a wall clock that jumps forward deletes
//!   nothing early, since the stored floor has not moved. The time the server was off never advances the stored
//!   floor; a clock that goes back, or a store copied to a machine whose clock is earlier, only lowers the cutoff.
//!   A new or upgraded store starts the floor at the earlier of the wall clock less [`MAX_AGE_US`] and the oldest
//!   time the store holds.
//! - **A deleted camera's data**: [`remove_deleted`] removes everything the store holds for a camera the
//!   configuration has a retirement record for (deleted, not disabled: a disabled camera is still configured and keeps
//!   its data), with `AnalysisStore::remove_camera`. The record is the camera's tombstone, which the configuration
//!   never removes (`Authorized::deleted_cameras`). A camera deleted while the server was stopped goes at the next
//!   start. A camera that is neither configured nor
//!   deleted (a configuration restored from before it was added, say) keeps its data, and the server logs that once.
//!   It runs whenever the configured or deleted cameras change, and once at start. A removal that fails stays
//!   pending and is tried again ([`PURGE_RETRY_FIRST`], doubling to [`PURGE_RETRY_MAX`]); once it commits, the store
//!   skips any later write for the camera, from any writer. The mirror is not ordered against it: its terminal changes
//!   publish whether or not the rows remain, and the next start's reconcile ends any entry left open.
//!
//! Both run on the outputs' writer thread while analysis runs, after the writes queued before them (so a removed
//! camera's last ends are stored first); otherwise on the analysis thread with a connection of its own.
use super::handle::Feed;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};
use sw_analysis_store::{AnalysisStore, RetainPass, RetentionLimits};

/// How often retention runs. A test build may shorten it with `SW_TEST_ANALYSIS_RETENTION_MS`.
pub const RETENTION_EVERY: Duration = Duration::from_secs(600);
/// How far back a camera with no footage at all keeps its analysis data (`analysis_max_age`, 31 days).
pub const MAX_AGE_US: i64 = 31 * 86_400 * 1_000_000;
/// The free-space reserve when the footage has an allocated size (a cap): this percentage of the allocation.
pub const RESERVE_PERCENT_OF_CAP: u64 = 1;
/// The free-space reserve when the footage has no cap and may fill its volume: this percentage of the size of the
/// disk holding the image packs.
pub const RESERVE_PERCENT_OF_VOLUME: u64 = 5;

/// The free space kept on the disk holding the image packs; below it the oldest sealed preview packs go first. The
/// owner's rule (2026-12-15): with the footage given an allocation (`footage_cap`, the sum of the footage locations'
/// `quota_bytes`), 1% of it, the owner having set aside that space; with none, the footage may fill its volume, so
/// 5% of the size of the disk the packs are on (`volume_bytes`). No reserve when neither is known.
pub fn free_reserve_bytes(footage_cap: Option<u64>, volume_bytes: Option<u64>) -> u64 {
    match (footage_cap, volume_bytes) {
        (Some(cap), _) => cap / 100 * RESERVE_PERCENT_OF_CAP,
        (None, Some(volume)) => volume / 100 * RESERVE_PERCENT_OF_VOLUME,
        (None, None) => 0,
    }
}

/// How long until the next retention pass.
pub fn retention_every() -> Duration {
    sw_serve::test_duration("SW_TEST_ANALYSIS_RETENTION_MS").unwrap_or(RETENTION_EVERY)
}

/// The age floor's side in this process: when it last advanced the stored floor ([`AgeClock::advance`]).
#[derive(Default)]
pub struct AgeClock {
    last: Option<Instant>,
}

impl AgeClock {
    /// Advances the store's age floor for a pass at wall time `wall_us` (monotonic `at`) and returns the pass's age
    /// cutoff, [`age_cutoff`] of it. The stored floor grows by the monotonic time since this process last advanced
    /// it, none before it first has, so neither a restart nor the time the server was off moves it. With none stored
    /// (a new or upgraded store) it starts at the earlier of `wall_us` less [`MAX_AGE_US`] and the oldest time the
    /// store holds.
    pub fn advance(
        &mut self,
        store: &mut AnalysisStore,
        wall_us: i64,
        at: Instant,
    ) -> Result<i64, sw_analysis_store::StoreError> {
        let ran = self
            .last
            .map_or(Duration::ZERO, |then| at.saturating_duration_since(then));
        let by_wall = wall_us.saturating_sub(MAX_AGE_US);
        let next = match store.age_floor()? {
            Some(stored) => {
                stored.saturating_add(i64::try_from(ran.as_micros()).unwrap_or(i64::MAX))
            }
            None => store
                .oldest_us()?
                .map_or(by_wall, |oldest| oldest.min(by_wall)),
        };
        let floor = store.set_age_floor(next)?;
        self.last = Some(at);
        Ok(age_cutoff(floor, wall_us))
    }
}

/// A pass's age cutoff: the earlier of the stored floor and `wall_us` less [`MAX_AGE_US`]. Two values, because
/// either alone fails: the wall clock can jump forward, and a floor that only follows running time can be ahead of
/// the wall clock on a store whose clock went back or that was copied to another machine.
pub fn age_cutoff(stored: i64, wall_us: i64) -> i64 {
    stored.min(wall_us.saturating_sub(MAX_AGE_US))
}

/// Incident, track, preview and movement rows one retention turn deletes at most (so also at most in one transaction).
pub const RETAIN_TURN_ROWS: u64 = 2_000;
/// Pack files one retention turn removes at most.
pub const RETAIN_TURN_PACKS: u64 = 8;
/// One retention turn's bound ([`RETAIN_TURN_ROWS`], [`RETAIN_TURN_PACKS`]).
pub const RETAIN_TURN: sw_analysis_store::RetainBudget = sw_analysis_store::RetainBudget {
    rows: RETAIN_TURN_ROWS,
    packs: RETAIN_TURN_PACKS,
};

/// Per-camera age floors for timed-still retention, built strictly from the cameras whose footage
/// read completed in the current sample (`current_floors`) and the successfully read recording
/// policies (`policies`). Cameras absent from `current_floors` are omitted so they keep all timed
/// stills until a later read completes; cameras with confirmed no footage (`None`) and a bounded
/// `max_age_us` use `now - max_age_us`; cameras with confirmed no footage and unlimited policy
/// (`None`) are omitted and bounded by the server cap only.
pub(super) fn timed_age_floors(
    current_floors: Option<&super::Floors>,
    policies: Option<&std::collections::BTreeMap<String, Option<i64>>>,
    now_us: i64,
) -> Vec<(String, i64)> {
    let (Some(floors), Some(policies)) = (current_floors, policies) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(floors.len());
    for (camera, &footage) in floors {
        let by_days = policies
            .get(camera)
            .and_then(|opt| *opt)
            .map(|max_age| now_us.saturating_sub(max_age));
        let floor = match (footage, by_days) {
            (Some(f), Some(d)) => Some(f.max(d)),
            (Some(f), None) => Some(f),
            (None, Some(d)) => Some(d),
            (None, None) => None,
        };
        if let Some(f) = floor {
            out.push((camera.clone(), f));
        }
    }
    out
}

/// The stills space cap for a retention pass from the configuration's answer: the cap, or `None` (logged once for the
/// pass) when the configuration could not be read, so the pass prunes nothing by the cap rather than by a limit
/// nobody set. The next pass reads it again.
pub(super) fn cap_for_pass(read: sw_control::Result<u64>) -> Option<u64> {
    match read {
        Ok(cap) => Some(cap),
        Err(error) => {
            eprintln!(
                "analysis retention: the stills space cap could not be read ({error}); this pass removes no stills \
                 by it"
            );
            None
        }
    }
}

/// Starts a retention pass at wall time `now` (monotonic `at`) over the cameras in `floors`, which
/// [`AnalysisStore::retain_turn`] then runs a turn at a time, with the footage's allocation, the stills location's own
/// reserve and the stills space cap as the pass was given them (none: the cap could not be read, and the pass prunes
/// nothing by it). A camera with no footage keeps its analysis from the age floor, which `age` advances first. `None`
/// (logged) when the store cannot be read.
pub fn begin(
    store: &mut AnalysisStore,
    floors: &super::Floors,
    (footage_cap, images_reserve, preview_max_bytes): (Option<u64>, u64, Option<u64>),
    age: &mut AgeClock,
    now: i64,
    at: Instant,
) -> Option<RetainPass> {
    let age_cutoff = match age.advance(store, now, at) {
        Ok(cutoff) => cutoff,
        Err(error) => {
            eprintln!("analysis retention: {error}");
            return None;
        }
    };
    let cameras: Vec<String> = floors.keys().cloned().collect();
    // Measured only on the image directory the store wrote to: an empty mount point in its place is another
    // filesystem.
    let volume = match store.image_volume() {
        Ok(volume) => volume,
        Err(error) => {
            eprintln!("analysis retention: {error}");
            return None;
        }
    };
    let space = move || {
        if volume.is_present() {
            image_space(volume.root())
        } else {
            (None, None)
        }
    };
    // A retention pass's first look at the image volume.
    sw_serve::test_hooks! { super::store::stall_hook(); }
    let (free_bytes, volume_bytes) = space();
    let limits = RetentionLimits {
        // No cap this pass when it could not be read: expiry and the reserve still run.
        preview_max_bytes: preview_max_bytes.unwrap_or(u64::MAX),
        // A camera with no footage keeps its analysis from the age cutoff ([`AgeClock`]), not from the wall clock.
        analysis_max_age_us: i64::MAX,
        free_bytes,
        // The owner's rule, or the stills' storage location's own reserve when it asks for more.
        free_reserve_bytes: free_reserve_bytes(footage_cap, volume_bytes).max(images_reserve),
    };
    let floor = |camera: &str| Some(floors.get(camera).copied().flatten().unwrap_or(age_cutoff));
    match store.retain_pass(&cameras, &floor, now, limits) {
        Ok(mut pass) => {
            // The reserve step measures again at each of its turns.
            pass.measure_free_space(move || space().0);
            Some(pass)
        }
        Err(error) => {
            eprintln!("analysis retention: {error}");
            None
        }
    }
}

/// The free and total bytes of the filesystem holding the image packs, measured on the image directory itself: `None`
/// when it cannot be measured (it does not exist yet, say), never the parent's, which can be another filesystem.
/// The free-space reserve then removes nothing.
pub fn image_space(image_root: &Path) -> (Option<u64>, Option<u64>) {
    (
        fs2::available_space(image_root).ok(),
        fs2::total_space(image_root).ok(),
    )
}

/// A retention pass in progress: the floors it was given and their epoch, and the pass, begun at its first turn.
pub(super) struct RetentionRun {
    pub(super) epoch: u64,
    pub(super) floors: super::Floors,
    pub(super) footage_cap: Option<u64>,
    /// The stills' storage location's own reserve (none without one).
    pub(super) images_reserve: u64,
    /// The stills space cap (`preview_max_bytes`) as the configuration said when the pass started: the whole pass
    /// keeps to it, and a new cap applies from the next pass. `None` when it could not be read: the pass prunes
    /// nothing by the cap ([`cap_for_pass`]).
    pub(super) preview_max_bytes: Option<u64>,
    pub(super) pass: Option<RetainPass>,
    pub(super) started: Instant,
    /// The longest of its turns so far, and the phase that took most of it ("begin" for building the pass, the age
    /// floor's lookup included, or one of [`sw_analysis_store::PhaseTimes`]).
    pub(super) longest: Duration,
    pub(super) longest_in: &'static str,
}

/// How a retention turn ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TurnEnd {
    /// The pass has more to do.
    More,
    /// The pass is over: finished, or stopped by an error (logged).
    Over,
    /// The floors no longer stand: the pass is over and nothing more was deleted.
    Stale,
}

/// The engine's floors of one epoch as a retention turn's deletions rest on them: each transaction commits only while
/// they stand ([`Feed::hold`]).
struct EpochStands<'a> {
    feed: &'a Feed,
    epoch: u64,
}

impl sw_analysis_store::Standing for EpochStands<'_> {
    fn commit(
        &self,
        commit: &mut dyn FnMut() -> Result<(), sw_analysis_store::StoreError>,
    ) -> Option<Result<(), sw_analysis_store::StoreError>> {
        self.feed.hold(self.epoch, commit)
    }
}

/// Runs the next turn of `run` on `store`, beginning its pass at the first turn. A turn whose floors no longer stand
/// when it starts, or stop standing before one of its transactions commits, deletes nothing more.
///
/// `seal` says the outputs' writer, which seals the image packs as their periods end, is not running (analysis is off
/// on every camera): the turn that begins a pass then seals the packs past their seal grace first, as the writer
/// would, so the stills space cap can remove them. While the writer runs, sealing stays with it.
pub(super) fn turn(
    store: &mut AnalysisStore,
    run: &mut RetentionRun,
    feed: &Feed,
    age: &std::sync::Mutex<AgeClock>,
    waits: &super::store::ImageWaits,
    seal: bool,
) -> TurnEnd {
    if !feed.current(run.epoch) {
        return TurnEnd::Stale;
    }
    let turn = Instant::now();
    let mut begun = Duration::ZERO;
    if run.pass.is_none() {
        if seal && let Err(error) = store.seal_due(sw_ingest::wall_clock_us()) {
            // The pass still runs: what is sealed already can go, and the next pass seals again.
            eprintln!("analysis retention: sealing image packs failed: {error}");
        }
        let mut age = age.lock().unwrap_or_else(|e| e.into_inner());
        run.pass = begin(
            store,
            &run.floors,
            (run.footage_cap, run.images_reserve, run.preview_max_bytes),
            &mut age,
            sw_ingest::wall_clock_us(),
            turn,
        );
        begun = turn.elapsed();
    }
    let Some(pass) = run.pass.as_mut() else {
        return TurnEnd::Over;
    };
    let standing = EpochStands {
        feed,
        epoch: run.epoch,
    };
    let done = store.retain_turn_standing(pass, RETAIN_TURN, &standing);
    let took = turn.elapsed();
    if took > run.longest {
        let (phase, in_phase) = pass.turn_times().slowest();
        run.longest = took;
        run.longest_in = if begun > in_phase { "begin" } else { phase };
    }
    match done {
        Ok(sw_analysis_store::Turn::More) => TurnEnd::More,
        Ok(sw_analysis_store::Turn::Finished) => {
            VOLUME_WAIT_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
            super::store::note_image_wait(waits, None);
            finished(pass, (run.longest, run.longest_in), run.started.elapsed());
            TurnEnd::Over
        }
        Ok(sw_analysis_store::Turn::Stale) => TurnEnd::Stale,
        // The store has held pictures and its image directory is not verified: the whole pass waits,
        // logged once until a pass finishes again.
        Err(error @ sw_analysis_store::StoreError::ImageVolumeAway(_)) => {
            // Not mounted, or mounted but not verified as the store's.
            let wait = super::store::image_wait(store);
            let why = wait
                .as_ref()
                .map_or_else(|| error.to_string(), |w| w.message.clone());
            super::store::note_image_wait(waits, wait);
            if !VOLUME_WAIT_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!("analysis retention waits: {why}");
            }
            TurnEnd::Over
        }
        Err(error) => {
            eprintln!("analysis retention: {error}");
            TurnEnd::Over
        }
    }
}

/// Whether the wait for the image directory has been logged since the last finished pass.
static VOLUME_WAIT_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Logs what a finished pass removed, in how many turns, the longest of them and its slowest phase, and how long the
/// pass took in all.
pub fn finished(pass: &RetainPass, longest: (Duration, &str), took: Duration) {
    let r = pass.report();
    if r.incidents + r.tracks + r.previews + r.movement + r.packs_removed + r.runs + r.bad_rows > 0
    {
        eprintln!(
            "analysis retention removed {} incidents, {} tracks, {} previews, {} minutes of movement, {} image packs ({} bytes) and {} runs, and skipped {} bad pack rows, in {} turns (the longest {} ms, most of it in {}) over {} ms",
            r.incidents,
            r.tracks,
            r.previews,
            r.movement,
            r.packs_removed,
            r.bytes_freed,
            r.runs,
            r.bad_rows,
            pass.turns(),
            longest.0.as_millis(),
            longest.1,
            took.as_millis()
        );
    }
}

/// The cameras as the configuration has them: configured (enabled or not), and deleted for good.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Membership {
    pub configured: BTreeSet<String>,
    pub deleted: BTreeSet<String>,
}

/// The first wait before a failed removal of a deleted camera's data is tried again; it doubles to [`PURGE_RETRY_MAX`].
pub const PURGE_RETRY_FIRST: Duration = Duration::from_secs(5);
/// The longest wait between tries.
pub const PURGE_RETRY_MAX: Duration = Duration::from_secs(300);

/// How often the startup pack check that waits for the image volume is tried again.
pub const REPAIR_RETRY: Duration = Duration::from_secs(60);

/// How long until a waiting pack check is tried again ([`REPAIR_RETRY`]; a test build may shorten it with
/// `SW_TEST_ANALYSIS_IMAGES_MS`, which also paces the running analysis's look at its image directory).
pub fn repair_retry() -> Duration {
    sw_serve::test_duration("SW_TEST_ANALYSIS_IMAGES_MS").unwrap_or(REPAIR_RETRY)
}

/// Closes every deleted camera to the writers, in the database only: each is recorded retired
/// ([`AnalysisStore::retire_camera`]), so from the commit on no writer, on any connection, adds a row or a picture for
/// it, while its rows and pictures stay until [`remove_deleted`] removes them. Run on the outputs writer's own
/// connection, it cannot be refused by the stills' worker. A deleted camera already removed is left as it is. Returns
/// whether every record committed; one that did not is tried again with the removal.
pub fn close_deleted(store: &mut AnalysisStore, membership: &Membership) -> bool {
    let mut done = true;
    for camera in &membership.deleted {
        let closed = store.is_removed(camera).and_then(|removed| {
            if removed {
                Ok(false)
            } else {
                store.retire_camera(camera)
            }
        });
        if let Err(error) = closed {
            eprintln!("analysis: closing deleted camera {camera} to writers: {error}");
            done = false;
        }
    }
    done
}

/// Removes the data of every camera the store holds that `membership` lists as deleted, logging each. A camera the
/// store holds that is neither configured nor deleted is kept, logged once per camera through `logged`. Returns
/// whether every removal committed: a failed one (a writer lock another process held past the busy timeout, say) is
/// tried again by the caller, and the configuration's record keeps it pending across restarts.
pub fn remove_deleted(
    store: &mut AnalysisStore,
    membership: &Membership,
    logged: &mut BTreeSet<String>,
) -> bool {
    let cameras = match store.cameras() {
        Ok(cameras) => cameras,
        Err(error) => {
            eprintln!("analysis: listing the store's cameras: {error}");
            return false;
        }
    };
    let mut done = true;
    for camera in &cameras {
        if membership.deleted.contains(camera) || membership.configured.contains(camera) {
            continue;
        }
        if logged.insert(camera.clone()) {
            eprintln!(
                "analysis data for unknown camera {camera} kept: the configuration neither has it nor records it as deleted"
            );
        }
    }
    // Every retirement gets its record in the store, a camera with no rows too: a writer that
    // chose the camera before the purge, such as a replay, must find it removed when it first writes. A removal whose
    // rows went but whose files did not is finished too.
    let files_pending = match store.removed_files_pending() {
        Ok(pending) => pending,
        Err(error) => {
            eprintln!("analysis: listing removed cameras whose files remain: {error}");
            return false;
        }
    };
    for camera in &membership.deleted {
        let holds = cameras.binary_search(camera).is_ok();
        if !holds && files_pending.binary_search(camera).is_err() {
            match store.is_removed(camera) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    eprintln!(
                        "analysis: reading whether deleted camera {camera} was removed: {error}"
                    );
                    done = false;
                    continue;
                }
            }
        }
        match store.remove_camera(camera) {
            Ok(r) if holds => eprintln!(
                "analysis data of deleted camera {camera} removed: {} incidents, {} tracks, {} snapshots, {} previews, {} image packs",
                r.incidents, r.tracks, r.snapshots, r.previews, r.packs
            ),
            Ok(_) => {}
            Err(error) => {
                eprintln!("analysis: removing deleted camera {camera}'s data: {error}");
                done = false;
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const SEC: i64 = 1_000_000;
    /// The default stills space cap.
    const CAP: u64 = 20_000_000_000;

    /// The owner's reserve rule: 1% of the footage's allocation when it has one, whatever the disk's size; 5% of the
    /// image disk's size when it has none; nothing when neither is known.
    #[test]
    fn the_reserve_is_a_percent_of_the_allocation_or_five_of_the_volume() {
        const GB: u64 = 1_000_000_000;
        // The owner's example: 500 GB allocated, 5 GB kept free.
        assert_eq!(free_reserve_bytes(Some(500 * GB), Some(2_000 * GB)), 5 * GB);
        assert_eq!(free_reserve_bytes(Some(500 * GB), None), 5 * GB);
        // No allocation: 5% of a 2 TB disk.
        assert_eq!(free_reserve_bytes(None, Some(2_000 * GB)), 100 * GB);
        assert_eq!(free_reserve_bytes(None, None), 0);
    }

    /// The footage cap is the sum of the locations' caps, and none when no location has one.
    #[test]
    fn the_footage_cap_sums_the_capped_locations() {
        use super::super::{LocationState, StorageState};
        let location = |quota_bytes| LocationState {
            id: "a".into(),
            root: "/footage".into(),
            online: true,
            recovering: false,
            quota_bytes,
            checks: None,
        };
        let state = |locations| StorageState {
            locations,
            unreadable: vec![],
            changes: 1,
        };
        assert_eq!(
            state(vec![location(None), location(None)]).footage_cap(),
            None
        );
        assert_eq!(
            state(vec![
                location(Some(300)),
                location(None),
                location(Some(200))
            ])
            .footage_cap(),
            Some(500)
        );
    }

    /// An ended incident of `camera` from `start_us` to `end_us`, in a replay run of its own.
    fn seed_incident(store: &mut AnalysisStore, camera: &str, start_us: i64, end_us: i64) {
        use sw_analysis_store::{IncidentRow, NewRun, RunKind, WriteOp};
        let run = store
            .start_replay(NewRun {
                kind: RunKind::Replay,
                model: "fake@1".to_owned(),
                model_sha256: "1".repeat(64),
                compute: "ane".to_owned(),
                label: None,
                started_us: start_us,
            })
            .unwrap()
            .id;
        store
            .apply(vec![WriteOp::Incident(IncidentRow {
                uuid: uuid::Uuid::new_v4(),
                run,
                camera: camera.to_owned(),
                kind: "object".to_owned(),
                start_us,
                end_us: Some(end_us),
                activity_start_us: start_us,
                activity_end_us: end_us,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("quiet".to_owned()),
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap();
    }

    /// The starts of the incidents the store in data directory `data` holds, read on a connection of the test's own.
    fn incidents(data: &Path) -> Vec<i64> {
        let (db, _) = crate::analysis_config::store_paths(data);
        let conn = rusqlite::Connection::open(db).unwrap();
        let mut stmt = conn.prepare("SELECT start_us FROM incidents").unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// One whole retention pass at wall time `wall` (monotonic `at`) for a camera with no footage.
    fn pass_without_footage(
        store: &mut AnalysisStore,
        age: &mut AgeClock,
        wall: i64,
        at: Instant,
    ) -> sw_analysis_store::RetentionReport {
        let floors = super::super::Floors::from([("cam".to_owned(), None)]);
        let mut pass = begin(store, &floors, (None, 0, Some(CAP)), age, wall, at).unwrap();
        while !store
            .retain_turn(&mut pass, sw_analysis_store::RetainBudget::UNLIMITED)
            .unwrap()
        {}
        pass.report().clone()
    }

    const HOUR: i64 = 3_600 * SEC;
    const DAY: i64 = 24 * HOUR;
    /// A wall time to start from.
    const WALL: i64 = 1_800_000_000 * SEC;

    /// A wall clock that jumps 40 days forward and stays there moves the age floor only as fast
    /// as real time. Over 60 passes ten minutes apart (ten hours), only what is ten hours past the old floor goes.
    #[test]
    fn a_forward_clock_jump_held_for_many_passes_removes_nothing_beyond_real_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        let floor = WALL - MAX_AGE_US;
        seed_incident(&mut store, "cam", floor - HOUR, floor - HOUR + 60 * SEC);
        for h in 1..=30 {
            seed_incident(
                &mut store,
                "cam",
                floor + h * HOUR,
                floor + h * HOUR + 60 * SEC,
            );
        }
        store.set_age_floor(floor).unwrap();
        let mut age = AgeClock::default();
        let start = Instant::now();
        let first = pass_without_footage(&mut store, &mut age, WALL, start);
        assert_eq!(first.incidents, 1, "the incident before the floor goes");
        for k in 1..=60i64 {
            let ran = Duration::from_secs(600 * k as u64);
            let wall = WALL + 40 * DAY + 600 * SEC * k;
            pass_without_footage(&mut store, &mut age, wall, start + ran);
        }
        assert_eq!(store.age_floor().unwrap(), Some(floor + 10 * HOUR));
        let kept = incidents(dir.path());
        assert_eq!(kept.len(), 21, "only ten hours went: {kept:?}");
        assert_eq!(kept.iter().min(), Some(&(floor + 10 * HOUR)));
    }

    /// A restart does not advance the age floor, however long the server was off; the new
    /// process advances it only by the time it has run since.
    #[test]
    fn a_restart_does_not_advance_the_age_floor() {
        let dir = tempfile::tempdir().unwrap();
        let floor = WALL - MAX_AGE_US;
        let start = Instant::now();
        {
            let mut store = super::super::store::open(dir.path()).unwrap();
            seed_incident(&mut store, "cam", floor - DAY, floor - DAY + 60 * SEC);
            store.set_age_floor(floor).unwrap();
            let mut age = AgeClock::default();
            pass_without_footage(&mut store, &mut age, WALL, start);
            let later = start + Duration::from_secs(600);
            pass_without_footage(&mut store, &mut age, WALL + 600 * SEC, later);
            assert_eq!(store.age_floor().unwrap(), Some(floor + 600 * SEC));
        }
        // Five days off, then a new process with a store opened again.
        let mut store = super::super::store::open(dir.path()).unwrap();
        let mut age = AgeClock::default();
        let wall = WALL + 600 * SEC + 5 * DAY;
        let restarted = start + Duration::from_secs(1_200);
        pass_without_footage(&mut store, &mut age, wall, restarted);
        assert_eq!(store.age_floor().unwrap(), Some(floor + 600 * SEC));
        let later = restarted + Duration::from_secs(600);
        pass_without_footage(&mut store, &mut age, wall + 600 * SEC, later);
        assert_eq!(store.age_floor().unwrap(), Some(floor + 1_200 * SEC));
    }

    /// A store with no age floor yet (new, or from before it existed) starts it at the oldest
    /// time it holds when that is older than 31 days, so its first pass removes nothing by age.
    #[test]
    fn a_fresh_store_removes_nothing_by_age_on_its_first_pass() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        seed_incident(
            &mut store,
            "cam",
            WALL - 60 * DAY,
            WALL - 60 * DAY + 60 * SEC,
        );
        seed_incident(
            &mut store,
            "cam",
            WALL - 40 * DAY,
            WALL - 40 * DAY + 60 * SEC,
        );
        assert_eq!(store.age_floor().unwrap(), None);
        let mut age = AgeClock::default();
        let report = pass_without_footage(&mut store, &mut age, WALL, Instant::now());
        assert_eq!(report.incidents, 0);
        assert_eq!(incidents(dir.path()).len(), 2);
        assert_eq!(store.age_floor().unwrap(), Some(WALL - 60 * DAY));
    }

    /// A fresh store whose oldest analysis is a minute old starts its floor 31 days back, not at
    /// that minute, so a wall clock that then jumps 40 days forward deletes nothing.
    #[test]
    fn a_fresh_store_keeps_a_minute_old_incident_through_a_forward_jump() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        seed_incident(&mut store, "cam", WALL - 60 * SEC, WALL - 30 * SEC);
        let mut age = AgeClock::default();
        let start = Instant::now();
        pass_without_footage(&mut store, &mut age, WALL, start);
        assert_eq!(store.age_floor().unwrap(), Some(WALL - MAX_AGE_US));
        for k in 1..=6u64 {
            let wall = WALL + 40 * DAY + 600 * SEC * k as i64;
            let at = start + Duration::from_secs(600 * k);
            let report = pass_without_footage(&mut store, &mut age, wall, at);
            assert_eq!(report.incidents, 0, "pass {k}");
        }
        assert_eq!(incidents(dir.path()), [WALL - 60 * SEC]);
    }

    /// A store from before the age floor existed (its table dropped here) starts the floor at the
    /// earlier of 31 days back and its oldest analysis: an hour-old incident stays, and a 40-day-old one waits for
    /// running time to reach it.
    #[test]
    fn an_upgraded_store_seeds_its_floor_and_deletes_nothing_recent() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        {
            let mut store = super::super::store::open(dir.path()).unwrap();
            seed_incident(
                &mut store,
                "cam",
                WALL - 40 * DAY,
                WALL - 40 * DAY + 60 * SEC,
            );
            seed_incident(&mut store, "cam", WALL - HOUR, WALL - HOUR + 60 * SEC);
        }
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("DROP TABLE running_age_floor; UPDATE meta SET schema_version = 2;")
            .unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        let mut age = AgeClock::default();
        let start = Instant::now();
        let first = pass_without_footage(&mut store, &mut age, WALL, start);
        assert_eq!(first.incidents, 0);
        assert_eq!(store.age_floor().unwrap(), Some(WALL - 40 * DAY));
        // Nine days of running later both clocks agree the old incident is past 31 days; the recent one stays.
        let later = start + Duration::from_secs(9 * 86_400 + 3_600);
        let report = pass_without_footage(&mut store, &mut age, WALL + 9 * DAY + HOUR, later);
        assert_eq!(report.incidents, 1);
        assert_eq!(incidents(dir.path()), [WALL - HOUR]);
        // An upgraded store whose oldest analysis is recent starts the floor 31 days back, not at that analysis.
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        {
            let mut store = super::super::store::open(dir.path()).unwrap();
            seed_incident(&mut store, "cam", WALL - HOUR, WALL - HOUR + 60 * SEC);
        }
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("DROP TABLE running_age_floor; UPDATE meta SET schema_version = 2;")
            .unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        let mut age = AgeClock::default();
        pass_without_footage(&mut store, &mut age, WALL, Instant::now());
        assert_eq!(store.age_floor().unwrap(), Some(WALL - MAX_AGE_US));
    }

    /// A schema 2 store from a development build whose age floor was written by the old rule (at
    /// the start of its oldest analysis, here a one-minute-old incident) is reseeded by the upgrade, so ten minutes of
    /// running and then a 40-day forward jump of the wall clock keep that incident.
    #[test]
    fn a_floor_written_by_the_old_rule_is_reseeded_by_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        {
            let mut store = super::super::store::open(dir.path()).unwrap();
            seed_incident(&mut store, "cam", WALL - 60 * SEC, WALL);
        }
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(&format!(
                "DROP TABLE IF EXISTS running_age_floor;
                 CREATE TABLE IF NOT EXISTS age_floor(singleton INTEGER PRIMARY KEY CHECK(singleton=1), floor_us INTEGER NOT NULL);
                 INSERT OR REPLACE INTO age_floor(singleton, floor_us) VALUES (1, {});
                 UPDATE meta SET schema_version = 2;",
                WALL - 60 * SEC
            ))
            .unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        let mut age = AgeClock::default();
        let start = Instant::now();
        let first = pass_without_footage(&mut store, &mut age, WALL, start);
        assert_eq!(first.incidents, 0);
        let later = start + Duration::from_secs(600);
        let report = pass_without_footage(&mut store, &mut age, WALL + 40 * DAY + 600 * SEC, later);
        assert_eq!(report.incidents, 0);
        assert_eq!(incidents(dir.path()), [WALL - 60 * SEC]);
    }

    /// A store copied to a machine whose clock is a month earlier keeps everything that machine's
    /// clock says is younger than 31 days, whatever floor the store brought with it.
    #[test]
    fn a_store_copied_to_a_machine_a_month_behind_deletes_nothing_recent() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        store.set_age_floor(WALL - MAX_AGE_US).unwrap();
        let there = WALL - 30 * DAY;
        // Ten days old on the new machine's clock, 40 by the old one's.
        seed_incident(
            &mut store,
            "cam",
            there - 10 * DAY,
            there - 10 * DAY + 60 * SEC,
        );
        let mut age = AgeClock::default();
        let start = Instant::now();
        for k in 0..3u64 {
            let at = start + Duration::from_secs(600 * k);
            let report =
                pass_without_footage(&mut store, &mut age, there + 600 * SEC * k as i64, at);
            assert_eq!(report.incidents, 0, "pass {k}");
        }
        assert_eq!(incidents(dir.path()).len(), 1);
    }

    /// The ordinary case, clocks right and the server running: an incident 32 days old by both
    /// clocks goes once the running time has carried the floor past it.
    #[test]
    fn an_incident_past_31_days_by_both_clocks_goes_after_enough_running_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = super::super::store::open(dir.path()).unwrap();
        seed_incident(
            &mut store,
            "cam",
            WALL - 32 * DAY,
            WALL - 32 * DAY + 60 * SEC,
        );
        seed_incident(
            &mut store,
            "cam",
            WALL - 30 * DAY,
            WALL - 30 * DAY + 60 * SEC,
        );
        let mut age = AgeClock::default();
        let start = Instant::now();
        let first = pass_without_footage(&mut store, &mut age, WALL, start);
        assert_eq!(
            first.incidents, 0,
            "the floor starts at the oldest incident"
        );
        let later = start + Duration::from_secs(86_400 + 600);
        let report = pass_without_footage(&mut store, &mut age, WALL + DAY + 600 * SEC, later);
        assert_eq!(report.incidents, 1);
        assert_eq!(incidents(dir.path()), [WALL - 30 * DAY]);
    }

    /// The purge of a deleted camera the store holds nothing for still
    /// records it as removed, so a replay that chose the camera before the purge, writing its settings on a
    /// connection of its own afterwards, adds nothing.
    #[test]
    fn a_deleted_camera_with_no_rows_is_recorded_so_a_later_write_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        let mut replay = AnalysisStore::open(&db, &root).unwrap();
        let run = replay
            .start_replay(sw_analysis_store::NewRun {
                kind: sw_analysis_store::RunKind::Replay,
                model: "fake@1".to_owned(),
                model_sha256: "1".repeat(64),
                compute: "ane".to_owned(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let membership = Membership {
            deleted: BTreeSet::from(["gone".to_owned()]),
            ..Membership::default()
        };
        assert!(remove_deleted(
            &mut store,
            &membership,
            &mut BTreeSet::new()
        ));
        assert!(store.is_removed("gone").unwrap());
        replay
            .apply(vec![sw_analysis_store::WriteOp::CameraSettings {
                camera: "gone".to_owned(),
                run,
                from_us: 1_000,
                settings: "{}".to_owned(),
            }])
            .unwrap();
        assert_eq!(store.cameras().unwrap(), Vec::<String>::new());
        // A second sweep finds it recorded and leaves it alone.
        assert!(remove_deleted(
            &mut store,
            &membership,
            &mut BTreeSet::new()
        ));
    }

    /// The cameras the store holds incidents for.
    fn incident_cameras(data: &Path) -> Vec<String> {
        let (db, _) = crate::analysis_config::store_paths(data);
        let conn = rusqlite::Connection::open(db).unwrap();
        let mut stmt = conn
            .prepare("SELECT DISTINCT camera FROM incidents ORDER BY camera")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// A deleted camera's rows and pictures go at the next sweep, and no later write brings any back.
    #[test]
    fn a_deleted_cameras_rows_and_pictures_go_and_stay_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        for camera in ["cam", "gone"] {
            seed_incident(&mut store, camera, 10 * SEC, 20 * SEC);
            store
                .append_preview(
                    camera,
                    15 * SEC,
                    sw_analysis_store::Image {
                        width: 64,
                        height: 36,
                        bytes: b"picture".to_vec(),
                    },
                    "image/webp",
                )
                .unwrap();
        }
        let membership = Membership {
            configured: BTreeSet::from(["cam".to_owned()]),
            deleted: BTreeSet::from(["gone".to_owned()]),
        };
        let mut logged = BTreeSet::new();
        assert!(remove_deleted(&mut store, &membership, &mut logged));
        seed_incident(&mut store, "gone", 30 * SEC, 40 * SEC);
        assert!(remove_deleted(&mut store, &membership, &mut logged));
        assert_eq!(incident_cameras(dir.path()), ["cam"]);
        assert!(root.join("preview/cam").is_dir());
        assert!(!root.join("preview/gone").exists());
        assert!(logged.is_empty(), "no camera was unknown: {logged:?}");
    }

    /// Retention keeps applying to a retired camera's rows: the engine's floors list it while the catalog holds
    /// it (its footage is read like any camera's), so its rows before its earliest footage go; with no footage left,
    /// the age cutoff applies; and the preview cap reaches its packs as any camera's.
    #[test]
    fn retention_trims_a_retired_cameras_rows_by_floor_age_and_cap() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        let floor = WALL - DAY;
        let age_floor = WALL - MAX_AGE_US;
        for camera in ["with_footage", "without"] {
            seed_incident(
                &mut store,
                camera,
                age_floor - HOUR,
                age_floor - HOUR + 60 * SEC,
            );
            seed_incident(&mut store, camera, floor - HOUR, floor - HOUR + 60 * SEC);
            seed_incident(&mut store, camera, floor + HOUR, floor + HOUR + 60 * SEC);
            for at in [floor - 2 * HOUR, floor + 2 * HOUR] {
                store
                    .append_preview(
                        camera,
                        at,
                        sw_analysis_store::Image {
                            width: 64,
                            height: 36,
                            bytes: b"picture".to_vec(),
                        },
                        "image/webp",
                    )
                    .unwrap();
            }
            assert!(store.retire_camera(camera).unwrap());
        }
        store.set_age_floor(age_floor).unwrap();
        let floors = super::super::Floors::from([
            ("with_footage".to_owned(), Some(floor)),
            ("without".to_owned(), None),
        ]);
        let mut age = AgeClock::default();
        let mut pass = begin(
            &mut store,
            &floors,
            (None, 0, Some(CAP)),
            &mut age,
            WALL,
            Instant::now(),
        )
        .unwrap();
        while !store
            .retain_turn(&mut pass, sw_analysis_store::RetainBudget::UNLIMITED)
            .unwrap()
        {}
        let mut kept = incidents(dir.path());
        kept.sort_unstable();
        // The footage floor took two of the first camera's; the age cutoff one of the second's.
        assert_eq!(
            kept,
            [floor - HOUR, floor + HOUR, floor + HOUR],
            "{:?}",
            pass.report()
        );
        assert_eq!(pass.report().incidents, 3);
        // The preview cap: with a cap of nothing, every sealed preview pack goes, the retired cameras' too.
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("UPDATE packs SET sealed = 1 WHERE kind = 'preview'", [])
            .unwrap();
        let packs = |conn: &rusqlite::Connection| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM packs WHERE kind = 'preview'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(packs(&conn) > 0);
        store
            .retain(
                &[],
                &|_| None,
                WALL,
                sw_analysis_store::RetentionLimits {
                    preview_max_bytes: 0,
                    analysis_max_age_us: i64::MAX,
                    free_bytes: None,
                    free_reserve_bytes: 0,
                },
            )
            .unwrap();
        assert_eq!(packs(&conn), 0);
    }

    /// A pass keeps the preview packs under the cap it was given, oldest first, and a lowered cap removes more at
    /// the next pass; the open pack stays even while it alone is over the cap.
    #[test]
    fn a_lowered_stills_cap_removes_the_oldest_packs_at_the_next_pass() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        // Four hourly packs of one still each, the last left open.
        for hour in 0..4 {
            store
                .append_preview(
                    "cam",
                    hour * HOUR + 10 * SEC,
                    sw_analysis_store::Image {
                        width: 64,
                        height: 36,
                        bytes: vec![7; 1_000],
                    },
                    "image/webp",
                )
                .unwrap();
        }
        store.seal_due(3 * HOUR + 60 * SEC).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        let packs = |conn: &rusqlite::Connection| -> Vec<(i64, i64, bool)> {
            let mut q = conn
                .prepare("SELECT first_us, bytes, sealed FROM packs WHERE kind = 'preview' ORDER BY first_us")
                .unwrap();
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let all = packs(&conn);
        assert_eq!(all.len(), 4);
        assert_eq!(all.iter().filter(|p| p.2).count(), 3, "{all:?}");
        let pack = u64::try_from(all[0].1).unwrap();
        let total: u64 = all.iter().map(|p| u64::try_from(p.1).unwrap()).sum();
        let floors = super::super::Floors::from([("cam".to_owned(), Some(0))]);
        let pass = |store: &mut AnalysisStore, cap: u64| {
            let mut age = AgeClock::default();
            let mut pass = begin(
                store,
                &floors,
                (None, 0, Some(cap)),
                &mut age,
                WALL,
                Instant::now(),
            )
            .unwrap();
            while !store
                .retain_turn(&mut pass, sw_analysis_store::RetainBudget::UNLIMITED)
                .unwrap()
            {}
            pass.report().packs_removed
        };
        // At the cap: nothing goes.
        assert_eq!(pass(&mut store, total), 0);
        // Lowered to three packs' worth, then to one: the oldest go first, until the total is under it.
        assert_eq!(pass(&mut store, 3 * pack), 1);
        let kept = packs(&conn);
        assert_eq!(
            kept.iter().map(|p| p.0).collect::<Vec<_>>(),
            [HOUR + 10 * SEC, 2 * HOUR + 10 * SEC, 3 * HOUR + 10 * SEC]
        );
        assert!(
            kept.iter()
                .map(|p| u64::try_from(p.1).unwrap())
                .sum::<u64>()
                <= 3 * pack
        );
        // Below the open pack alone: every sealed pack goes, and the open one stays over the cap until it seals.
        assert_eq!(pass(&mut store, pack / 2), 2);
        let kept = packs(&conn);
        assert_eq!(kept.len(), 1);
        assert!(!kept[0].2, "the open pack stays");
        assert!(u64::try_from(kept[0].1).unwrap() > pack / 2);
    }

    /// A pass whose cap could not be read prunes nothing by it. Three sealed packs of 10 GB each are
    /// over the 20 GB default a failed read used to fall back to, and they all stay; with a cap read, the oldest goes.
    #[test]
    fn a_failed_cap_read_prunes_no_stills_by_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        for hour in 0..4 {
            store
                .append_preview(
                    "cam",
                    hour * HOUR + 10 * SEC,
                    sw_analysis_store::Image {
                        width: 64,
                        height: 36,
                        bytes: vec![7; 1_000],
                    },
                    "image/webp",
                )
                .unwrap();
        }
        store.seal_due(3 * HOUR + 60 * SEC).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        // The packs' recorded sizes, which the cap is measured by: 10 GB each.
        conn.execute(
            "UPDATE packs SET bytes = 10000000000 WHERE kind = 'preview'",
            [],
        )
        .unwrap();
        let count = |conn: &rusqlite::Connection| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM packs WHERE kind = 'preview'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let floors = super::super::Floors::from([("cam".to_owned(), Some(0))]);
        let pass = |store: &mut AnalysisStore, cap: Option<u64>| {
            let mut age = AgeClock::default();
            let mut pass = begin(
                store,
                &floors,
                (None, 0, cap),
                &mut age,
                WALL,
                Instant::now(),
            )
            .unwrap();
            while !store
                .retain_turn(&mut pass, sw_analysis_store::RetainBudget::UNLIMITED)
                .unwrap()
            {}
            pass.report().packs_removed
        };
        let failed = cap_for_pass(Err(sw_control::Error::Unavailable));
        assert_eq!(failed, None);
        assert_eq!(pass(&mut store, failed), 0);
        assert_eq!(count(&conn), 4);
        // The next pass reads the cap: the default would remove the oldest sealed packs.
        let read = cap_for_pass(Ok(sw_api::DEFAULT_PREVIEW_MAX_BYTES.into()));
        assert_eq!(read, Some(20_000_000_000));
        assert!(pass(&mut store, read) > 0);
        assert!(count(&conn) < 4);
    }

    /// Free space is measured on the image directory itself; one that cannot be measured (here,
    /// not there yet) gives no measurement, never its parent's.
    #[test]
    fn free_space_is_measured_on_the_image_directory_only() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(image_space(&dir.path().join("analysis")), (None, None));
        let (free, total) = image_space(dir.path());
        assert!(free.is_some() && total.is_some());
    }

    /// With the image volume away and an empty mount point in its place,
    /// the pass waits (the store has held pictures and its directory is not verified) and removes nothing; with the
    /// volume back the reserve removes what it did before.
    #[test]
    fn the_reserve_removes_nothing_while_the_image_volume_is_away() {
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        store
            .append_preview(
                "cam",
                HOUR + 10 * SEC,
                sw_analysis_store::Image {
                    width: 64,
                    height: 36,
                    bytes: b"picture".to_vec(),
                },
                "image/webp",
            )
            .unwrap();
        store.seal_due(2 * HOUR + 60 * SEC).unwrap();
        // An allocation so large that its 1% reserve is never met: the reserve removes every sealed pack it measures.
        let floors = super::super::Floors::from([("cam".to_owned(), Some(0))]);
        let packs_removed = |store: &mut AnalysisStore| {
            let mut age = AgeClock::default();
            let mut pass = begin(
                store,
                &floors,
                (Some(u64::MAX), 0, Some(CAP)),
                &mut age,
                WALL,
                Instant::now(),
            )
            .unwrap();
            while !store.retain_turn(&mut pass, sw_analysis_store::RetainBudget::UNLIMITED)? {}
            Ok::<_, sw_analysis_store::StoreError>(pass.report().packs_removed)
        };
        let away = dir.path().join("away");
        std::fs::rename(&root, &away).unwrap();
        std::fs::create_dir(&root).unwrap();
        assert!(
            matches!(
                packs_removed(&mut store),
                Err(sw_analysis_store::StoreError::ImageVolumeAway(_))
            ),
            "the pass ran on the empty mount point"
        );
        assert!(root.join("preview").read_dir().is_err());
        std::fs::remove_dir(&root).unwrap();
        std::fs::rename(&away, &root).unwrap();
        assert_eq!(packs_removed(&mut store).unwrap(), 1);
    }

    /// A purge that committed its rows but could not unlink the camera's image directory keeps
    /// the cleanup pending with the camera's record, and the retry finishes it although no rows remain.
    #[cfg(unix)]
    #[test]
    fn a_purge_whose_files_remain_finishes_them_on_the_retry() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        seed_incident(&mut store, "gone", 10 * SEC, 20 * SEC);
        store
            .append_preview(
                "gone",
                15 * SEC,
                sw_analysis_store::Image {
                    width: 64,
                    height: 36,
                    bytes: b"picture".to_vec(),
                },
                "image/webp",
            )
            .unwrap();
        let previews = root.join("preview");
        assert!(previews.join("gone").is_dir());
        let membership = Membership {
            deleted: BTreeSet::from(["gone".to_owned()]),
            ..Membership::default()
        };
        // The camera's directory cannot be unlinked from its parent: the rows go, the directory stays.
        std::fs::set_permissions(&previews, std::fs::Permissions::from_mode(0o555)).unwrap();
        let first = remove_deleted(&mut store, &membership, &mut BTreeSet::new());
        std::fs::set_permissions(&previews, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!first, "a purge that left its files reported success");
        assert_eq!(store.cameras().unwrap(), Vec::<String>::new());
        assert!(previews.join("gone").exists());
        assert_eq!(store.removed_files_pending().unwrap(), vec!["gone"]);
        // The retry finds no rows but the pending files, and removes them.
        assert!(remove_deleted(
            &mut store,
            &membership,
            &mut BTreeSet::new()
        ));
        assert!(!previews.join("gone").exists());
        assert_eq!(store.removed_files_pending().unwrap(), Vec::<String>::new());
    }

    /// With the outputs' writer absent, open preview packs past their seal grace are never sealed
    /// by it, so the cap could not remove them. A pass told the writer is running leaves them open and removes
    /// nothing; one told it is absent seals them first and then keeps under the cap, oldest first.
    #[test]
    fn without_the_writer_a_pass_seals_expired_packs_and_then_keeps_the_cap() {
        use super::super::floors::{Floors, Handover};
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        // Four hourly packs, every one still open (no writer sealed them), recorded at 10 GB each.
        for hour in 0..4 {
            store
                .append_preview(
                    "cam",
                    hour * HOUR + 10 * SEC,
                    sw_analysis_store::Image {
                        width: 64,
                        height: 36,
                        bytes: vec![7; 1_000],
                    },
                    "image/webp",
                )
                .unwrap();
        }
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE packs SET bytes = 10000000000 WHERE kind = 'preview'",
            [],
        )
        .unwrap();
        let packs = |conn: &rusqlite::Connection| -> (i64, i64) {
            conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(sealed), 0) FROM packs WHERE kind = 'preview'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(packs(&conn), (4, 0));
        let floors = Floors::from([("cam".to_owned(), Some(0))]);
        let feed = Feed::new();
        feed.set_floors(Handover {
            epoch: 1,
            floors: Some(floors.clone()),
            current_read: Some(floors.clone()),
            footage_cap: None,
            checks: vec![],
        });
        let age = std::sync::Mutex::new(AgeClock::default());
        let pass = |store: &mut AnalysisStore, seal: bool| {
            let mut run = RetentionRun {
                epoch: 1,
                floors: floors.clone(),
                footage_cap: None,
                images_reserve: 0,
                preview_max_bytes: Some(20_000_000_000),
                pass: None,
                started: Instant::now(),
                longest: Duration::ZERO,
                longest_in: "none",
            };
            let waits = super::super::store::ImageWaits::default();
            while turn(store, &mut run, &feed, &age, &waits, seal) == TurnEnd::More {}
        };
        // The writer runs: sealing is its, and open packs are not the cap's.
        pass(&mut store, false);
        assert_eq!(packs(&conn), (4, 0));
        // The writer is absent: every pack is long past its grace, so all four seal, and the two oldest go to bring
        // 40 GB under 20 GB.
        pass(&mut store, true);
        assert_eq!(packs(&conn), (2, 2));
        let kept: Vec<i64> = conn
            .prepare("SELECT first_us FROM packs WHERE kind = 'preview' ORDER BY first_us")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(kept, [2 * HOUR + 10 * SEC, 3 * HOUR + 10 * SEC]);
    }

    /// A turn queued on complete floors waits for the store behind another writer, and the
    /// engine drops the evidence meanwhile (a configuration starts to apply). When the store frees, the turn's delete
    /// rolls back instead of committing: the old incident is still there.
    #[test]
    fn a_turn_whose_floors_went_stale_while_it_waited_deletes_nothing() {
        use super::super::floors::{Floors, Handover};
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = crate::analysis_config::store_paths(dir.path());
        let mut store = super::super::store::open(dir.path()).unwrap();
        seed_incident(&mut store, "cam", 10 * SEC, 20 * SEC);
        // The footage starts long after the incident: complete floors would remove it.
        let floors = Floors::from([("cam".to_owned(), Some(1_000 * SEC))]);
        let feed = Feed::new();
        feed.set_floors(Handover {
            epoch: 1,
            floors: Some(floors.clone()),
            current_read: Some(floors.clone()),
            footage_cap: None,
            checks: vec![],
        });
        let mut retention = RetentionRun {
            epoch: 1,
            floors,
            footage_cap: None,
            images_reserve: 0,
            preview_max_bytes: Some(CAP),
            pass: None,
            started: Instant::now(),
            longest: Duration::ZERO,
            longest_in: "none",
        };
        let age = std::sync::Mutex::new(AgeClock::default());
        let blocker = rusqlite::Connection::open(&db).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                turn(
                    &mut store,
                    &mut retention,
                    &feed,
                    &age,
                    &super::super::store::ImageWaits::default(),
                    false,
                )
            });
            std::thread::sleep(Duration::from_millis(500));
            assert!(
                !waiting.is_finished(),
                "the turn did not wait for the store"
            );
            feed.set_floors(Handover {
                epoch: 2,
                floors: None,
                current_read: None,
                footage_cap: None,
                checks: vec![],
            });
            blocker.execute_batch("COMMIT").unwrap();
            assert_eq!(waiting.join().unwrap(), TurnEnd::Stale);
        });
        let incidents: i64 = blocker
            .query_row("SELECT COUNT(*) FROM incidents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(incidents, 1, "a turn deleted on stale floors");
    }
}
