//! The engine's side of analysis. Analysis runs on its own thread, so nothing it does (a model scan or change, a
//! camera added or removed, the store opened and recovered at start) holds up the engine's poll: the engine only
//! hands the thread its newest lanes ([`AnalysisHandle::offer`], never waiting), and sampling reads health and
//! counts the thread keeps current.
use super::floors::Handover;
use super::live::{LiveView, SharedRuntime};
use super::{Analysis, CameraLanes};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use sw_api::{AnalysisHealth, Id};
use sw_media::StreamKind;

/// How long the server's shutdown waits for the analysis thread to stop the runtime and the outputs (1 s each) after
/// the step it is in, at most a camera removal (under 1 s) or one slice of a model change's wait.
const STOP_WAIT: Duration = Duration::from_secs(3);

/// What the engine hands the analysis thread, coalesced: only the newest lanes are kept.
pub(super) struct Feed {
    state: Mutex<FeedState>,
    /// What the engine last handed over for retention; `None` before its first footage read. Held while a retention
    /// transaction commits ([`Feed::hold`]), so the engine's next handover waits for that commit.
    floors: Mutex<Option<Handover>>,
    wake: Condvar,
    stop: AtomicBool,
}

#[derive(Default)]
struct FeedState {
    lanes: Option<BTreeMap<Id, CameraLanes>>,
    applied: bool,
    /// The configuration database changed in some way since the last take.
    changed: bool,
    overlays: OverlayRects,
}

/// Each stream's burned-in overlay rectangles as last read, by camera and whether it is the main stream.
pub type OverlayRects = BTreeMap<(String, bool), Vec<sw_api::OsdRect>>;

/// Whether two sets of rectangles are the same by value.
fn same_rects(a: &OverlayRects, b: &OverlayRects) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|((ka, va), (kb, vb))| {
            ka == kb
                && va.len() == vb.len()
                && va.iter().zip(vb).all(|(x, y)| {
                    x.kind == y.kind
                        && x.x == y.x
                        && x.y == y.y
                        && x.width == y.width
                        && x.height == y.height
                })
        })
}

impl Feed {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::default(),
            floors: Mutex::default(),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    /// Replaces what the thread has not taken yet with `lanes`, and wakes it.
    fn offer(&self, lanes: BTreeMap<Id, CameraLanes>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.lanes = Some(lanes);
        state.applied = true;
        self.wake.notify_one();
    }

    /// Wakes the thread to see whether the models recorded in the configuration changed.
    fn changed(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.changed = true;
        self.wake.notify_one();
    }

    /// Waits up to `wait` for an offer, a change or the stop, then takes the newest lanes offered (if any), whether
    /// the recorder applied a configuration since the last take, and whether the configuration database changed.
    pub(super) fn take(&self, wait: Duration) -> (Option<BTreeMap<Id, CameraLanes>>, bool, bool) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (mut state, _) = self
            .wake
            .wait_timeout_while(state, wait, |s| {
                !s.applied && !s.changed && !self.stopping()
            })
            .unwrap_or_else(|e| e.into_inner());
        let applied = std::mem::take(&mut state.applied);
        let changed = std::mem::take(&mut state.changed);
        (state.lanes.take(), applied, changed)
    }

    /// Replaces the floors retention reads; does not wake the thread.
    pub(super) fn set_floors(&self, handover: Handover) {
        *self.floors.lock().unwrap_or_else(|e| e.into_inner()) = Some(handover);
    }

    /// Runs `record` (the engine recording a camera's floor) under the floors' lock, and replaces the floors with the
    /// handover it returns before letting go: the comparison that finds a floor lower and the
    /// new epoch's publication are one step, so a retention commit attempted in between waits for it and then finds
    /// its epoch gone.
    pub(super) fn record_floors(&self, record: impl FnOnce() -> Option<Handover>) {
        let mut floors = self.floors.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handover) = record() {
            *floors = Some(handover);
        }
    }

    /// What the engine last handed over; `None` before its first footage read.
    pub(super) fn floors(&self) -> Option<Handover> {
        self.floors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces the overlay rectangles analysis masks when they changed by value, and then wakes the thread to
    /// apply them, as a configuration change does; the same rectangles again change nothing.
    pub(super) fn set_overlays(&self, overlays: OverlayRects) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !same_rects(&state.overlays, &overlays) {
            state.overlays = overlays;
            state.applied = true;
            self.wake.notify_one();
        }
    }

    /// The overlay rectangles as last handed over.
    pub(super) fn overlays(&self) -> OverlayRects {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .overlays
            .clone()
    }

    /// Whether floors of `epoch` still stand: the engine's newest read is of the same epoch, its evidence is
    /// complete, and no archive has started a footage check since ([`Handover::stands`]). A retention turn checks
    /// this before it starts, so one queued before a storage change does nothing.
    pub(super) fn current(&self, epoch: u64) -> bool {
        self.floors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|h| h.stands(epoch))
    }

    /// Runs `commit` while the floors of `epoch` still stand ([`Feed::current`]), holding off the engine's next
    /// handover until it returns; `None`, not running it, once they no longer stand. Every transaction of a retention
    /// turn commits through it, so evidence that went stale while the turn waited for the
    /// store, or ran, deletes nothing more.
    ///
    /// It also holds each archive's check count while `commit` runs: an archive check that
    /// becomes due waits for the commit, and one that started after the floors were read keeps it from running.
    pub(super) fn hold<T>(&self, epoch: u64, commit: impl FnOnce() -> T) -> Option<T> {
        let floors = self.floors.lock().unwrap_or_else(|e| e.into_inner());
        let handover = floors.as_ref().filter(|h| h.stands(epoch))?;
        under_checks(&handover.checks, commit)
    }

    /// Whether the server is shutting down: the thread stops analysis and ends.
    pub(super) fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let _guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_one();
    }
}

/// Runs `commit` holding every archive's check count in `checks` (in their order; nothing else holds more than one),
/// while each is still the count the floors were read at and every check it counts has finished (none queued or
/// running); `None`, not running it, once one has moved or a check is unfinished.
fn under_checks<T, F: FnOnce() -> T>(checks: &[super::floors::Checked], commit: F) -> Option<T> {
    match checks.split_first() {
        None => Some(commit()),
        Some((first, rest)) => first.watch.hold(|started| {
            if started == first.started && first.watch.settled() {
                under_checks(rest, commit)
            } else {
                None
            }
        }),
    }
}

/// The engine's handle on the analysis thread.
pub struct AnalysisHandle {
    feed: Arc<Feed>,
    runtime: SharedRuntime,
    view: Arc<LiveView>,
    /// The pull of a missing effective model, whose state stands over the runtime's in health.
    pull: super::pulling::SharedPullHealth,
    /// The package that would run instead of the running one but could not be loaded.
    failed_update: super::SharedFailedUpdate,
    /// On Linux, what the detector runs on or why none does.
    place: super::SharedPlace,
    /// Search in words, whose state the status reads.
    search: Option<Arc<crate::search::Shared>>,
    diagnostics: Arc<Mutex<serde_json::Value>>,
    /// Where the stills live ([`AnalysisHandle::images`]).
    images: Arc<Mutex<super::ImagesState>>,
    /// The image directory's probe, whose last answer the status reads.
    probe: Option<super::probe::ImagesProbe>,
    /// The stills' hand shared with timed stills so every write to the image directory runs on one thread.
    images_hand: super::hand::ImagesHand,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Lanes were offered at least once.
    fed: bool,
}

impl AnalysisHandle {
    /// Starts the analysis thread with `analysis`, prepared at start.
    pub fn spawn(analysis: Analysis) -> Result<Self> {
        let feed = analysis.feed.clone();
        let runtime = analysis.runtime.clone();
        let view = analysis.view.clone();
        let pull = analysis.pull.shared_health();
        let failed_update = analysis.failed_update.clone();
        let place = analysis.place.clone();
        let search = analysis.search.as_ref().map(crate::search::Search::shared);
        let diagnostics = Arc::new(Mutex::new(analysis.diagnostics()));
        let images = analysis.images_state.clone();
        let images_hand = analysis.images_hand.clone();
        let (db, _) = crate::analysis_config::store_paths(&analysis.data);
        let probe = super::probe::ImagesProbe::spawn(
            db,
            analysis.images.root.dir.clone(),
            analysis.image_waits.clone(),
            analysis.probe_cache.clone(),
        )
        .context("starting the image directory's probe")?;
        let kept = diagnostics.clone();
        let thread = std::thread::Builder::new()
            .name("analysis".into())
            .spawn(move || analysis.run(&kept))
            .context("starting the analysis thread")?;
        Ok(Self {
            feed,
            runtime,
            view,
            pull,
            failed_update,
            place,
            search,
            diagnostics,
            images,
            probe: Some(probe),
            images_hand,
            thread: Some(thread),
            fed: false,
        })
    }

    /// Hands the thread the recorder's lanes when it applied a new configuration (`applied`), or for the first time;
    /// never waits.
    pub fn offer(&mut self, applied: bool, lanes: impl FnOnce() -> BTreeMap<Id, CameraLanes>) {
        if applied || !self.fed {
            self.feed.offer(lanes());
            self.fed = true;
        }
    }

    /// Tells the thread the configuration database changed, so it looks at the recorded models; never waits.
    pub fn changed(&self) {
        self.feed.changed();
    }

    /// Hands the thread the retention floors from the engine's footage read, with their epoch. Waits only for a
    /// retention transaction already committing on the floors it replaces ([`Feed::hold`]).
    pub fn floors(&self, handover: Handover) {
        self.feed.set_floors(handover);
    }

    /// Records a camera's floor through `record` and hands over the new epoch it returns, both under the floors' lock
    /// ([`Feed::record_floors`]).
    pub fn record_floor(&self, record: impl FnOnce() -> Option<Handover>) {
        self.feed.record_floors(record);
    }

    /// Hands the thread the streams' overlay rectangles; never waits, and wakes it only when they changed by value.
    pub fn overlays(&self, overlays: OverlayRects) {
        self.feed.set_overlays(overlays);
    }

    /// The camera's cue watch as the analysis runtime has it now; `None` when the camera is not analysed. The engine
    /// gives it to a lane it builds, so a mode edit before the analysis thread's next pass
    /// still reads the camera's windows; the pass that the lane's offer brings takes it back if that analysis has
    /// stopped meanwhile.
    pub fn cues(
        &self,
        camera: &str,
    ) -> Option<tokio::sync::watch::Receiver<sw_analysis::runtime::CueState>> {
        self.runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|rt| rt.cues(camera))
    }

    /// The camera's analysis health; `None` when it is not analysed. While a missing effective model is pulled, an
    /// analysed camera is `starting`, or `failed` after a failed pull, with `model` null. A package the server
    /// could not move to is named beside the one that runs. On Linux it says what the detector runs on, or why nothing is
    /// detected; `own` says the same of a camera that detects by itself.
    pub fn health(
        &self,
        camera: &str,
        own: Option<sw_api::DetectorPlace>,
    ) -> Option<AnalysisHealth> {
        let runtime = {
            let guard = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|rt| rt.health(camera))
                .and_then(|h| h.to_api().ok())
                .map(|h| AnalysisHealth {
                    failed_update: (self.failed_update)
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                    ..h
                })
        };
        let place = self.place.lock().unwrap_or_else(|e| e.into_inner());
        super::pulling::health(&self.pull, camera, runtime).map(|h| AnalysisHealth {
            detector: own.or_else(|| place.clone()),
            ..h
        })
    }

    /// How search in words is doing; `None` where this server can't have it.
    pub fn search(&self) -> Option<sw_api::SearchStatus> {
        self.search.as_ref().and_then(|s| s.status())
    }

    /// Returns a clonable callback that delivers a camera-event wake hint to the running analysis
    /// runtime for `camera` at `at_us` arriving at `now_us`.
    pub fn hint_sender(&self) -> crate::camera_events::HintCallback {
        let runtime = self.runtime.clone();
        Arc::new(move |camera: &str, at_us: i64, now_us: i64| {
            let guard = runtime.read().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(rt) => match rt.hint(camera, at_us, now_us) {
                    Ok(true) => crate::camera_events::HintDelivery::Applied,
                    Ok(false) => crate::camera_events::HintDelivery::Late,
                    Err(_) => crate::camera_events::HintDelivery::Inactive,
                },
                None => crate::camera_events::HintDelivery::Inactive,
            }
        })
    }

    /// Whether the camera's health for `stream` carries `overlays_unaligned`: lanes on it get no boxes because the
    /// camera's two streams show different views (`AnalysedCamera::overlays_unaligned`).
    pub fn overlays_unaligned(&self, camera: &str, stream: StreamKind) -> bool {
        use sw_serve::LiveTracks;
        self.view
            .camera(camera)
            .is_some_and(|c| c.overlays_unaligned(stream))
    }

    /// Handle to the stills' write thread so timed stills append through the same serialized writer.
    pub fn images_hand(&self) -> super::hand::ImagesHand {
        self.images_hand.clone()
    }

    /// Where the stills live: the configured location (`None` in the data directory), its directory, and the
    /// probe's last answer about it (never a look at the directory itself).
    pub fn images(&self) -> (Option<Id>, std::path::PathBuf, super::probe::Probed) {
        let state = self
            .images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let probed = self
            .probe
            .as_ref()
            .map(super::probe::ImagesProbe::last)
            .unwrap_or_default();
        (state.location, state.root, probed)
    }

    /// Counts for the local status, as the thread last left them; the image directory's health as the probe last
    /// found it, which a thread held up (by a pack check on a slow drive, say) does not delay.
    pub fn diagnostics(&self) -> serde_json::Value {
        let mut diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(probe) = &self.probe {
            diagnostics["images"]["state"] = probe.last().health.code().into();
        }
        diagnostics
    }

    /// The server's shutdown: the thread stops the runtime, then the outputs (1 s each), and ends. Waits for it at
    /// most [`STOP_WAIT`], then lets the process end without it, logging so.
    pub async fn shutdown(&mut self) {
        // The probe is told to stop and not waited for: a look that does not answer ends with the process.
        self.probe = None;
        self.feed.stop();
        let Some(thread) = self.thread.take() else {
            return;
        };
        let deadline = Instant::now() + STOP_WAIT;
        while !thread.is_finished() {
            if Instant::now() >= deadline {
                eprintln!(
                    "analysis did not stop within {} s; the server stops without it",
                    STOP_WAIT.as_secs()
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if thread.join().is_err() {
            eprintln!("the analysis thread failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::floors::Floors;

    /// A retention pass queued with one epoch's floors finds them stale once the engine reads a storage change, and
    /// while the evidence is incomplete.
    #[test]
    fn floors_queued_before_a_storage_change_no_longer_stand() {
        let feed = Feed::new();
        assert!(!feed.current(1));
        feed.set_floors(Handover {
            epoch: 1,
            floors: Some(Floors::from([("cam".into(), Some(5))])),
            current_read: Some(Floors::from([("cam".into(), Some(5))])),
            footage_cap: None,
            checks: vec![],
        });
        assert!(feed.current(1));
        // The volume went away: a new epoch, without floors.
        feed.set_floors(Handover {
            epoch: 2,
            floors: None,
            current_read: None,
            footage_cap: None,
            checks: vec![],
        });
        assert!(!feed.current(1) && !feed.current(2));
        // Back, and read again: only the new epoch stands.
        feed.set_floors(Handover {
            epoch: 3,
            floors: Some(Floors::new()),
            current_read: Some(Floors::new()),
            footage_cap: None,
            checks: vec![],
        });
        assert!(!feed.current(1) && feed.current(3));
    }

    /// An archive check that becomes due after the last check of the evidence, while the
    /// retention transaction commits, waits for the commit; one that started before keeps the commit from running.
    #[test]
    fn a_check_due_while_a_retention_commit_runs_waits_for_it() {
        use crate::analysis::floors::Checked;
        let feed = Feed::new();
        let watch = sw_store::CheckWatch::detached();
        feed.set_floors(Handover {
            epoch: 1,
            floors: Some(Floors::new()),
            current_read: Some(Floors::new()),
            footage_cap: None,
            checks: vec![Checked::now(watch.clone())],
        });
        let (asker, seen) = feed
            .hold(1, || {
                // The last check has passed: the archive's maintenance asks for a check now.
                let starter = watch.clone();
                let asker = std::thread::spawn(move || starter.start_check());
                std::thread::sleep(Duration::from_millis(200));
                (asker, watch.started())
            })
            .unwrap();
        assert_eq!(seen, 0, "the check started before the commit returned");
        asker.join().unwrap();
        assert_eq!(watch.started(), 1);
        // From here the evidence no longer stands.
        assert!(feed.hold(1, || ()).is_none());
    }

    /// A floor read lower than the one handed over hands analysis its new epoch at once, so a
    /// retention commit attempted after that read, before the engine's loop over the cameras ends, does nothing.
    #[test]
    fn a_commit_after_a_lower_floor_is_read_does_nothing() {
        use crate::analysis::floors::{FloorBook, LocationState, StorageState};
        let feed = Feed::new();
        let mut book = FloorBook::default();
        assert!(book.storage(StorageState {
            locations: vec![LocationState {
                id: "a".into(),
                root: "/footage".into(),
                online: true,
                recovering: false,
                quota_bytes: None,
                checks: None,
            }],
            unreadable: vec![],
            changes: 1,
        }));
        assert!(book.record("cam", Some(100)).is_none());
        // The end of the engine's loop: the floors go to analysis, and a retention pass starts on them.
        feed.set_floors(book.handover());
        let epoch = book.handover().epoch;
        assert!(feed.hold(epoch, || ()).is_some());
        // The next loop reads the camera's floor lower; the engine hands over what the read returns.
        feed.record_floors(|| book.record("cam", Some(50)));
        assert!(
            feed.hold(epoch, || ()).is_none(),
            "a commit ran on the floor read before the lower one"
        );
    }

    /// A retention commit attempted while the engine is recording a lower floor (here, from
    /// inside the recording, before the book changes) waits for the new epoch's publication and then does nothing.
    #[test]
    fn a_commit_attempted_between_a_lower_floor_and_its_publication_does_nothing() {
        use crate::analysis::floors::{FloorBook, LocationState, StorageState};
        use std::sync::mpsc;
        use std::time::Duration;
        let feed = Feed::new();
        let mut book = FloorBook::default();
        assert!(book.storage(StorageState {
            locations: vec![LocationState {
                id: "a".into(),
                root: "/footage".into(),
                online: true,
                recovering: false,
                quota_bytes: None,
                checks: None,
            }],
            unreadable: vec![],
            changes: 1,
        }));
        assert!(book.record("cam", Some(100)).is_none());
        feed.set_floors(book.handover());
        let epoch = book.handover().epoch;
        let (trying, tried) = mpsc::channel();
        std::thread::scope(|scope| {
            let mut commit = None;
            feed.record_floors(|| {
                // The seam: a retention commit is attempted after the engine's read, before the book changes.
                commit = Some(scope.spawn(|| {
                    trying.send(()).unwrap();
                    feed.hold(epoch, || ())
                }));
                tried.recv().unwrap();
                std::thread::sleep(Duration::from_millis(100));
                book.record("cam", Some(50))
            });
            assert!(
                commit.unwrap().join().unwrap().is_none(),
                "a commit ran between the lower floor's read and its publication"
            );
        });
    }

    /// Floors read while an archive check was counted but not finished (a remount the startup
    /// check did not cover) commit nothing until that check finishes, though the count has not moved.
    #[test]
    fn a_retention_commit_waits_for_a_check_that_is_counted_and_unfinished() {
        use crate::analysis::floors::Checked;
        let feed = Feed::new();
        let watch = sw_store::CheckWatch::detached();
        let remount = watch.start_check();
        feed.set_floors(Handover {
            epoch: 1,
            floors: Some(Floors::new()),
            current_read: Some(Floors::new()),
            footage_cap: None,
            checks: vec![Checked::now(watch.clone())],
        });
        assert!(
            feed.hold(1, || ()).is_none(),
            "a commit ran while the check was unfinished"
        );
        watch.finish_check(remount);
        assert!(feed.hold(1, || ()).is_some());
    }

    /// A change of the configuration database wakes the thread for one look, not for a pass.
    #[test]
    fn a_change_of_the_configuration_is_looked_at_once() {
        let feed = Feed::new();
        feed.changed();
        let (_, applied, changed) = feed.take(Duration::from_secs(60));
        assert!(changed && !applied);
        assert!(!feed.take(Duration::ZERO).2);
    }

    /// The same rectangles handed over again do not wake the thread for a new pass; changed ones do.
    #[test]
    fn unchanged_overlay_rectangles_change_nothing() {
        let feed = Feed::new();
        let clock = |x: f64| sw_api::OsdRect {
            kind: "clock".into(),
            x,
            y: 0.02,
            width: 0.3,
            height: 0.08,
        };
        let rects = |x| OverlayRects::from([(("cam".to_owned(), false), vec![clock(x)])]);
        feed.set_overlays(rects(0.6));
        assert!(feed.take(Duration::ZERO).1);
        feed.set_overlays(rects(0.6));
        assert!(!feed.take(Duration::ZERO).1);
        feed.set_overlays(rects(0.61));
        assert!(feed.take(Duration::ZERO).1);
    }
}
