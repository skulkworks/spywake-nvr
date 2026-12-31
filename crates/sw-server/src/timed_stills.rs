//! Full-size timed stills captured from each camera's main stream on wall-clock multiples of its
//! configured cadence (`10`, `30`, `60` s, or off).
//!
//! - **Independent of recording and analysis**: each enabled camera has a lightweight subscriber on
//!   its main-stream [`PacketBus`] that inspects only key-picture metadata; non-key pictures are
//!   ignored without copying or decoding.
//! - **Never queued, skipped when busy or absent**: if no main-stream key picture arrives before
//!   the next wall-clock tick, or if the camera's previous timed still is still in flight when the
//!   next tick fires, that tick is skipped and counted per camera (since server start).
//! - **Bounded, low priority**: a single server-wide worker decodes at most one timed still at a
//!   time, taking a low-priority decoder permit from [`sw_serve::Server::acquire_low_priority_decoder`]
//!   for the decode+encode only (dropped before writing to the analysis store via [`ImagesHand`]),
//!   so preview frames and snapshot renditions are never starved.

use crate::analysis::hand::ImagesHand;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use sw_api::Id;
use sw_ingest::{LiveItem, PacketBus};
use sw_media::AccessUnit;
use tokio::{sync::mpsc, task::JoinHandle};

/// Maximum time allowed for a single timed-still decode + WebP encode.
const DECODE_TIMEOUT: Duration = Duration::from_secs(10);

/// Pure wall-clock schedule state machine for one camera's timed stills.
#[derive(Clone, Debug)]
pub(crate) struct CameraSchedule {
    cadence_us: i64,
    next_tick: i64,
    due_tick: Option<i64>,
    in_flight: bool,
    skipped: u64,
}

impl CameraSchedule {
    /// Starts a schedule aligned to wall-clock multiples of `cadence_us` at `now_us`.
    pub(crate) fn new(cadence_us: i64, now_us: i64) -> Self {
        let cadence_us = cadence_us.max(1);
        let rem = now_us.rem_euclid(cadence_us);
        let (due_tick, next_tick) = if rem == 0 {
            (Some(now_us), now_us.saturating_add(cadence_us))
        } else {
            (None, now_us.saturating_sub(rem).saturating_add(cadence_us))
        };
        Self {
            cadence_us,
            next_tick,
            due_tick,
            in_flight: false,
            skipped: 0,
        }
    }

    /// The next wall-clock tick timestamp in microseconds.
    pub(crate) fn next_tick(&self) -> i64 {
        self.next_tick
    }

    /// Synchronizes whether this camera currently has a timed-still job in flight.
    pub(crate) fn set_in_flight(&mut self, in_flight: bool) {
        self.in_flight = in_flight;
    }

    /// Marks the in-flight decode+store job for this camera as finished.
    #[cfg(test)]
    pub(crate) fn finish(&mut self) {
        self.in_flight = false;
    }

    /// Advances the schedule to `now_us`, returning how many ticks were skipped during the advance.
    pub(crate) fn advance(&mut self, now_us: i64) -> u64 {
        let mut newly_skipped = 0u64;
        while now_us >= self.next_tick {
            if self.due_tick.take().is_some() {
                // Previous tick received no main-stream key picture before the next tick fired.
                self.skipped = self.skipped.saturating_add(1);
                newly_skipped = newly_skipped.saturating_add(1);
            }
            if self.in_flight {
                // Previous still is still being made; skip this tick rather than queueing.
                self.skipped = self.skipped.saturating_add(1);
                newly_skipped = newly_skipped.saturating_add(1);
            } else {
                self.due_tick = Some(self.next_tick);
            }
            self.next_tick = self.next_tick.saturating_add(self.cadence_us);
        }
        newly_skipped
    }

    /// Handles an arriving main-stream key picture with server arrival time `arrival_us`.
    ///
    /// Returns `(take, newly_skipped)`: `take` is `true` when this key picture is the first key
    /// arriving at or after the due tick and should be decoded and stored.
    pub(crate) fn on_key(&mut self, arrival_us: i64) -> (bool, u64) {
        let newly_skipped = self.advance(arrival_us);
        if let Some(due) = self.due_tick
            && arrival_us >= due
            && !self.in_flight
        {
            self.due_tick = None;
            self.in_flight = true;
            return (true, newly_skipped);
        }
        (false, newly_skipped)
    }

    /// Total ticks skipped so far on this schedule.
    #[cfg(test)]
    pub(crate) fn skipped(&self) -> u64 {
        self.skipped
    }
}

/// Resets a camera's `in_flight` flag when the worker finishes or drops a job.
struct InFlightGuard(Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct Job {
    camera: Id,
    unit: AccessUnit,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    skipped: Arc<AtomicU64>,
    _guard: InFlightGuard,
}

struct Watcher {
    every_s: u32,
    bus_id: u64,
    cancelled: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

/// Server-wide coordinator for timed stills across all cameras.
pub struct TimedStills {
    job_tx: Option<mpsc::Sender<Job>>,
    worker: Option<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<tokio::sync::Notify>,
    watchers: BTreeMap<Id, Watcher>,
    in_flight: BTreeMap<Id, Arc<AtomicBool>>,
    skipped: Arc<Mutex<BTreeMap<Id, Arc<AtomicU64>>>>,
}

impl TimedStills {
    /// Starts the single server-wide timed-still worker when the server has a decoder (`FrameMaker`).
    pub fn start(api: Arc<sw_serve::Server>, hand: ImagesHand) -> Self {
        let skipped = Arc::new(Mutex::new(BTreeMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_notify = Arc::new(tokio::sync::Notify::new());
        let Some(maker) = api.frame_maker() else {
            return Self {
                job_tx: None,
                worker: None,
                shutdown,
                shutdown_notify,
                watchers: BTreeMap::new(),
                in_flight: BTreeMap::new(),
                skipped,
            };
        };
        let (job_tx, job_rx) = mpsc::channel(256);
        let worker = tokio::spawn(run_worker(
            api,
            maker,
            hand,
            job_rx,
            shutdown.clone(),
            shutdown_notify.clone(),
        ));
        Self {
            job_tx: Some(job_tx),
            worker: Some(worker),
            shutdown,
            shutdown_notify,
            watchers: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            skipped,
        }
    }

    /// Updates per-camera watchers to match the current recorder state and main-stream lanes.
    ///
    /// Changing a camera's timed-stills cadence or bus replaces only that camera's watcher task and
    /// never disturbs recording or other cameras.
    pub fn reconcile(&mut self, running: bool, main_lanes: &BTreeMap<Id, (u32, PacketBus)>) {
        let Some(job_tx) = self.job_tx.as_ref() else {
            return;
        };

        // Remove watchers that are no longer wanted or whose cadence/bus changed, signalling
        // cancellation so any queued or in-flight work from the old watcher is discarded.
        let mut stale = Vec::new();
        for (camera, watcher) in &self.watchers {
            let keep = running
                && main_lanes.get(camera).is_some_and(|(every_s, bus)| {
                    *every_s > 0 && *every_s == watcher.every_s && bus.id() == watcher.bus_id
                });
            if !keep {
                stale.push(camera.clone());
            }
        }
        for camera in stale {
            if let Some(watcher) = self.watchers.remove(&camera) {
                watcher.cancelled.store(true, Ordering::Release);
                watcher.task.abort();
            }
        }

        if !running {
            return;
        }

        // Start watchers for newly enabled or changed cameras. Reuse the camera's in_flight flag so
        // replacing a watcher never permits a second job while an older job is still pending.
        for (camera, (every_s, bus)) in main_lanes {
            if *every_s == 0 || self.watchers.contains_key(camera) {
                continue;
            }
            let counter = self
                .skipped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(camera.clone())
                .or_insert_with(|| Arc::new(AtomicU64::new(0)))
                .clone();
            let in_flight = self
                .in_flight
                .entry(camera.clone())
                .or_insert_with(|| Arc::new(AtomicBool::new(false)))
                .clone();
            let cancelled = Arc::new(AtomicBool::new(false));
            let cadence_us = cadence_us(*every_s);
            let task = tokio::spawn(watch_camera(
                camera.clone(),
                cadence_us,
                bus.clone(),
                job_tx.clone(),
                in_flight,
                cancelled.clone(),
                counter,
            ));
            self.watchers.insert(
                camera.clone(),
                Watcher {
                    every_s: *every_s,
                    bus_id: bus.id(),
                    cancelled,
                    task,
                },
            );
        }
    }

    /// Snapshot of skipped-tick counts since server start for every camera that has run timed stills.
    pub fn skipped_counts(&self) -> BTreeMap<Id, u64> {
        self.skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, counter)| (id.clone(), counter.load(Ordering::Relaxed)))
            .collect()
    }

    /// Stops all watchers, cancels queued work, and waits briefly for the worker to exit.
    pub async fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        for (_, watcher) in std::mem::take(&mut self.watchers) {
            watcher.cancelled.store(true, Ordering::Release);
            watcher.task.abort();
            let _ = watcher.task.await;
        }
        self.job_tx = None;
        if let Some(worker) = self.worker.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), worker).await;
        }
    }
}

/// Converts a configured cadence in seconds to microseconds, allowing test builds to shorten it via
/// `SW_TEST_TIMED_STILLS_CADENCE_MS` so end-to-end tests complete quickly.
fn cadence_us(every_s: u32) -> i64 {
    if let Some(override_dur) = sw_serve::test_duration("SW_TEST_TIMED_STILLS_CADENCE_MS") {
        let us = i64::try_from(override_dur.as_micros()).unwrap_or(1_000_000);
        return us.max(50_000);
    }
    i64::from(every_s).saturating_mul(1_000_000)
}

async fn watch_camera(
    camera: Id,
    cadence_us: i64,
    bus: PacketBus,
    job_tx: mpsc::Sender<Job>,
    in_flight: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    skipped: Arc<AtomicU64>,
) {
    let mut schedule = CameraSchedule::new(cadence_us, sw_ingest::wall_clock_us());
    schedule.set_in_flight(in_flight.load(Ordering::Acquire));
    let mut announcements = bus.announcements();

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let now_us = sw_ingest::wall_clock_us();
        let wait_us = schedule.next_tick().saturating_sub(now_us).max(0);
        let sleep_dur = Duration::from_micros(u64::try_from(wait_us).unwrap_or(0));

        tokio::select! {
            () = tokio::time::sleep(sleep_dur) => {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                schedule.set_in_flight(in_flight.load(Ordering::Acquire));
                let missed = schedule.advance(sw_ingest::wall_clock_us());
                if missed > 0 {
                    skipped.fetch_add(missed, Ordering::Relaxed);
                }
            }
            item = announcements.next() => {
                let Some(item) = item else {
                    break;
                };
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                if let LiveItem::Frame(unit) = item
                    && unit.key
                {
                    schedule.set_in_flight(in_flight.load(Ordering::Acquire));
                    let (take, missed) = schedule.on_key(unit.arrival_us);
                    if missed > 0 {
                        skipped.fetch_add(missed, Ordering::Relaxed);
                    }
                    if take {
                        in_flight.store(true, Ordering::Release);
                        let job = Job {
                            camera: camera.clone(),
                            unit,
                            deadline: Instant::now() + DECODE_TIMEOUT,
                            cancelled: cancelled.clone(),
                            skipped: skipped.clone(),
                            _guard: InFlightGuard(in_flight.clone()),
                        };
                        if job_tx.try_send(job).is_err() {
                            // Guard dropped above resets in_flight.
                            schedule.set_in_flight(false);
                            skipped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
    }
}

/// Computes the picture's own coded aspect ratio (`width / height`), falling back to 16:9 if either
/// dimension is zero.
fn picture_aspect(unit: &AccessUnit) -> f32 {
    let (w, h) = (unit.parameters.width, unit.parameters.height);
    if w > 0 && h > 0 {
        f32::from(w) / f32::from(h)
    } else {
        16.0 / 9.0
    }
}

async fn run_worker(
    api: Arc<sw_serve::Server>,
    maker: Arc<dyn sw_serve::FrameMaker>,
    hand: ImagesHand,
    mut rx: mpsc::Receiver<Job>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<tokio::sync::Notify>,
) {
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let job = tokio::select! {
            biased;
            () = shutdown_notify.notified() => break,
            job = rx.recv() => match job {
                Some(job) => job,
                None => break,
            },
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if job.cancelled.load(Ordering::Acquire) {
            continue;
        }
        if Instant::now() >= job.deadline {
            job.skipped.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let permit = tokio::select! {
            biased;
            () = shutdown_notify.notified() => break,
            permit = api.acquire_low_priority_decoder() => match permit {
                Some(permit) => permit,
                None => {
                    job.skipped.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            },
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if job.cancelled.load(Ordering::Acquire) {
            continue;
        }
        if Instant::now() >= job.deadline {
            job.skipped.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let aspect = picture_aspect(&job.unit);
        let at_us = job.unit.wall_us;
        let unit = job.unit;
        let deadline = job.deadline;
        let maker = maker.clone();

        // Permit is moved into the decode task and stays held until the native call returns or
        // unwinds, then dropped before any disk write on ImagesHand.
        let decoded = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            maker.rendition(&[unit], 0, aspect, deadline)
        })
        .await;

        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if job.cancelled.load(Ordering::Acquire) {
            continue;
        }

        let frame = match decoded {
            Ok(Ok(frame)) => frame,
            Ok(Err(reason)) => {
                eprintln!(
                    "timed still for camera {}: decode failed: {reason}",
                    job.camera.as_str()
                );
                job.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Err(_) => {
                eprintln!(
                    "timed still for camera {}: decode task failed",
                    job.camera.as_str()
                );
                job.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        let camera_str = job.camera.as_str().to_owned();
        let hand = hand.clone();
        let image = sw_analysis_store::Image {
            width: frame.width,
            height: frame.height,
            bytes: frame.bytes,
        };
        let media_type = frame.media_type;
        let cancelled = job.cancelled.clone();
        let stop = shutdown.clone();
        // Move the camera's in-flight guard into the timed-hand job so it stays held until the
        // write actually ends (even if `try_timed` returns `Late` while the hand is still writing).
        let guard = job._guard;
        let stored = tokio::task::spawn_blocking(move || {
            hand.try_timed(move |store| {
                let _guard = guard;
                store.append_timed_still_checked(&camera_str, at_us, image, media_type, move || {
                    cancelled.load(Ordering::Acquire) || stop.load(Ordering::Acquire)
                })
            })
        })
        .await;

        match stored {
            Ok(Ok(Ok(
                sw_analysis_store::TimedAppendOutcome::Stored
                | sw_analysis_store::TimedAppendOutcome::Duplicate
                | sw_analysis_store::TimedAppendOutcome::Closed
                | sw_analysis_store::TimedAppendOutcome::Cancelled,
            ))) => {}
            Ok(Ok(Err(sw_analysis_store::StoreError::ImageVolumeAway(_)))) => {
                job.skipped.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Ok(Err(sw_analysis_store::StoreError::Sql(ref e))))
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                job.skipped.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Ok(Err(error))) => {
                eprintln!(
                    "timed still for camera {}: store failed: {error}",
                    job.camera.as_str()
                );
                job.skipped.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Err(_)) | Err(_) => {
                job.skipped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: i64 = 1_000_000;

    #[test]
    fn wall_clock_alignment_and_first_key_at_or_after_tick() {
        // Started at :05 on a 30 s cadence -> next tick is :30.
        let mut sched = CameraSchedule::new(30 * SEC, 5 * SEC);
        assert_eq!(sched.next_tick(), 30 * SEC);

        // Key at :20 is before :30 -> ignored.
        assert_eq!(sched.on_key(20 * SEC), (false, 0));
        // Timer fires at :30 -> tick :30 is due, next tick is :60.
        assert_eq!(sched.advance(30 * SEC), 0);
        assert_eq!(sched.next_tick(), 60 * SEC);
        // Key with wall_us slightly before :30 (e.g. buffered frame at 29.9 s) -> ignored.
        assert_eq!(sched.on_key(29 * SEC + 900_000), (false, 0));
        // First key at or after :30 -> taken!
        assert_eq!(sched.on_key(30 * SEC + 400_000), (true, 0));
        // Subsequent key in same interval while finished -> ignored until :60.
        sched.finish();
        assert_eq!(sched.on_key(35 * SEC), (false, 0));
        assert_eq!(sched.skipped(), 0);
    }

    #[test]
    fn missing_key_before_next_tick_is_skipped_and_counted() {
        let mut sched = CameraSchedule::new(30 * SEC, 30 * SEC);
        // Started right on :30, so :30 is due immediately and next_tick is :60.
        assert_eq!(sched.next_tick(), 60 * SEC);
        // No key arrives before :60 -> advancing to :60 skips tick :30 and arms tick :60.
        assert_eq!(sched.advance(60 * SEC), 1);
        assert_eq!(sched.skipped(), 1);
        assert_eq!(sched.next_tick(), 90 * SEC);
        // Key at :61 satisfies tick :60.
        assert_eq!(sched.on_key(61 * SEC), (true, 0));
        assert_eq!(sched.skipped(), 1);
    }

    #[test]
    fn in_flight_still_when_next_tick_fires_skips_and_never_queues() {
        let mut sched = CameraSchedule::new(10 * SEC, 10 * SEC);
        // Take key at :10.2 -> now in_flight.
        assert_eq!(sched.on_key(10 * SEC + 200_000), (true, 0));
        // Next tick fires at :20 while still in_flight -> skipped, NOT queued.
        assert_eq!(sched.advance(20 * SEC), 1);
        assert_eq!(sched.skipped(), 1);
        // Decode finishes at :22; key at :23 must NOT be taken (tick :20 was skipped).
        sched.finish();
        assert_eq!(sched.on_key(23 * SEC), (false, 0));
        // Tick :30 arrives -> key at :30.5 is taken.
        assert_eq!(sched.on_key(30 * SEC + 500_000), (true, 0));
        assert_eq!(sched.skipped(), 1);
    }

    #[test]
    fn multi_tick_gap_counts_every_missed_tick() {
        let mut sched = CameraSchedule::new(10 * SEC, 10 * SEC);
        // Stream goes silent from :10 to :45 -> ticks :10, :20, :30 were missed (3), tick :40 is due.
        assert_eq!(sched.advance(45 * SEC), 3);
        assert_eq!(sched.skipped(), 3);
        assert_eq!(sched.on_key(45 * SEC), (true, 0));
    }

    struct BlockingMaker {
        hold_payload: Vec<u8>,
        entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        decoded: Mutex<Vec<Vec<u8>>>,
    }

    impl sw_serve::FrameMaker for BlockingMaker {
        fn make(
            &self,
            _key: &AccessUnit,
            _display_aspect: Option<&str>,
        ) -> Result<sw_serve::FrameImage, String> {
            Err("unused".into())
        }

        fn rendition(
            &self,
            units: &[AccessUnit],
            target: usize,
            _aspect: f32,
            _deadline: Instant,
        ) -> Result<sw_serve::FrameImage, String> {
            let payload = units[target].data.to_vec();
            self.decoded.lock().unwrap().push(payload.clone());
            if payload == self.hold_payload {
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release.lock().unwrap().take() {
                    let _ = rx.recv();
                }
            }
            Ok(sw_serve::FrameImage {
                width: 640,
                height: 360,
                media_type: "image/webp",
                bytes: payload,
            })
        }
    }

    fn key_unit(payload: &[u8], arrival_us: i64, wall_us: i64, seq: u64) -> AccessUnit {
        AccessUnit {
            data: payload.to_vec().into(),
            parameters: Arc::new(sw_media::Parameters {
                codec: sw_media::Codec::H264,
                sample_entry: Vec::new().into(),
                width: 640,
                height: 360,
            }),
            key: true,
            wall_us,
            arrival_us,
            camera_tick: 0,
            sequence: seq,
            nominal_ticks: 3000,
        }
    }

    #[tokio::test]
    async fn turning_timed_stills_off_cancels_queued_and_in_flight_work() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let maker = Arc::new(BlockingMaker {
            hold_payload: b"cam-a".to_vec(),
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(Some(release_rx)),
            decoded: Mutex::new(Vec::new()),
        });

        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );
        api.set_frame_maker(maker.clone());
        let (_, root) = crate::analysis_config::store_paths(&data);
        let timed_db = crate::analysis_config::timed_store_path(&data);
        let images = sw_analysis_store::ImageRoot::data(&root);
        let hand = ImagesHand::spawn(&data, &images).unwrap();
        hand.timed_task(|_| ()).unwrap();

        let mut stills = TimedStills::start(api, hand);
        let cam_a = Id::try_from("00000000-0000-0000-0000-000000000001".to_owned()).unwrap();
        let cam_b = Id::try_from("00000000-0000-0000-0000-000000000002".to_owned()).unwrap();
        let bus_a = PacketBus::new(0);
        let bus_b = PacketBus::new(0);

        let mut lanes = BTreeMap::new();
        lanes.insert(cam_a.clone(), (10, bus_a.clone()));
        lanes.insert(cam_b.clone(), (10, bus_b.clone()));
        stills.reconcile(true, &lanes);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let now = sw_ingest::wall_clock_us();
        let tick = ((now / (10 * SEC)) + 1) * (10 * SEC);
        // Trigger cam-a and hold the decoder on it.
        bus_a.publish(key_unit(b"cam-a", tick + 100_000, tick + 100_000, 1));
        tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("cam-a did not enter decoder");
        })
        .await
        .unwrap();

        // While the decoder is held on cam-a, queue cam-b's key, then turn cam-b off.
        bus_b.publish(key_unit(b"cam-b", tick + 200_000, tick + 200_000, 1));
        tokio::time::sleep(Duration::from_millis(50)).await;
        lanes.remove(&cam_b);
        stills.reconcile(true, &lanes);

        // Release the decoder and wait for cam-a's still to land.
        release_tx.send(()).unwrap();
        let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let (items, _) = reader
                .timed_stills_range(cam_a.as_str(), 0, i64::MAX, 10)
                .unwrap();
            if !items.is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "cam-a still was not stored");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;

        let (cam_b_items, _) = reader
            .timed_stills_range(cam_b.as_str(), 0, i64::MAX, 10)
            .unwrap();
        assert!(
            cam_b_items.is_empty(),
            "turned-off cam-b still was stored after decoder release: {:?}",
            cam_b_items
        );
        let decoded = maker.decoded.lock().unwrap().clone();
        assert!(
            !decoded.contains(&b"cam-b".to_vec()),
            "turned-off cam-b job was still decoded after being cancelled"
        );
        stills.shutdown().await;
    }

    #[tokio::test]
    async fn replaced_watcher_keeps_in_flight_flag_and_shutdown_drops_queued_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let maker = Arc::new(BlockingMaker {
            hold_payload: b"cam-a-1".to_vec(),
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(Some(release_rx)),
            decoded: Mutex::new(Vec::new()),
        });

        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );
        api.set_frame_maker(maker.clone());
        let (_, root) = crate::analysis_config::store_paths(&data);
        let timed_db = crate::analysis_config::timed_store_path(&data);
        let images = sw_analysis_store::ImageRoot::data(&root);
        let hand = ImagesHand::spawn(&data, &images).unwrap();
        hand.timed_task(|_| ()).unwrap();

        let mut stills = TimedStills::start(api, hand);
        let cam_a = Id::try_from("00000000-0000-0000-0000-000000000001".to_owned()).unwrap();
        let cam_b = Id::try_from("00000000-0000-0000-0000-000000000002".to_owned()).unwrap();
        let bus_a = PacketBus::new(0);
        let bus_b = PacketBus::new(0);

        let mut lanes = BTreeMap::new();
        lanes.insert(cam_a.clone(), (10, bus_a.clone()));
        lanes.insert(cam_b.clone(), (10, bus_b.clone()));
        stills.reconcile(true, &lanes);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let now = sw_ingest::wall_clock_us();
        let tick = ((now / (30 * SEC)) + 1) * (30 * SEC);
        // Trigger cam-a and hold the decoder on it.
        bus_a.publish(key_unit(b"cam-a-1", tick + 100_000, tick + 100_000, 1));
        tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("cam-a did not enter decoder");
        })
        .await
        .unwrap();

        // Replace cam-a's watcher (change cadence 10 -> 30) while its old job is still decoding.
        // The replaced watcher must keep in_flight = true and skip instead of queueing cam-a-2.
        lanes.insert(cam_a.clone(), (30, bus_a.clone()));
        stills.reconcile(true, &lanes);
        tokio::time::sleep(Duration::from_millis(30)).await;
        bus_a.publish(key_unit(
            b"cam-a-2",
            tick + 30 * SEC + 100_000,
            tick + 30 * SEC + 100_000,
            2,
        ));
        // Also queue cam-b while cam-a-1 is held, then verify replacement admission BEFORE shutdown.
        bus_b.publish(key_unit(b"cam-b-1", tick + 200_000, tick + 200_000, 1));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            maker.decoded.lock().unwrap().clone(),
            vec![b"cam-a-1".to_vec()],
            "replacement watcher must not admit cam-a-2 before shutdown while cam-a-1 is in flight"
        );
        assert!(
            stills.skipped_counts().get(&cam_a).copied().unwrap_or(0) >= 1,
            "replacement watcher should count the skipped tick while cam-a-1 is in flight"
        );

        // Release the decoder concurrently with shutdown so worker exits cleanly.
        let shutdown_fut = stills.shutdown();
        let release_handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = release_tx.send(());
        });
        shutdown_fut.await;
        release_handle.await.unwrap();

        let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
        let (a_items, _) = reader
            .timed_stills_range(cam_a.as_str(), 0, i64::MAX, 10)
            .unwrap();
        let (b_items, _) = reader
            .timed_stills_range(cam_b.as_str(), 0, i64::MAX, 10)
            .unwrap();
        assert!(
            a_items.is_empty(),
            "cancelled cam-a job should not be stored after watcher replacement/shutdown: {a_items:?}"
        );
        assert!(
            b_items.is_empty(),
            "queued cam-b job should not be stored after shutdown: {b_items:?}"
        );
        let decoded = maker.decoded.lock().unwrap().clone();
        assert_eq!(
            decoded,
            vec![b"cam-a-1".to_vec()],
            "neither replaced cam-a-2 nor shutdown-dropped cam-b-1 should have been decoded"
        );
    }

    /// A key picture whose `arrival_us` is at or after the wall-clock tick (`:30.020`)
    /// while its arrival-anchored `wall_us` is just before it (`:29.980`) must be accepted for the
    /// `:30` tick and stored at `wall_us`.
    #[tokio::test]
    async fn straddling_arrival_and_wall_timestamps_decides_by_arrival_and_stores_wall() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        let maker = Arc::new(BlockingMaker {
            hold_payload: Vec::new(),
            entered: Mutex::new(None),
            release: Mutex::new(None),
            decoded: Mutex::new(Vec::new()),
        });
        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );
        api.set_frame_maker(maker);
        let (_, root) = crate::analysis_config::store_paths(&data);
        let timed_db = crate::analysis_config::timed_store_path(&data);
        let images = sw_analysis_store::ImageRoot::data(&root);
        let hand = ImagesHand::spawn(&data, &images).unwrap();
        hand.timed_task(|_| ()).unwrap();

        let mut stills = TimedStills::start(api, hand);
        let cam = Id::try_from("00000000-0000-0000-0000-000000000001".to_owned()).unwrap();
        let bus = PacketBus::new(0);
        let mut lanes = BTreeMap::new();
        lanes.insert(cam.clone(), (30, bus.clone()));
        stills.reconcile(true, &lanes);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let now = sw_ingest::wall_clock_us();
        let tick = ((now / (30 * SEC)) + 1) * (30 * SEC);
        let arrival_us = tick + 20_000;
        let wall_us = tick - 20_000;
        bus.publish(key_unit(b"straddle", arrival_us, wall_us, 1));

        let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
        let deadline = Instant::now() + Duration::from_millis(400);
        let stored = loop {
            let (items, _) = reader
                .timed_stills_range(cam.as_str(), 0, i64::MAX, 10)
                .unwrap();
            if !items.is_empty() || Instant::now() >= deadline {
                break items;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        stills.shutdown().await;

        assert_eq!(
            stored.len(),
            1,
            "key straddling tick (arrival={arrival_us}, wall={wall_us}, tick={tick}) was not captured"
        );
        assert_eq!(
            stored[0].at_us, wall_us,
            "stored timestamp must remain the documented arrival-anchored wall_us"
        );
    }

    struct HookReset;
    impl Drop for HookReset {
        fn drop(&mut self) {
            sw_analysis_store::set_timed_before_commit_hook(None);
        }
    }

    fn install_before_commit_gate(
        root: std::path::PathBuf,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        HookReset,
    ) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(Some(release_rx));
        sw_analysis_store::set_timed_before_commit_hook(Some(Box::new(move |dir| {
            if dir != root {
                return;
            }
            if let Some(tx) = entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        })));
        (entered_rx, release_tx, HookReset)
    }

    fn all_timed_pack_lengths(root: &std::path::Path) -> Vec<u64> {
        let mut out = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<u64>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("pack")
                    && let Ok(meta) = std::fs::metadata(&path)
                {
                    out.push(meta.len());
                }
            }
        }
        walk(&root.join("timed"), &mut out);
        out
    }

    async fn wait_timed_hand_idle(hand: &ImagesHand) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let h = hand.clone();
            let ok = tokio::task::spawn_blocking(move || h.timed_task(|_| ()).is_ok())
                .await
                .unwrap();
            if ok {
                return;
            }
            assert!(Instant::now() < deadline, "timed hand did not become idle");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A timed append held after decode and before
    /// SQLite commit must abort and truncate its pack tail on all three cancellation triggers:
    /// camera turned off, watcher replaced (with replacement admission checked before shutdown),
    /// and server shutdown.
    #[tokio::test]
    async fn cancellation_after_decode_and_before_commit_aborts_on_off_replace_and_shutdown() {
        let _hook_lock = crate::analysis::hand::timed_hook_lock().lock().await;

        for mode in ["off", "replace", "shutdown"] {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().canonicalize().unwrap().join("data");
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&data)
                    .unwrap();
            }
            let maker = Arc::new(BlockingMaker {
                hold_payload: Vec::new(),
                entered: Mutex::new(None),
                release: Mutex::new(None),
                decoded: Mutex::new(Vec::new()),
            });
            let api = Arc::new(
                sw_serve::Server::bind(
                    &data,
                    &data.join("control.sock"),
                    std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                    None,
                )
                .await
                .unwrap(),
            );
            api.set_frame_maker(maker.clone());
            let (_, root) = crate::analysis_config::store_paths(&data);
            let timed_db = crate::analysis_config::timed_store_path(&data);
            let images = sw_analysis_store::ImageRoot::data(&root);
            let hand = ImagesHand::spawn(&data, &images).unwrap();
            hand.timed_task(|_| ()).unwrap();

            let (entered_rx, release_tx, _reset) = install_before_commit_gate(root.clone());

            let mut stills = TimedStills::start(api, hand.clone());
            let cam_a = Id::try_from("00000000-0000-0000-0000-000000000001".to_owned()).unwrap();
            let bus_a = PacketBus::new(0);
            let mut lanes = BTreeMap::new();
            lanes.insert(cam_a.clone(), (10, bus_a.clone()));
            stills.reconcile(true, &lanes);
            tokio::time::sleep(Duration::from_millis(30)).await;

            let now = sw_ingest::wall_clock_us();
            let tick = ((now / (30 * SEC)) + 1) * (30 * SEC);
            bus_a.publish(key_unit(b"first-still", tick + 100_000, tick + 100_000, 1));

            tokio::task::spawn_blocking(move || {
                entered_rx
                    .recv_timeout(Duration::from_secs(3))
                    .expect("timed append did not reach before-commit hook");
            })
            .await
            .unwrap();

            match mode {
                "off" => {
                    lanes.remove(&cam_a);
                    stills.reconcile(true, &lanes);
                    release_tx.send(()).unwrap();
                    wait_timed_hand_idle(&hand).await;
                }
                "replace" => {
                    lanes.insert(cam_a.clone(), (30, bus_a.clone()));
                    stills.reconcile(true, &lanes);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    // Publish a key at the replacement watcher's next tick BEFORE releasing the
                    // held append and BEFORE shutdown: the replacement watcher must NOT admit it.
                    bus_a.publish(key_unit(
                        b"second-still",
                        tick + 30 * SEC + 100_000,
                        tick + 30 * SEC + 100_000,
                        2,
                    ));
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    assert_eq!(
                        maker.decoded.lock().unwrap().clone(),
                        vec![b"first-still".to_vec()],
                        "replacement watcher must not admit a second still while first write is held"
                    );
                    release_tx.send(()).unwrap();
                    wait_timed_hand_idle(&hand).await;
                    // Check before shutdown that the cancelled first still was not committed and
                    // second-still was never decoded.
                    let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
                    let (items, _) = reader
                        .timed_stills_range(cam_a.as_str(), 0, i64::MAX, 10)
                        .unwrap();
                    assert!(
                        items.is_empty(),
                        "mode=replace: cancelled append must not commit before shutdown, got {items:?}"
                    );
                    assert_eq!(
                        maker.decoded.lock().unwrap().clone(),
                        vec![b"first-still".to_vec()],
                        "mode=replace: second-still must never have been decoded before shutdown"
                    );
                }
                "shutdown" => {
                    let release_handle = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let _ = release_tx.send(());
                    });
                    stills.shutdown().await;
                    release_handle.await.unwrap();
                    wait_timed_hand_idle(&hand).await;
                }
                _ => unreachable!(),
            }

            if mode != "shutdown" {
                stills.shutdown().await;
            }

            let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
            let (items, _) = reader
                .timed_stills_range(cam_a.as_str(), 0, i64::MAX, 10)
                .unwrap();
            assert!(
                items.is_empty(),
                "mode={mode}: cancelled timed still must not commit, got {items:?}"
            );
            let pack_lens = all_timed_pack_lengths(&root);
            assert!(
                pack_lens.iter().all(|&len| len == 0),
                "mode={mode}: rollback must truncate uncommitted pack tail to 0, got {pack_lens:?}"
            );
        }
    }

    /// When `try_timed` returns `Late` while the
    /// timed-hand write is still running, the camera's in-flight guard must stay held until the
    /// write actually ends so the next capture for that camera is not admitted meanwhile.
    #[tokio::test]
    async fn late_append_keeps_in_flight_guard_until_write_finishes() {
        let _hook_lock = crate::analysis::hand::timed_hook_lock().lock().await;

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        let maker = Arc::new(BlockingMaker {
            hold_payload: Vec::new(),
            entered: Mutex::new(None),
            release: Mutex::new(None),
            decoded: Mutex::new(Vec::new()),
        });
        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );
        api.set_frame_maker(maker.clone());
        let (_, root) = crate::analysis_config::store_paths(&data);
        let timed_db = crate::analysis_config::timed_store_path(&data);
        let images = sw_analysis_store::ImageRoot::data(&root);
        let hand = ImagesHand::spawn(&data, &images).unwrap();
        hand.timed_task(|_| ()).unwrap();

        let (entered_rx, release_tx, _reset) = install_before_commit_gate(root.clone());

        let mut stills = TimedStills::start(api, hand.clone());
        let cam_a = Id::try_from("00000000-0000-0000-0000-000000000001".to_owned()).unwrap();
        let bus_a = PacketBus::new(0);
        let mut lanes = BTreeMap::new();
        lanes.insert(cam_a.clone(), (10, bus_a.clone()));
        stills.reconcile(true, &lanes);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let now = sw_ingest::wall_clock_us();
        let tick = ((now / (10 * SEC)) + 1) * (10 * SEC);
        bus_a.publish(key_unit(b"late-first", tick + 100_000, tick + 100_000, 1));

        tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("timed append did not reach before-commit hook");
        })
        .await
        .unwrap();

        // Wait until `try_timed` times out with `Late` (IMAGE_WAIT = 2 s) and the worker records
        // the skip and moves on while the held append is STILL running on the timed hand.
        let deadline = Instant::now() + Duration::from_secs(4);
        while stills.skipped_counts().get(&cam_a).copied().unwrap_or(0) == 0 {
            assert!(
                Instant::now() < deadline,
                "worker did not observe Late within 4 s"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // Publish a second key at the next tick while the Late write is STILL running.
        bus_a.publish(key_unit(
            b"must-not-admit",
            tick + 10 * SEC + 100_000,
            tick + 10 * SEC + 100_000,
            2,
        ));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            maker.decoded.lock().unwrap().clone(),
            vec![b"late-first".to_vec()],
            "a Late append must keep in_flight held until the write finishes"
        );

        // Now release the held write; it finishes and commits, and releases in_flight.
        release_tx.send(()).unwrap();
        wait_timed_hand_idle(&hand).await;

        let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
        let (items, _) = reader
            .timed_stills_range(cam_a.as_str(), 0, i64::MAX, 10)
            .unwrap();
        assert_eq!(items.len(), 1, "the Late write should commit when released");
        assert_eq!(items[0].at_us, tick + 100_000);

        // After the Late write finishes, a later tick IS admitted and stored.
        bus_a.publish(key_unit(
            b"after-release",
            tick + 20 * SEC + 100_000,
            tick + 20 * SEC + 100_000,
            3,
        ));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let (items, _) = reader
                .timed_stills_range(cam_a.as_str(), 0, i64::MAX, 10)
                .unwrap();
            if items.len() == 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "subsequent capture after Late write ended was not admitted"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stills.shutdown().await;
    }
}
