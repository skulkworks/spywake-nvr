//! The stills' hand: every call of the analysis store that writes or deletes in the image directory runs on one
//! thread of its own, with a connection of its own, one call at a time ([`sw_store::drive::Hand`]). Its caller (the
//! outputs' writer, or the analysis thread) waits for a call at most [`IMAGE_WAIT`]; while a call runs past that, every
//! other is refused at once. So a drive that stops answering holds this thread alone: tracks, incidents and their
//! journal, which the writer applies on its own connection and which touch the database only, carry on, and the
//! pictures that could not be written meanwhile are counted as skipped.
//!
//! What it runs: the preview and snapshot appends, the packs' seal, the startup pack check, retention turns and a
//! deleted camera's removal ([`super::Analysis::on_store`]). A refused task is dropped unrun, which each reports through
//! its `Unrun` and tries again later, as one the store could not be opened for.
//!
//! What a look again at kept video ([`crate::look_again`]) writes and deletes there runs on a thread and a connection of
//! its own ([`ImagesHand::look`]), so that it never has a live picture refused.
use super::store;
use std::path::{Path, PathBuf};
use std::time::Duration;
use sw_analysis::outputs::{StoreTask, WriteStore};
use sw_analysis_store::{
    AnalysisStore, Image, ImageRoot, NewSnapshot, StoreError, TimedStore, WriteOp,
};
use sw_store::drive::{Hand, Refused};

/// The longest a caller waits for one call of the stills' hand. A preview is encoded every few seconds per camera, and
/// a pack append takes milliseconds on a drive that answers.
pub const IMAGE_WAIT: Duration = Duration::from_secs(2);

/// The stills' hand: its thread for analysis writes and upkeep (`analysis.sqlite`), a separate
/// single-owner thread for all timed-still writes and maintenance (`timed-stills.sqlite`), and the
/// store each opens on its first call (and again after an open that failed).
#[derive(Clone)]
pub struct ImagesHand {
    hand: Hand<Option<AnalysisStore>>,
    timed: Hand<Option<TimedStore>>,
    looks: Hand<Option<AnalysisStore>>,
    data: PathBuf,
    images: ImageRoot,
}

/// Why a call on the hand did not run, or did not answer in time.
#[derive(Debug)]
pub enum NotRun {
    /// Refused or late on a drive that does not answer.
    Refused(Refused),
    /// The store could not be opened.
    Open(anyhow::Error),
}

impl std::fmt::Display for NotRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotRun::Refused(Refused::Busy) => {
                f.write_str("the image directory is still busy with a call that has not answered")
            }
            NotRun::Refused(Refused::Late) => {
                f.write_str("the image directory did not answer in time")
            }
            NotRun::Refused(Refused::Gone) => f.write_str("the image directory's call failed"),
            NotRun::Open(error) => write!(f, "{error:#}"),
        }
    }
}

impl ImagesHand {
    /// Starts the hand for the store of the data directory `data`, its pictures in `images`.
    pub fn spawn(data: &Path, images: &ImageRoot) -> std::io::Result<ImagesHand> {
        Ok(ImagesHand {
            hand: Hand::spawn("analysis-images", None)?,
            timed: Hand::spawn("timed-images", None)?,
            looks: Hand::spawn("look-images", None)?,
            data: data.to_owned(),
            images: images.clone(),
        })
    }

    /// Runs a timed-still append on the timed hand when the analysis hand is idle, dropping
    /// immediately rather than competing with analysis for the images drive.
    pub fn try_timed<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut TimedStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        if self.hand.busy() {
            return Err(NotRun::Refused(Refused::Busy));
        }
        self.run_timed(Some(IMAGE_WAIT), call)
    }

    /// Runs a timed-still maintenance job (repair, sealing, upkeep batch, camera removal) on the
    /// single-owner timed hand, waiting at most `IMAGE_WAIT`.
    pub fn timed_task<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut TimedStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        self.run_timed(Some(IMAGE_WAIT), call)
    }

    fn run_timed<R: Send + 'static>(
        &self,
        wait: Option<Duration>,
        call: impl FnOnce(&mut TimedStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        let timed_db = crate::analysis_config::timed_store_path(&self.data);
        let images = self.images.clone();
        let job = move |slot: &mut Option<TimedStore>| {
            if slot.is_none() {
                let opened = TimedStore::open_images(&timed_db, &images)?;
                *slot = Some(opened);
            }
            match slot.as_mut() {
                Some(store) => Ok(call(store)),
                None => Err(anyhow::anyhow!("the timed-stills store is not open")),
            }
        };
        let answer = match wait {
            Some(wait) => self.timed.run(wait, job),
            None => self.timed.run_to_completion(job),
        };
        match answer {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(error)) => Err(NotRun::Open(error)),
            Err(refused) => Err(NotRun::Refused(refused)),
        }
    }

    /// Runs `call`, which a look again at kept video needs the image directory for, on the looks' own thread and
    /// connection, waiting at most `wait`. Live pictures go first: refused while one is being stored. A call that is late
    /// carries on alone, and its answer is dropped there.
    pub fn look<R: Send + 'static>(
        &self,
        wait: Duration,
        call: impl FnOnce(&mut AnalysisStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        if self.busy() {
            return Err(NotRun::Refused(Refused::Busy));
        }
        self.run_with(&self.looks, false, Some(wait), call)
    }

    /// Whether a live picture is being stored, or something else is done on its thread.
    pub fn busy(&self) -> bool {
        self.hand.busy()
    }

    /// A connection of the caller's own to the store, for what touches the database alone.
    pub fn open(&self) -> anyhow::Result<AnalysisStore> {
        store::open_at(&self.data, &self.images)
    }

    /// Where the pictures are.
    pub fn images(&self) -> &ImageRoot {
        &self.images
    }

    /// Runs `call` with the hand's store, waiting at most `wait`.
    pub fn run<R: Send + 'static>(
        &self,
        wait: Duration,
        call: impl FnOnce(&mut AnalysisStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        self.run_on(false, Some(wait), call)
    }

    /// Runs `call` with the hand's store and waits until it returns. Refused at once when the hand
    /// is already busy, and never returns `Refused::Late` once accepted.
    pub fn run_to_completion<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut AnalysisStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        self.run_on(false, None, call)
    }

    /// [`ImagesHand::run`], with the store opened again first when `fresh`, waiting at most `wait` (or until it
    /// returns when `None`).
    fn run_on<R: Send + 'static>(
        &self,
        fresh: bool,
        wait: Option<Duration>,
        call: impl FnOnce(&mut AnalysisStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        self.run_with(&self.hand, fresh, wait, call)
    }

    fn run_with<R: Send + 'static>(
        &self,
        hand: &Hand<Option<AnalysisStore>>,
        fresh: bool,
        wait: Option<Duration>,
        call: impl FnOnce(&mut AnalysisStore) -> R + Send + 'static,
    ) -> Result<R, NotRun> {
        let (data, images) = (self.data.clone(), self.images.clone());
        let job = move |slot: &mut Option<AnalysisStore>| {
            if fresh {
                *slot = None;
            }
            if slot.is_none() {
                *slot = Some(store::open_at(&data, &images)?);
            }
            match slot.as_mut() {
                Some(store) => Ok(call(store)),
                None => Err(anyhow::anyhow!("the analysis store is not open")),
            }
        };
        let answer = match wait {
            Some(wait) => hand.run(wait, job),
            None => hand.run_to_completion(job),
        };
        match answer {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(error)) => Err(NotRun::Open(error)),
            Err(refused) => Err(NotRun::Refused(refused)),
        }
    }

    /// Runs a store task ([`super::Analysis::on_store`]), waiting at most [`IMAGE_WAIT`]; one that is refused is
    /// dropped unrun, and one that is late carries on alone. Logged unless refused, which the count tells. `fresh`
    /// opens the store again for it, as a task does while analysis is off (a store that can no
    /// longer be opened, written by a newer version say, keeps the task pending).
    pub fn task(&self, fresh: bool, task: StoreTask) {
        match self.run_on(fresh, Some(IMAGE_WAIT), task) {
            Ok(()) | Err(NotRun::Refused(_)) => {}
            Err(error) => eprintln!("analysis: {error}"),
        }
    }

    /// Calls refused or late since the start, for the diagnostics.
    pub fn not_answered(&self) -> u64 {
        self.hand.not_answered()
    }

    fn away(&self, not_run: NotRun) -> StoreError {
        match not_run {
            NotRun::Refused(_) => StoreError::ImageVolumeAway(self.images.dir.clone()),
            NotRun::Open(error) => StoreError::Io(std::io::Error::other(format!("{error:#}"))),
        }
    }

    fn write(
        &self,
        call: impl FnOnce(&mut AnalysisStore) -> Result<(), StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        self.run(IMAGE_WAIT, call).map_err(|e| self.away(e))?
    }
}

/// The outputs' writer store: the writer's own connection applies the batches of tracks, incidents and settings
/// (the database only); the pictures' appends and the packs' seal go to the stills' hand, and one refused or late is a
/// picture skipped ([`StoreError::ImageVolumeAway`], which the writer counts). A late append still finishes on the hand
/// once the drive answers: its picture is then stored without the writer having announced it, as a picture stored just
/// before a crash is.
pub struct SplitStore {
    store: AnalysisStore,
    hand: ImagesHand,
}

impl SplitStore {
    /// The writer's store `store`, with the stills' `hand`.
    pub fn new(store: AnalysisStore, hand: ImagesHand) -> SplitStore {
        SplitStore { store, hand }
    }
}

impl WriteStore for SplitStore {
    fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        self.store.apply(ops)
    }

    fn append_preview(
        &mut self,
        camera: &str,
        at_us: i64,
        image: Image,
        media_type: &str,
    ) -> Result<(), StoreError> {
        let (camera, media_type) = (camera.to_owned(), media_type.to_owned());
        self.hand
            .write(move |s| s.append_preview(&camera, at_us, image, &media_type))
    }

    fn append_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        self.hand
            .write(move |s| s.append_snapshot(snapshot, images))
    }

    fn append_late_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        self.hand
            .write(move |s| s.append_late_snapshot(snapshot, images))
    }

    fn seal_due(&mut self, now_us: i64) -> Result<(), StoreError> {
        self.hand.write(move |s| s.seal_due(now_us))
    }

    fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        self.store.set_busy_timeout(timeout)
    }

    fn run_task(&mut self, task: StoreTask) {
        task(&mut self.store);
    }
}

#[cfg(test)]
pub(crate) fn timed_hook_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;
    use sw_analysis_store::{IncidentRow, NewRun, RunKind};
    use uuid::Uuid;

    fn object(id: Uuid, run: sw_analysis_store::RunId, end_us: Option<i64>) -> IncidentRow {
        IncidentRow {
            uuid: id,
            run,
            camera: "cam1".into(),
            kind: "object".into(),
            start_us: 0,
            end_us,
            activity_start_us: 0,
            activity_end_us: 0,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: None,
            camera_kind: None,
            topic: None,
            end_reason: None,
            tracks: vec![],
            classes: vec![],
            zones: vec![],
            region: None,
            with_person: None,
        }
    }

    fn picture(incident: Uuid) -> (NewSnapshot, Vec<Image>) {
        let snapshot = NewSnapshot {
            uuid: Uuid::new_v4(),
            incident,
            camera: "cam1".into(),
            at_us: 10_000_000,
            media_type: "image/webp".into(),
            boxes_json: "[]".into(),
            subject: None,
        };
        let image = Image {
            width: 640,
            height: 360,
            bytes: vec![7; 40_000],
        };
        (snapshot, vec![image])
    }

    /// While a look again stores a day's events with their pictures and takes them away again, every live picture and
    /// every live row is stored at its first try, with the live writer's own short wait for the database.
    #[test]
    fn a_look_again_never_costs_a_live_picture() {
        use sw_analysis_store::{FoundEvent, FoundTrack, RunId, SampleRow, TrackRow};
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = crate::analysis_config::store_paths(dir.path());
        let images = ImageRoot::data(&root);
        let mut store = AnalysisStore::open_images(&db, &images).unwrap();
        store.set_busy_timeout(Duration::from_millis(250)).unwrap();
        let new_run = |model: &str| NewRun {
            kind: RunKind::Live,
            model: model.into(),
            model_sha256: model.into(),
            compute: "cpu".into(),
            label: None,
            started_us: 0,
        };
        let run = store.live_run(new_run("live")).unwrap().id;
        let incident = Uuid::new_v4();
        let live = WriteOp::Incident(object(incident, run, None));
        store.apply(vec![live.clone()]).unwrap();
        let hand = ImagesHand::spawn(dir.path(), &images).unwrap();
        let mut split = SplitStore::new(store, hand.clone());

        let found = || {
            let id = Uuid::new_v4();
            let (snapshot, pictures) = picture(id);
            let track = TrackRow {
                uuid: Uuid::new_v4(),
                run: RunId(0),
                camera: "cam1".into(),
                class: 1,
                max_confidence: 900,
                start_us: 0,
                last_us: 60_000_000,
                end_us: Some(60_000_000),
                confirmed_us: Some(0),
                moved_us: Some(0),
                counted_us: Some(0),
                stationary_since_us: None,
                end_reason: Some("lost".into()),
                samples: 0,
            };
            let sample = |n: i64| SampleRow {
                at_us: n * 50_000,
                x: 1,
                y: 1,
                w: 9,
                h: 9,
                confidence: 9,
                measured: true,
                still: false,
            };
            FoundEvent {
                incident: IncidentRow {
                    snapshot: Some(snapshot.uuid),
                    tracks: vec![track.uuid],
                    ..object(id, RunId(0), Some(70_000_000))
                },
                tracks: vec![FoundTrack {
                    row: track,
                    zones: vec![],
                    samples: (0..1200).map(sample).collect(),
                }],
                snapshot: Some((snapshot, pictures)),
            }
        };
        let look = std::thread::spawn(move || {
            let id = Uuid::new_v4();
            let mut rows = hand.open().unwrap();
            for _ in 0..30 {
                let events: Vec<_> = (0..12).map(|_| found()).collect();
                let mut ready = loop {
                    let events = events.clone();
                    match hand.look(Duration::from_secs(10), move |s| s.prepare_found(events)) {
                        Ok(ready) => break ready.unwrap().unwrap(),
                        Err(NotRun::Refused(Refused::Busy)) => {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                let run = new_run("later");
                assert!(rows.add_found(id, "{}", run, &mut ready, 0).unwrap());
            }
            let mut turns = 0;
            loop {
                match hand.look(Duration::from_secs(10), move |s| s.take_away(id)) {
                    Ok(more) if more.as_ref().unwrap() == &false => return turns,
                    Ok(_) => turns += 1,
                    Err(NotRun::Refused(Refused::Busy)) => {}
                    Err(error) => panic!("{error}"),
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let (mut stored, mut longest) = (0, Duration::ZERO);
        while !look.is_finished() {
            let began = Instant::now();
            let (snapshot, pictures) = picture(incident);
            split.append_snapshot(snapshot, pictures).unwrap();
            split.apply(vec![live.clone()]).unwrap();
            stored += 1;
            longest = longest.max(began.elapsed());
            std::thread::sleep(Duration::from_millis(3));
        }
        assert_eq!(look.join().unwrap(), 36);
        assert!(stored > 9, "only {stored} live pictures beside it");
        eprintln!("{stored} live pictures stored beside it, the slowest in {longest:?}");
    }

    #[test]
    fn a_held_timed_append_never_refuses_or_delays_a_snapshot_append() {
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = crate::analysis_config::store_paths(dir.path());
        let images = ImageRoot::data(&root);
        let mut store = AnalysisStore::open_images(&db, &images).unwrap();
        let run = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "m".into(),
                model_sha256: "h".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let incident = Uuid::new_v4();
        store
            .apply(vec![WriteOp::Incident(IncidentRow {
                uuid: incident,
                run,
                camera: "cam1".into(),
                kind: "object".into(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 0,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap();
        let hand = ImagesHand::spawn(dir.path(), &images).unwrap();
        let mut split = SplitStore::new(store, hand.clone());

        // Hold a timed-still operation on the timed path.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let timed_hand = hand.clone();
        let held = std::thread::spawn(move || {
            timed_hand.try_timed(move |s| {
                entered_tx.send(()).unwrap();
                let _ = release_rx.recv();
                s.append_timed_still(
                    "cam1",
                    10_000_000,
                    Image {
                        width: 640,
                        height: 360,
                        bytes: b"timed".to_vec(),
                    },
                    "image/webp",
                )
            })
        });
        entered_rx.recv().unwrap();

        // While the timed append is held, an analysis snapshot append must succeed promptly without
        // waiting or being refused.
        let started = Instant::now();
        let snap_res = split.append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident,
                camera: "cam1".into(),
                at_us: 10_000_000,
                media_type: "image/webp".into(),
                boxes_json: "[]".into(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap".to_vec(),
            }],
        );
        let elapsed = started.elapsed();
        release_tx.send(()).unwrap();
        assert!(
            snap_res.is_ok(),
            "held timed append refused snapshot append: {snap_res:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "held timed append delayed snapshot append by {elapsed:?}"
        );
        held.join().unwrap().unwrap().unwrap();

        // Conversely, while the analysis hand is busy, a timed append is dropped immediately
        // without waiting.
        let (a_in_tx, a_in_rx) = mpsc::channel();
        let (a_rel_tx, a_rel_rx) = mpsc::channel();
        let analysis_hand = hand.clone();
        let analysis_held = std::thread::spawn(move || {
            analysis_hand.run(Duration::from_secs(5), move |_| {
                a_in_tx.send(()).unwrap();
                let _ = a_rel_rx.recv();
            })
        });
        a_in_rx.recv().unwrap();
        let t0 = Instant::now();
        let skipped = hand.try_timed(|_| ());
        let skip_elapsed = t0.elapsed();
        a_rel_tx.send(()).unwrap();
        analysis_held.join().unwrap().unwrap();
        assert!(
            matches!(skipped, Err(NotRun::Refused(Refused::Busy))),
            "expected immediate busy skip while analysis hand busy, got {skipped:?}"
        );
        assert!(
            skip_elapsed < Duration::from_millis(200),
            "timed append waited {skip_elapsed:?} while analysis hand was busy"
        );
    }

    /// While a timed append holds its SQLite write transaction on
    /// the timed hand (including on first open), an analysis track write (250 ms busy timeout) and
    /// a snapshot append must both complete promptly without waiting on or failing against the timed
    /// database.
    #[test]
    fn held_timed_transaction_never_delays_analysis_track_or_snapshot() {
        let _hook_guard = super::timed_hook_lock().blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = crate::analysis_config::store_paths(dir.path());
        let images = ImageRoot::data(&root);
        let mut store = AnalysisStore::open_images(&db, &images).unwrap();
        store.set_busy_timeout(Duration::from_millis(250)).unwrap();
        let run = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "m".into(),
                model_sha256: "h".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let incident = Uuid::new_v4();
        store
            .apply(vec![WriteOp::Incident(IncidentRow {
                uuid: incident,
                run,
                camera: "cam1".into(),
                kind: "object".into(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 0,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap();
        let hand = ImagesHand::spawn(dir.path(), &images).unwrap();
        let mut split = SplitStore::new(store, hand.clone());

        // Hold a real timed append after `BEGIN IMMEDIATE` on the timed store's first open (via
        // the before-commit hook).
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let entered_slot = std::sync::Mutex::new(Some(entered_tx));
        let release_slot = std::sync::Mutex::new(Some(release_rx));
        sw_analysis_store::set_timed_before_commit_hook(Some(Box::new(move |_| {
            if let Some(tx) = entered_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_slot.lock().unwrap().take() {
                let _ = rx.recv();
            }
        })));
        let timed_hand = hand.clone();
        let held = std::thread::spawn(move || {
            timed_hand.try_timed(move |s| {
                s.append_timed_still(
                    "cam1",
                    10_000_000,
                    Image {
                        width: 640,
                        height: 360,
                        bytes: b"timed-held".to_vec(),
                    },
                    "image/webp",
                )
            })
        });
        entered_rx.recv().unwrap();

        let started = Instant::now();
        let track_res = split.apply(vec![WriteOp::Track(sw_analysis_store::TrackRow {
            uuid: Uuid::new_v4(),
            run,
            camera: "cam1".into(),
            class: 1,
            max_confidence: 900,
            start_us: 1_000_000,
            last_us: 1_000_000,
            end_us: None,
            confirmed_us: None,
            moved_us: None,
            counted_us: None,
            stationary_since_us: None,
            end_reason: None,
            samples: 0,
        })]);
        let snap_res = split.append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident,
                camera: "cam1".into(),
                at_us: 10_000_000,
                media_type: "image/webp".into(),
                boxes_json: "[]".into(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap".to_vec(),
            }],
        );
        let elapsed = started.elapsed();
        release_tx.send(()).unwrap();
        sw_analysis_store::set_timed_before_commit_hook(None);
        assert!(
            track_res.is_ok(),
            "held timed transaction blocked analysis track write: {track_res:?}"
        );
        assert!(
            snap_res.is_ok(),
            "held timed transaction blocked analysis snapshot append: {snap_res:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "held timed transaction delayed analysis writes by {elapsed:?}"
        );
        held.join().unwrap().unwrap().unwrap();
    }

    /// A timed append held between its file write and row insert
    /// while startup repair and orphan sweep are requested on the timed hand must serialize so
    /// repair runs after the append and the committed row's file exists.
    #[test]
    fn timed_repair_and_orphan_sweep_run_after_held_timed_append_and_keep_file() {
        let _hook_guard = super::timed_hook_lock().blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = crate::analysis_config::store_paths(dir.path());
        let timed_db = crate::analysis_config::timed_store_path(dir.path());
        let images = ImageRoot::data(&root);
        // Create an orphan file under timed/ to confirm the sweep still runs once the append ends.
        let orphan = root.join("timed/cam1/1970-01-01/05.pack");
        std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
        std::fs::write(&orphan, b"orphan").unwrap();

        let hand = ImagesHand::spawn(dir.path(), &images).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let entered_slot = std::sync::Mutex::new(Some(entered_tx));
        let release_slot = std::sync::Mutex::new(Some(release_rx));
        sw_analysis_store::set_timed_after_write_hook(Some(Box::new(move |_| {
            if let Some(tx) = entered_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_slot.lock().unwrap().take() {
                let _ = rx.recv();
            }
        })));

        let timed_hand = hand.clone();
        let append_thread = std::thread::spawn(move || {
            timed_hand.try_timed(move |s| {
                s.append_timed_still(
                    "cam1",
                    10_000_000,
                    Image {
                        width: 640,
                        height: 360,
                        bytes: b"live-still".to_vec(),
                    },
                    "image/webp",
                )
            })
        });
        entered_rx.recv().unwrap();

        // While the append is paused between file write and row insert, request startup repair on
        // the timed hand: it must be refused as busy (never racing the append on a second thread).
        let busy = hand.timed_task(|s| s.repair_packs());
        assert!(
            matches!(busy, Err(NotRun::Refused(Refused::Busy))),
            "repair should serialize behind the held timed append, got {busy:?}"
        );

        // Release the append, then run startup repair + orphan sweep on the timed hand.
        release_tx.send(()).unwrap();
        sw_analysis_store::set_timed_after_write_hook(None);
        assert_eq!(
            append_thread.join().unwrap().unwrap().unwrap(),
            sw_analysis_store::TimedAppendOutcome::Stored
        );

        let repair = hand.timed_task(|s| s.repair_packs()).unwrap().unwrap();
        assert_eq!(repair.orphan_files, 1);
        assert!(!orphan.exists());
        let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
        assert_eq!(
            reader
                .timed_still_at("cam1", 10_000_000)
                .unwrap()
                .unwrap()
                .bytes,
            b"live-still"
        );
    }
}
