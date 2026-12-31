//! The runtime with the real outputs: a real analysis store in a temporary directory, the mirror double (also
//! publishing to a real control database where a test asks), the fake still encoder and the notice channel, beside
//! the recording sink (a tee). Also camera add and remove, and a full lifecycle bound.

use std::collections::HashMap;

use sw_analysis_store::{AnalysisStore, Image, NewSnapshot, StoreError, StoreReader, WriteOp};
use sw_control::AnalysisChange;
use sw_rules::{IncidentNotice, NoticePhase};

use super::*;
use crate::outputs::tests::{FakeEncoder, Names, RecordingMirror, TempDir, change_id, open_store};
use crate::outputs::{Limits, Outputs, OutputsConfig, StoreTask, WriteStore};

// --- The outputs beside the recording sink ---

/// Passes every call to the recording sink and to the outputs; the outputs answer the questions.
pub(crate) struct Tee {
    pub(super) test: Arc<TestSink>,
    pub(super) outputs: Arc<Outputs>,
}

impl Sink for Tee {
    fn picture(&self, camera: CameraRef<'_>, out: PictureOut, picture: &HeldPicture) {
        self.test.picture(camera, out.clone(), picture);
        self.outputs.picture(camera, out, picture);
    }
    fn step(&self, camera: CameraRef<'_>, out: StepOut, picture: Option<&HeldPicture>) {
        self.test.step(camera, out.clone(), picture);
        self.outputs.step(camera, out, picture);
    }
    fn dropped_writes(&self, camera: CameraRef<'_>) -> u64 {
        self.outputs.dropped_writes(camera)
    }
    fn blocked(&self, camera: CameraRef<'_>) -> bool {
        self.outputs.blocked(camera)
    }
    fn unblock(&self, camera: CameraRef<'_>) -> bool {
        self.outputs.unblock(camera)
    }
    fn take_lost_snapshots(&self, camera: CameraRef<'_>) -> Vec<uuid::Uuid> {
        self.outputs.take_lost_snapshots(camera)
    }
    fn take_stored(&self, camera: CameraRef<'_>) -> Vec<StoredSnapshot> {
        self.outputs.take_stored(camera)
    }
    fn camera_removed(&self, camera: CameraRef<'_>) {
        self.outputs.camera_removed(camera);
    }
}

/// The real store; every `apply` waits while the gate is closed (a writer stuck in a store call).
struct GatedStore {
    store: AnalysisStore,
    gate: Arc<AtomicBool>,
}

impl WriteStore for GatedStore {
    fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        while self.gate.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.store.apply(ops)
    }
    fn append_preview(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
    ) -> Result<(), StoreError> {
        self.store.append_preview(camera, at_us, image, media_type)
    }
    fn append_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        self.store.append_snapshot(snapshot, images)
    }
    fn append_late_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        self.store.append_late_snapshot(snapshot, images)
    }
    fn seal_due(&mut self, now_us: Us) -> Result<(), StoreError> {
        self.store.seal_due(now_us)
    }
    fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        self.store.set_busy_timeout(timeout)
    }
    fn run_task(&mut self, task: StoreTask) {
        task(&mut self.store);
    }
}

pub(crate) struct SimOutputs {
    pub(super) outputs: Arc<Outputs>,
    pub(super) gate: Arc<AtomicBool>,
    pub(super) mirror: Arc<Mutex<Vec<Vec<AnalysisChange>>>>,
    notices: Mutex<(
        tokio::sync::mpsc::Receiver<IncidentNotice>,
        Vec<IncidentNotice>,
    )>,
    control: Option<Mutex<sw_control::Control>>,
    dir: TempDir,
}

impl SimOutputs {
    pub(super) fn start(clock: &Arc<ManualClock>, limits: Limits, control: bool) -> SimOutputs {
        let dir = TempDir::new("sim");
        let (store, run) = open_store(dir.path());
        let gate = Arc::new(AtomicBool::new(false));
        let mut mirror = RecordingMirror::new();
        let mut reader = None;
        if control {
            let path = dir.path().join("control");
            std::fs::create_dir_all(&path).unwrap();
            let c = sw_control::Control::open(&path).unwrap();
            reader = Some(Mutex::new(c.reader().unwrap()));
            mirror.control = Some(c);
        }
        let calls = Arc::clone(&mirror.calls);
        let (tx, rx) = tokio::sync::mpsc::channel(65_536);
        let c = Arc::clone(clock);
        let outputs = Outputs::start_with(
            OutputsConfig {
                store: Box::new(GatedStore {
                    store,
                    gate: Arc::clone(&gate),
                }),
                run,
                mirror: Some(Box::new(mirror)),
                encoder: Box::new(FakeEncoder::default()),
                notices: Some(tx),
                names: Arc::new(Names),
                clock: Arc::new(move || c.now()),
            },
            limits,
        )
        .unwrap();
        SimOutputs {
            outputs: Arc::new(outputs),
            gate,
            mirror: calls,
            notices: Mutex::new((rx, Vec::new())),
            control: reader,
            dir,
        }
    }

    /// A reader of the store.
    pub(super) fn reader(&self) -> StoreReader {
        let store = AnalysisStore::open(
            &self.dir.path().join("analysis.db"),
            &self.dir.path().join("images"),
        )
        .unwrap();
        store.reader().unwrap()
    }

    /// Every notice sent so far, in order.
    pub(super) fn notices(&self) -> Vec<IncidentNotice> {
        let mut n = self.notices.lock().unwrap();
        while let Ok(notice) = n.0.try_recv() {
            n.1.push(notice);
        }
        n.1.clone()
    }

    /// Every published change, in order, with its id.
    pub(super) fn published(&self) -> Vec<(Uuid, AnalysisChange)> {
        self.mirror
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .map(|c| (change_id(c), c.clone()))
            .collect()
    }

    /// Waits (real time, up to 10 s) until the writer has applied what it was given and the image jobs are done;
    /// the clock must be past the batch age (500 ms) of what was given.
    pub(super) fn wait_written(&self) {
        let inner = self.outputs.inner();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let images = inner.lock_images().counts();
            let inbox = inner.lock_inbox().items.len();
            if images == (0, 0) && inbox == 0 && inner.writer_idle.load(Ordering::Acquire) {
                // Twice: the flag is set at the end of a writer loop.
                std::thread::sleep(Duration::from_millis(30));
                if inner.lock_inbox().items.is_empty() && inner.writer_idle.load(Ordering::Acquire)
                {
                    return;
                }
            }
            assert!(Instant::now() < deadline, "the writer did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn is_end(change: &AnalysisChange) -> bool {
    matches!(
        change,
        AnalysisChange::TrackEnd { .. } | AnalysisChange::IncidentEnd { .. }
    )
}

/// Every entry published ends exactly once, with its last change; returns the ids published.
fn assert_published_once(published: &[(Uuid, AnalysisChange)]) -> HashMap<Uuid, usize> {
    let mut by_id: HashMap<Uuid, Vec<&AnalysisChange>> = HashMap::new();
    for (id, change) in published {
        by_id.entry(*id).or_default().push(change);
    }
    for (id, changes) in &by_id {
        let ends = changes.iter().filter(|c| is_end(c)).count();
        assert_eq!(ends, 1, "{id}: {} ends", ends);
        assert!(
            is_end(changes.last().unwrap()),
            "{id}: a change after its end"
        );
    }
    by_id.into_iter().map(|(k, v)| (k, v.len())).collect()
}

/// Each incident's notices are a start then an end, or none.
fn assert_notices_paired(notices: &[IncidentNotice]) -> usize {
    let mut by_id: HashMap<Uuid, Vec<NoticePhase>> = HashMap::new();
    for n in notices {
        by_id.entry(n.incident).or_default().push(n.phase);
    }
    for (id, phases) in &by_id {
        assert_eq!(
            phases,
            &vec![NoticePhase::Start, NoticePhase::End],
            "incident {id}"
        );
    }
    by_id.len()
}

fn people(camera: usize, t: Us) -> Result<Option<Rect>, ()> {
    let n = i64::try_from(camera).unwrap();
    Ok(walker(t, T0 + n * 2 * SEC, 12 * SEC, 30 * SEC))
}

#[test]
fn every_ended_track_and_incident_is_stored_and_published_once() {
    let mut sim = Sim::new(SimOptions {
        cameras: 3,
        outputs: Some(Limits::default()),
        control: true,
        ..SimOptions::default()
    });
    let cues: Vec<_> = (0..3)
        .map(|c| sim.rt().cues(&sim.ids[c]).unwrap())
        .collect();
    sim.run(T0 + 95 * SEC, 50 * MS, &people);
    let report = sim.shutdown();
    assert!(report.elapsed < Duration::from_secs(1), "{report:?}");
    let out = sim.out.take().unwrap();
    let shut = out.outputs.shutdown();
    assert!(shut.elapsed < Duration::from_secs(1), "{shut:?}");
    assert_eq!((shut.unwritten, shut.threads_left), (0, 0));
    let stats = out.outputs.stats();
    assert_eq!(
        (stats.dropped_writes, stats.faulty_ops, stats.retries),
        (0, 0, 0),
        "{stats:?}"
    );
    assert!(
        stats.snapshots_stored > 0 && stats.previews_stored > 0,
        "{stats:?}"
    );

    // Every track and incident the step produced is in the store, ended as the step ended it.
    let reader = out.reader();
    let mut tracks = 0;
    let mut incidents = 0;
    for camera in 0..3 {
        let log = sim.sink.log(camera);
        for (id, t) in &log.tracks {
            let rec = reader
                .track(*id)
                .unwrap()
                .unwrap_or_else(|| panic!("track {id} not stored"));
            assert_eq!(rec.row.end_us, Some(t.last_us), "track {id}");
            assert_eq!(
                rec.row.end_reason.as_deref(),
                t.reason.map(|r| r.as_str()),
                "track {id}"
            );
            assert_eq!(rec.row.camera, sim.ids[camera]);
            tracks += 1;
        }
        for (id, i) in &log.incidents {
            let rec = reader
                .incident(*id)
                .unwrap()
                .unwrap_or_else(|| panic!("incident {id} not stored"));
            assert_eq!(rec.row.end_us, i.end_us, "incident {id}");
            assert!(rec.row.end_reason.is_some(), "incident {id}");
            incidents += 1;
        }
        // Cue edges: the watch saw every start, and ends inactive.
        let starts = log
            .cues
            .iter()
            .filter(|c| matches!(c, RecordingCue::Start { .. }))
            .count();
        let from_us = log.cues.iter().rev().find_map(|c| match c {
            RecordingCue::Start { from_us, .. } => Some(*from_us),
            RecordingCue::End { .. } => None,
        });
        let until_us = log.cues.iter().rev().find_map(|c| match c {
            RecordingCue::End { until_us, .. } => Some(*until_us),
            RecordingCue::Start { .. } => None,
        });
        let cue = *cues[camera].borrow();
        assert_eq!(
            (cue.active, cue.starts, cue.from_us, cue.until_us),
            (false, u64::try_from(starts).unwrap(), from_us, until_us)
        );
        assert!(starts > 0, "camera {camera}");
    }
    assert!(
        tracks >= 6 && incidents >= 6,
        "{tracks} tracks, {incidents} incidents"
    );

    // Every published entry was published as ended exactly once (a terminal upsert and its removal in one change,
    // so in one transaction), and nothing after it; the control database holds no active entry.
    let published = out.published();
    let ids = assert_published_once(&published);
    for camera in 0..3 {
        let log = sim.sink.log(camera);
        for id in log.incidents.keys() {
            assert!(ids.contains_key(id), "incident {id} not published");
        }
    }
    let (active_tracks, active_incidents) = out
        .control
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .read(sw_control::Credential::Owner, "analysis", |a| {
            a.active_analysis()
        })
        .unwrap();
    assert!(active_tracks.is_empty() && active_incidents.is_empty());

    // Notices: a start then an end, for incidents that lasted past 2 s or had a snapshot.
    let notices = out.notices();
    assert!(assert_notices_paired(&notices) >= 3);
    assert_pictures_bounded(&sim);
    assert_lifecycle_complete(&sim);
}

/// The ids of the camera's tracks and incidents still open in the recording sink.
fn open_ids(sim: &Sim, camera: usize) -> (Vec<Uuid>, Vec<Uuid>) {
    let log = sim.sink.log(camera);
    let tracks = log
        .tracks
        .iter()
        .filter(|(_, t)| t.started > t.ended)
        .map(|(id, _)| *id)
        .collect();
    let incidents = log
        .incidents
        .iter()
        .filter(|(_, i)| i.opened > i.closed)
        .map(|(id, _)| *id)
        .collect();
    (tracks, incidents)
}

#[test]
fn cameras_added_and_removed_while_others_run_leave_the_others_untouched() {
    let mut sim = Sim::new(SimOptions {
        cameras: 3,
        workers: 1,
        outputs: Some(Limits::default()),
        ..SimOptions::default()
    });
    // People on every camera; at 10 s cameras 1 and 2 are tracking someone.
    sim.run(T0 + 10 * SEC, 50 * MS, &people);
    // Detector runs now take 2 s: the one worker is busy, and the other cameras' tickets wait in the queue.
    sim.detector.cost_us.store(2 * SEC, Ordering::Release);
    sim.run(T0 + 10_600 * MS, 50 * MS, &people);
    let target = [1, 2]
        .into_iter()
        .find(|&c| {
            let cam = sim.shared.cam(c);
            cam.has_pending() && !cam.in_flight.load(Ordering::Acquire)
        })
        .expect("a camera with a waiting ticket");
    let id = sim.ids[target].clone();
    let (tracks, incidents) = open_ids(&sim, target);
    assert!(
        !tracks.is_empty() && !incidents.is_empty(),
        "camera {target} is tracking"
    );
    let cam = sim.shared.cam(target);
    let before = cam.snapshot();
    let others: Vec<usize> = (0..3).filter(|&c| c != target).collect();
    let others_before: Vec<CameraCounters> = others.iter().map(|&c| sim.counters(c)).collect();
    let bus = sim.rt().track_bus(&id).unwrap();
    let mut lane = bus.subscribe();

    let took = sim.remove_camera(target);
    assert!(took < Duration::from_secs(1), "{took:?}");

    // Its waiting ticket was taken back and discarded as unwanted: no reason counted, the queue not marked closed.
    let after = cam.snapshot();
    assert_eq!(
        after.tickets_discarded,
        before.tickets_discarded + 1,
        "{after:?}"
    );
    assert_eq!(
        (
            after.stale_routine,
            after.stale_urgent,
            after.refused,
            after.detector_errors
        ),
        (
            before.stale_routine,
            before.stale_urgent,
            before.refused,
            before.detector_errors
        )
    );
    assert_tickets_accounted(&after);
    assert!(!sim.shared.queue_closed());
    // Its live tracks and incidents ended `settings_changed`.
    {
        let log = sim.sink.log(target);
        for t in &tracks {
            assert_eq!(log.tracks[t].reason, Some(EndReason::SettingsChanged));
        }
        for i in &incidents {
            assert_eq!(log.incidents[i].reason, Some(CloseReason::SettingsChanged));
        }
    }
    // Its lanes saw the ends, then the bus close.
    assert!(bus.is_closed());
    let lane_items = sim._tokio.block_on(async {
        let mut items = 0;
        while let Some(_item) = lane.next().await {
            items += 1;
        }
        items
    });
    assert!(lane_items >= 1);
    // It is gone from every lookup.
    assert!(sim.rt().health(&id).is_none());
    assert!(sim.rt().cues(&id).is_none());
    assert!(sim.rt().track_bus(&id).is_none());
    assert!(!sim.rt().cameras().contains(&id));
    assert!(matches!(
        sim.rt().remove_camera(&id),
        Err(RuntimeError::UnknownCamera(_))
    ));
    assert!(matches!(
        sim.rt().update_settings(&id, camera_config("steady-2")),
        Err(RuntimeError::UnknownCamera(_))
    ));

    // Within a second its ends are stored and published as ended (terminal upsert and removal).
    sim.detector.cost_us.store(20 * MS, Ordering::Release);
    let removed_at = sim.now();
    sim.run(removed_at + SEC, 50 * MS, &people);
    let out = sim.out.as_ref().unwrap();
    out.wait_written();
    let reader = out.reader();
    for t in &tracks {
        let row = reader.track(*t).unwrap().unwrap().row;
        assert_eq!(
            row.end_reason.as_deref(),
            Some("settings_changed"),
            "track {t}"
        );
    }
    for i in &incidents {
        let row = reader.incident(*i).unwrap().unwrap().row;
        assert_eq!(
            row.end_reason.as_deref(),
            Some("settings_changed"),
            "incident {i}"
        );
        let ends = out
            .published()
            .iter()
            .filter(|(k, c)| k == i && is_end(c))
            .count();
        assert_eq!(ends, 1, "incident {i}");
    }

    // A new camera takes a new slot; a duplicate id is refused; the removed id comes back in yet another slot.
    let handle = sim._tokio.handle().clone();
    let dup = sim
        .rt()
        .add_camera(&handle, sim_camera(sim.ids[0].clone(), "steady-2").0);
    assert!(matches!(dup, Err(RuntimeError::DuplicateCamera(_))));
    let added = sim.add_camera(&camera_id(10));
    assert_eq!(added, 3);
    let again = sim.add_camera(&id);
    assert_eq!(again, 4);
    {
        let slot = sim.shared.cam(added).lock_slot().config.clone();
        assert_eq!((slot.camera_index, slot.cameras), (3, 4));
        let slot = sim.shared.cam(again).lock_slot().config.clone();
        assert_eq!((slot.camera_index, slot.cameras), (4, 5));
    }
    sim.run(T0 + 40 * SEC, 50 * MS, &people);

    // The others were untouched: same thread and decoder, same stagger, still running, no track or incident ended
    // by the changes, no ticket refused.
    for (n, &c) in others.iter().enumerate() {
        assert_eq!(sim.state(c), AnalysisState::Running);
        assert_eq!(sim.decoders[c].made.load(Ordering::Acquire), 1);
        let config = sim.shared.cam(c).lock_slot().config.clone();
        assert_eq!((config.camera_index, config.cameras), (c, 3));
        let log = sim.sink.log(c);
        assert_eq!(log.ended_with(EndReason::SettingsChanged), 0, "camera {c}");
        let now = sim.counters(c);
        assert_eq!(now.refused, others_before[n].refused);
        assert!(now.tickets_completed > others_before[n].tickets_completed);
    }
    for c in [added, again] {
        assert_eq!(sim.state(c), AnalysisState::Running);
        assert!(!sim.sink.log(c).tracks.is_empty(), "camera {c} tracks");
    }
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    // Every entry ever published ended exactly once, the removed camera's included, nothing after its end.
    assert_published_once(&out.published());
    assert_eq!(out.outputs.stats().dropped_writes, 0);
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}

#[test]
fn a_full_lifecycle_bound_stops_the_camera_and_it_restarts_after_the_drain() {
    // A bound of 32 lifecycle messages: about 16 s of one tracked person, so a writer that keeps up never fills it.
    let limits = Limits {
        lifecycle: 32,
        ..Limits::default()
    };
    // One person walking slowly across for the whole test.
    let walking = |_camera: usize, t: Us| Ok(walker(t, T0, 1_000 * SEC, 2_000 * SEC));
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        outputs: Some(limits),
        ..SimOptions::default()
    });
    sim.run(T0 + 5 * SEC, 50 * MS, &walking);
    assert!(sim.sink.log(0).open_tracks() >= 1);
    // The writer gets stuck in its next store call; the lifecycle bound fills and the camera stops (`failed`).
    sim.out
        .as_ref()
        .unwrap()
        .gate
        .store(true, Ordering::Release);
    let mut t = sim.now();
    while sim.state(0) != AnalysisState::Failed {
        t += SEC;
        assert!(t < T0 + 60 * SEC, "the camera never stopped");
        sim.run(t, 50 * MS, &walking);
    }
    let kept = sim.sink.log(0).open_tracks();
    assert!(
        kept >= 1,
        "a track is kept open while the camera is stopped"
    );
    let failed_ends = sim.sink.log(0).ended_with(EndReason::AnalysisFailed);
    sim.run(t + 3 * SEC, 50 * MS, &walking);
    assert_eq!(sim.state(0), AnalysisState::Failed);
    // The writer moves again: once its input has room, the kept tracks end `analysis_failed` and the camera runs.
    sim.out
        .as_ref()
        .unwrap()
        .gate
        .store(false, Ordering::Release);
    let mut t = sim.now();
    while sim.state(0) != AnalysisState::Running {
        t += 500 * MS;
        assert!(t < T0 + 120 * SEC, "the camera never restarted");
        sim.run(t, 50 * MS, &walking);
    }
    assert!(sim.sink.log(0).ended_with(EndReason::AnalysisFailed) > failed_ends);
    let end = sim.now() + 10 * SEC;
    sim.run(end, 50 * MS, &walking);
    assert_eq!(sim.state(0), AnalysisState::Running);
    sim.shutdown();
    let out = sim.out.take().unwrap();
    let shut = out.outputs.shutdown();
    assert_eq!(shut.unwritten, 0);
    // Nothing was lost: the refused records were kept and passed on.
    assert_eq!(out.outputs.stats().dropped_writes, 0);
    let reader = out.reader();
    let log = sim.sink.log(0);
    for (id, t) in &log.tracks {
        let row = reader.track(*id).unwrap().unwrap().row;
        assert_eq!(row.end_us, Some(t.last_us), "track {id}");
    }
    drop(log);
    assert_lifecycle_complete(&sim);
}

/// The track or incident of a published change and its model version (tracks only).
fn model_of(change: &AnalysisChange) -> Option<String> {
    match change {
        AnalysisChange::TrackUpsert { track, .. } | AnalysisChange::TrackEnd { track, .. } => {
            track.model_version.clone()
        }
        _ => None,
    }
}

#[test]
fn a_model_change_keeps_each_track_and_incident_on_the_run_it_was_born_in() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        outputs: Some(Limits::default()),
        ..SimOptions::default()
    });
    // One person walking across for the whole test.
    let walking = |_camera: usize, t: Us| Ok(walker(t, T0, 60 * SEC, 120 * SEC));
    sim.run(T0 + 5 * SEC, 50 * MS, &walking);
    let (old_tracks, old_incidents) = open_ids(&sim, 0);
    assert!(!old_tracks.is_empty() && !old_incidents.is_empty());
    let out = sim.out.as_ref().unwrap();
    let run1 = out
        .reader()
        .track(old_tracks[0])
        .unwrap()
        .map(|t| t.row.run);
    // The model change as the server does it: the new run made on the writer, given to the outputs, then the new
    // detector.
    let (tx, rx) = std::sync::mpsc::channel();
    out.outputs
        .run_on_writer(Box::new(move |store: &mut AnalysisStore| {
            let run = store
                .live_run(sw_analysis_store::NewRun {
                    kind: sw_analysis_store::RunKind::Live,
                    model: "sim@2".to_string(),
                    model_sha256: "2".repeat(64),
                    compute: "gpu".to_string(),
                    label: None,
                    started_us: T0 + 5 * SEC,
                })
                .unwrap();
            tx.send(run).unwrap();
        }));
    let run2 = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    out.outputs.set_run(run2.clone());
    sim.detector.set_version("2");
    let changed_at = sim.now();
    sim.rt().set_detector(sim.detector.factory());
    sim.run(T0 + 20 * SEC, 50 * MS, &walking);
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();

    let reader = out.reader();
    let run1 = run1.expect("the old track was stored before the change");
    assert_ne!(run1, run2.id);
    for t in &old_tracks {
        let rec = reader.track(*t).unwrap().unwrap();
        assert_eq!(
            rec.row.end_reason.as_deref(),
            Some("settings_changed"),
            "track {t}"
        );
        assert_eq!(
            (rec.row.run, rec.model.as_str()),
            (run1, "sim@1"),
            "track {t}"
        );
    }
    for i in &old_incidents {
        let rec = reader.incident(*i).unwrap().unwrap();
        assert_eq!(rec.row.run, run1, "incident {i}");
    }
    let published = out.published();
    for t in &old_tracks {
        for (id, change) in &published {
            if id == t {
                assert_eq!(
                    model_of(change).as_deref(),
                    Some("sim@1"),
                    "track {t}: {change:?}"
                );
            }
        }
    }
    // A track born after the change is on run 2, in the store and in the mirror.
    let log = sim.sink.log(0);
    let new_tracks: Vec<Uuid> = log
        .tracks
        .keys()
        .filter(|id| reader.track(**id).unwrap().unwrap().row.start_us > changed_at)
        .copied()
        .collect();
    assert!(!new_tracks.is_empty(), "no track after the change");
    for t in &new_tracks {
        let rec = reader.track(*t).unwrap().unwrap();
        assert_eq!(
            (rec.row.run, rec.model.as_str()),
            (run2.id, "sim@2"),
            "track {t}"
        );
        for (id, change) in &published {
            if id == t {
                assert_eq!(model_of(change).as_deref(), Some("sim@2"), "track {t}");
            }
        }
    }
}

#[test]
fn a_shutdown_while_a_camera_is_blocked_stores_and_publishes_its_kept_records() {
    let limits = Limits {
        lifecycle: 32,
        ..Limits::default()
    };
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        outputs: Some(limits),
        control: true,
        ..SimOptions::default()
    });
    let walking = |_camera: usize, t: Us| Ok(walker(t, T0, 1_000 * SEC, 2_000 * SEC));
    sim.run(T0 + 5 * SEC, 50 * MS, &walking);
    sim.out
        .as_ref()
        .unwrap()
        .gate
        .store(true, Ordering::Release);
    let mut t = sim.now();
    while sim.state(0) != AnalysisState::Failed {
        t += SEC;
        assert!(t < T0 + 60 * SEC, "the camera never stopped");
        sim.run(t, 50 * MS, &walking);
    }
    let (tracks, _) = open_ids(&sim, 0);
    assert!(!tracks.is_empty());
    // The writer moves again, but the camera is still blocked when the server stops.
    sim.out
        .as_ref()
        .unwrap()
        .gate
        .store(false, Ordering::Release);
    sim.shutdown();
    let out = sim.out.take().unwrap();
    let shut = out.outputs.shutdown();
    assert!(shut.elapsed < Duration::from_secs(1), "{shut:?}");
    assert_eq!(shut.unwritten, 0);
    let reader = out.reader();
    for id in &tracks {
        let row = reader.track(*id).unwrap().unwrap().row;
        assert_eq!(
            row.end_reason.as_deref(),
            Some("server_restart"),
            "track {id}"
        );
    }
    let (active_tracks, active_incidents) = out
        .control
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .read(sw_control::Credential::Owner, "analysis", |a| {
            a.active_analysis()
        })
        .unwrap();
    assert!(active_tracks.is_empty() && active_incidents.is_empty());
    assert_eq!(out.outputs.stats().dropped_writes, 0);
}

/// Runs 3 cameras with one worker until a detector run is in flight and other cameras' tickets wait in the queue;
/// returns a camera with a waiting ticket (and, if asked, one with its ticket in detection).
fn busy_worker(sim: &mut Sim) -> (usize, Option<usize>) {
    sim.run(T0 + 10 * SEC, 50 * MS, &people);
    // Detector runs now take 2 s: the one worker is busy, and the other cameras' tickets wait in the queue.
    sim.detector.cost_us.store(2 * SEC, Ordering::Release);
    sim.run(T0 + 10_600 * MS, 50 * MS, &people);
    let waiting = (0..3)
        .find(|&c| {
            let cam = sim.shared.cam(c);
            cam.has_pending() && !cam.in_flight.load(Ordering::Acquire)
        })
        .expect("a camera with a waiting ticket");
    let running = (0..3).find(|&c| sim.shared.cam(c).in_flight.load(Ordering::Acquire));
    (waiting, running)
}

#[test]
fn remove_camera_returns_within_a_second_while_another_thread_holds_the_cameras_lock() {
    let mut sim = Sim::new(SimOptions {
        cameras: 3,
        workers: 1,
        ..SimOptions::default()
    });
    let (target, _) = busy_worker(&mut sim);
    let cam = sim.shared.cam(target);
    let before = cam.snapshot();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let holder_cam = Arc::clone(&cam);
    let holder = std::thread::spawn(move || {
        let _slot = holder_cam.lock_slot();
        held_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(1_300));
    });
    held_rx.recv().unwrap();
    let took = sim.remove_camera(target);
    assert!(took < Duration::from_secs(1), "remove_camera took {took:?}");
    holder.join().unwrap();
    // The waiting ticket is still accounted for: discarded once, with no reason counted.
    let after = cam.snapshot();
    assert_eq!(
        after.tickets_discarded,
        before.tickets_discarded + 1,
        "{after:?}"
    );
    assert_eq!(after.refused, before.refused);
    assert!(!sim.shared.queue_closed());
}

#[test]
fn a_camera_removed_while_its_ticket_is_in_detection_discards_the_late_detections() {
    let mut sim = Sim::new(SimOptions {
        cameras: 3,
        workers: 1,
        ..SimOptions::default()
    });
    let (_, running) = busy_worker(&mut sim);
    let target = running.expect("a camera with a ticket in detection");
    let cam = sim.shared.cam(target);
    sim.remove_camera(target);
    // Its ends were sent by the removal; from here on nothing more of it reaches the sink.
    let steps = sim.sink.log(target).steps;
    let before = cam.snapshot();
    assert!(cam.in_flight.load(Ordering::Acquire));
    // The run finishes (2 s of clock) while the other cameras go on.
    sim.run(T0 + 13 * SEC, 50 * MS, &people);
    sim.wait_for("the run to end", |_| !cam.in_flight.load(Ordering::Acquire));
    let after = cam.snapshot();
    assert_eq!(sim.sink.log(target).steps, steps);
    assert_eq!(after.tickets_completed, before.tickets_completed);
    assert_eq!(
        after.tickets_discarded,
        before.tickets_discarded + 1,
        "{after:?}"
    );
    assert_eq!(after.refused, before.refused);
    assert_eq!(after.detector_errors, before.detector_errors);
    // The other cameras still analyse.
    for other in (0..3).filter(|&c| c != target) {
        assert_eq!(sim.state(other), AnalysisState::Running);
    }
}
