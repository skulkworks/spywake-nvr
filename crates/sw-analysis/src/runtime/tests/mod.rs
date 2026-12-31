//! The runtime's harness: ten (or fewer) cameras on real `PacketBus`es, a decoder double with a pool of 8, a
//! detector double whose runs take simulated time, a recording sink, and a manual wall clock.
//!
//! Time: the wall clock is a `ManualClock` the test moves. Pictures carry `wall_us` = the clock when published. The
//! detector double's run started at clock `t` returns once the clock reaches `t + cost`. After every move the test
//! waits (`settle`) until each camera thread has handled every item its bus carried and every run due by the clock
//! has returned, so a simulated hour runs as fast as the threads can do the work, independent of machine load.
//! Real time enters only where the runtime polls (every 20 ms) and in tests that say so.

mod boxes;
mod faults;
mod load;
mod motion;
mod outputs;
mod soak;
mod states;
mod tiles;

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use sw_cadence::Schedule;
use sw_geom::{CellMask, Rect, Us};
use sw_incident::{
    CloseReason, IncidentEvent, IncidentSettings, PreviewPolicy, RecordingCue, SnapshotPolicy,
};
use sw_ingest::PacketBus;
use sw_media::{AccessUnit, Codec, Parameters};
use sw_motion::{GRID_H, GRID_W, MotionParams};
use sw_track::report::{EndReason, Lifecycle, ReportSettings};
use sw_track::rider::RiderSettings;
use sw_track::tracker::TrackerSettings;
use sw_vision::{ClassMap, Decoder, Detector, ModelInfo, Picture, RawDetection, VisionError};
use uuid::Uuid;

use super::*;
use crate::camera::{CameraConfig, PictureOut, StepOut};

pub(super) const SEC: Us = 1_000_000;
pub(super) const MS: Us = 1_000;
/// 2023-11-14, a plausible wall clock.
pub(super) const T0: Us = 1_700_000_000_000_000;
const WIDTH: u16 = 160;
const HEIGHT: u16 = 90;
/// The native picture of a camera with tiles: a little wider than one tile and lower, so a tile is as high as the picture.
const NATIVE: (u16, u16) = (800, 450);

// --- Clock ---

pub(super) struct ManualClock {
    now: AtomicI64,
    lock: Mutex<()>,
    moved: Condvar,
}

impl ManualClock {
    fn new(t: Us) -> Arc<ManualClock> {
        Arc::new(ManualClock {
            now: AtomicI64::new(t),
            lock: Mutex::new(()),
            moved: Condvar::new(),
        })
    }

    pub(super) fn now(&self) -> Us {
        self.now.load(Ordering::Acquire)
    }

    pub(super) fn set(&self, t: Us) {
        let _guard = self.lock.lock().unwrap();
        self.now.store(t, Ordering::Release);
        self.moved.notify_all();
    }

    /// Waits until the clock reaches `t` or `release` is set; gives up after `limit` of real time.
    fn wait_until(&self, t: Us, release: &AtomicBool, limit: Duration) {
        let end = Instant::now() + limit;
        let mut guard = self.lock.lock().unwrap();
        while self.now() < t && !release.load(Ordering::Acquire) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            guard = self
                .moved
                .wait_timeout(guard, left.min(Duration::from_millis(20)))
                .unwrap()
                .0;
        }
    }
}

// --- Pictures: the scene of a camera at a time is at most one bright box, carried in the unit's bytes ---

fn unit(at_us: Us, sequence: u64, key: bool, object: Option<Rect>) -> AccessUnit {
    let data = object.map_or_else(Bytes::new, |r| {
        let mut b = Vec::with_capacity(16);
        for v in [r.x, r.y, r.w, r.h] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        Bytes::from(b)
    });
    AccessUnit {
        data,
        parameters: Arc::new(Parameters {
            codec: Codec::H264,
            sample_entry: Bytes::new(),
            width: WIDTH,
            height: HEIGHT,
        }),
        key,
        wall_us: at_us,
        arrival_us: at_us,
        camera_tick: 0,
        sequence,
        nominal_ticks: 0,
    }
}

fn object_of(unit: &AccessUnit) -> Option<Rect> {
    let b = unit.data.get(..16)?;
    let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    Rect::new(f(0), f(4), f(8), f(12)).ok()
}

/// The brightness of the picture where there is no object.
pub(super) const BACKGROUND: u8 = 80;

/// Controls one camera's decoder double.
pub(super) struct DecoderControl {
    /// How bright the object is painted; the detector double sees one over 150.
    pub(super) brightness: AtomicU8,
    hung: Mutex<bool>,
    unhung: Condvar,
    /// Real time each decode takes.
    delay_us: AtomicU64,
    pub(super) pool_full: AtomicU64,
    pub(super) decodes: AtomicU64,
    /// Decodes begun, counted before a hang.
    pub(super) entered: AtomicU64,
    /// Decodes stopped inside the hang right now: a thread counted here is in a decode that has not returned.
    pub(super) parked: AtomicU64,
    /// The decoder factory fails while set.
    pub(super) factory_fails: AtomicBool,
    /// Decoders made by the factory.
    pub(super) made: AtomicU64,
    /// Answers the next decodes give instead of a picture, in order.
    pub(super) script: Mutex<VecDeque<Scripted>>,
}

/// A decode's scripted answer.
#[derive(Clone, Copy, Debug)]
pub(super) enum Scripted {
    /// `Err(VisionError::NeedKey)`.
    NeedKey,
    /// `Err(VisionError::Failed)`.
    Error,
    /// `Ok(None)`: decoded, but the pool had no picture to give.
    PoolFull,
}

impl Default for DecoderControl {
    fn default() -> Self {
        DecoderControl {
            brightness: AtomicU8::new(220),
            hung: Mutex::default(),
            unhung: Condvar::default(),
            delay_us: AtomicU64::default(),
            pool_full: AtomicU64::default(),
            decodes: AtomicU64::default(),
            entered: AtomicU64::default(),
            parked: AtomicU64::default(),
            factory_fails: AtomicBool::default(),
            made: AtomicU64::default(),
            script: Mutex::default(),
        }
    }
}

impl DecoderControl {
    pub(super) fn hang(&self, hung: bool) {
        *self.hung.lock().unwrap() = hung;
        self.unhung.notify_all();
    }

    pub(super) fn set_delay(&self, delay: Duration) {
        self.delay_us
            .store(u64::try_from(delay.as_micros()).unwrap(), Ordering::Release);
    }
}

/// Paints the unit's box into a 160×90 picture; a pool of 8 live pictures as `VtDecoder` has.
struct SimDecoder {
    ctl: Arc<DecoderControl>,
    live: LivePictures,
}

impl Decoder for SimDecoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, VisionError> {
        self.ctl.entered.fetch_add(1, Ordering::Release);
        {
            let mut hung = self.ctl.hung.lock().unwrap();
            if *hung {
                self.ctl.parked.fetch_add(1, Ordering::Release);
                while *hung {
                    hung = self.ctl.unhung.wait(hung).unwrap();
                }
                self.ctl.parked.fetch_sub(1, Ordering::Release);
            }
        }
        let delay = self.ctl.delay_us.load(Ordering::Acquire);
        if delay > 0 {
            std::thread::sleep(Duration::from_micros(delay));
        }
        self.ctl.decodes.fetch_add(1, Ordering::Relaxed);
        if let Some(answer) = self.ctl.script.lock().unwrap().pop_front() {
            return match answer {
                Scripted::NeedKey => Err(VisionError::NeedKey),
                Scripted::Error => Err(VisionError::Failed("sim decode error".to_string())),
                Scripted::PoolFull => Ok(None),
            };
        }
        if self.live.now() >= DECODER_PICTURES {
            self.ctl.pool_full.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        let (w, h) = (usize::from(WIDTH), usize::from(HEIGHT));
        let mut y = vec![BACKGROUND; w * h];
        if let Some(r) = object_of(unit) {
            let brightness = self.ctl.brightness.load(Ordering::Acquire);
            let x0 = ((r.x * w as f32) as usize).min(w);
            let x1 = ((r.right() * w as f32).ceil() as usize).min(w);
            let y0 = ((r.y * h as f32) as usize).min(h);
            let y1 = ((r.bottom() * h as f32).ceil() as usize).min(h);
            for row in y0..y1 {
                y[row * w + x0..row * w + x1].fill(brightness);
            }
        }
        let picture = Picture::from_nv12(
            unit.wall_us,
            unit.sequence,
            WIDTH,
            HEIGHT,
            16.0 / 9.0,
            y,
            vec![128; w * h / 2],
        )?;
        Ok(Some(picture))
    }

    fn decode_with_native(
        &mut self,
        unit: &AccessUnit,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        let Some(picture) = self.decode(unit)? else {
            return Ok(None);
        };
        let pixels = usize::from(NATIVE.0) * usize::from(NATIVE.1);
        let native = Picture::from_nv12(
            unit.wall_us,
            unit.sequence,
            NATIVE.0,
            NATIVE.1,
            16.0 / 9.0,
            vec![80; pixels],
            vec![128; pixels / 2],
        )?;
        Ok(Some((picture, Some(native))))
    }

    fn reset(&mut self) {}
}

// --- Detector double ---

/// Controls the detector double (every worker's instance).
pub(super) struct DetectorControl {
    clock: Arc<ManualClock>,
    /// Simulated duration of a run, or of its look at the whole picture where it has tiles.
    pub(super) cost_us: AtomicI64,
    /// Simulated duration of a look at one tile. Nothing is found in one.
    pub(super) tile_cost_us: AtomicI64,
    /// A look begun while another worker's lasts takes twice as long, as on one GPU.
    pub(super) one_gpu: AtomicBool,
    /// Real duration of a run (µs), on top of the simulated one.
    pub(super) real_cost_us: AtomicU64,
    /// The next this many runs fail at once.
    pub(super) fail_runs: AtomicU32,
    /// The next this many runs fail when they end (after their simulated time).
    pub(super) fail_at_end: AtomicU32,
    /// The next this many runs panic at once (a detector that breaks its worker).
    pub(super) panic_runs: AtomicU32,
    /// The next this many loaded detectors panic when asked for their model.
    pub(super) panic_model: AtomicU32,
    /// Loads fail while set.
    pub(super) load_fails: AtomicBool,
    /// Runs find nothing while set (plain motion: the picture changes, but no object is recognised).
    pub(super) blind: AtomicBool,
    /// Every load waits for this lock, after it is counted in `loads`.
    pub(super) load_gate: Mutex<()>,
    pub(super) loads: AtomicU64,
    pub(super) runs: AtomicU64,
    /// The model version of every run begun, in order.
    pub(super) ran: Mutex<Vec<String>>,
    /// Lets every waiting run return whatever the clock.
    release: AtomicBool,
    running: Mutex<Vec<Us>>,
    version: Mutex<String>,
}

impl DetectorControl {
    fn new(clock: Arc<ManualClock>, cost_us: Us) -> Arc<DetectorControl> {
        Arc::new(DetectorControl {
            clock,
            cost_us: AtomicI64::new(cost_us),
            tile_cost_us: AtomicI64::new(cost_us),
            one_gpu: AtomicBool::new(false),
            real_cost_us: AtomicU64::new(0),
            fail_runs: AtomicU32::new(0),
            fail_at_end: AtomicU32::new(0),
            panic_runs: AtomicU32::new(0),
            panic_model: AtomicU32::new(0),
            load_fails: AtomicBool::new(false),
            blind: AtomicBool::new(false),
            load_gate: Mutex::new(()),
            loads: AtomicU64::new(0),
            runs: AtomicU64::new(0),
            ran: Mutex::new(Vec::new()),
            release: AtomicBool::new(false),
            running: Mutex::new(Vec::new()),
            version: Mutex::new("1".to_string()),
        })
    }

    pub(super) fn factory(self: &Arc<Self>) -> DetectorFactory {
        let ctl = Arc::clone(self);
        Arc::new(move || {
            ctl.loads.fetch_add(1, Ordering::Relaxed);
            // The version is the one set when the load began, as a real load reads its package first.
            let version = ctl.version.lock().unwrap().clone();
            drop(ctl.load_gate.lock().unwrap_or_else(|e| e.into_inner()));
            if ctl.load_fails.load(Ordering::Acquire) {
                return Err(VisionError::NotLoaded("sim".to_string()));
            }
            let model = ModelInfo {
                name: "sim".to_string(),
                version,
                family: "sim".to_string(),
                input: 512,
                compute: "gpu".to_string(),
                licence: "MIT".to_string(),
                package_sha256: "0".repeat(64),
            };
            Ok(LoadedDetector {
                detector: Box::new(SimDetector {
                    ctl: Arc::clone(&ctl),
                    model,
                }),
                classes: ClassMap::from_toml("[labels]\n1 = 1\n").unwrap(),
            })
        })
    }

    pub(super) fn set_version(&self, version: &str) {
        *self.version.lock().unwrap() = version.to_string();
    }

    /// Runs in progress whose simulated end is at or before `now`.
    fn due(&self, now: Us) -> usize {
        self.running
            .lock()
            .unwrap()
            .iter()
            .filter(|&&end| end <= now)
            .count()
    }

    pub(super) fn running(&self) -> usize {
        self.running.lock().unwrap().len()
    }

    pub(super) fn release_all(&self) {
        self.release.store(true, Ordering::Release);
        self.clock.set(self.clock.now());
    }
}

/// Finds the bright box in the picture, after `cost_us` of simulated time.
struct SimDetector {
    ctl: Arc<DetectorControl>,
    model: ModelInfo,
}

impl Detector for SimDetector {
    fn model(&self) -> &ModelInfo {
        if self
            .ctl
            .panic_model
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
        {
            panic!("sim detector's model panicked");
        }
        &self.model
    }

    fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
        let ctl = &self.ctl;
        ctl.ran.lock().unwrap().push(self.model.version.clone());
        if ctl
            .fail_runs
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(VisionError::Failed("sim failure".to_string()));
        }
        if ctl
            .panic_runs
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
        {
            panic!("sim detector panicked");
        }
        let real = ctl.real_cost_us.load(Ordering::Acquire);
        if real > 0 {
            std::thread::sleep(Duration::from_micros(real));
        }
        let cost = if picture.is_cropped() {
            &ctl.tile_cost_us
        } else {
            &ctl.cost_us
        };
        let end = {
            let mut running = ctl.running.lock().unwrap();
            let slow = ctl.one_gpu.load(Ordering::Acquire) && !running.is_empty();
            let end = ctl.clock.now() + cost.load(Ordering::Acquire) * if slow { 2 } else { 1 };
            running.push(end);
            end
        };
        ctl.clock
            .wait_until(end, &ctl.release, Duration::from_secs(20));
        {
            let mut running = ctl.running.lock().unwrap();
            if let Some(i) = running.iter().position(|&e| e == end) {
                running.swap_remove(i);
            }
        }
        ctl.runs.fetch_add(1, Ordering::Relaxed);
        if ctl
            .fail_at_end
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(VisionError::Failed("sim failure at the end".to_string()));
        }
        if ctl.blind.load(Ordering::Acquire) || picture.is_cropped() {
            return Ok(Vec::new());
        }
        Ok(picture.with_luma(|y, w, h, stride| {
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
            for row in 0..h {
                for col in 0..w {
                    if y[row * stride + col] > 150 {
                        x0 = x0.min(col);
                        y0 = y0.min(row);
                        x1 = x1.max(col + 1);
                        y1 = y1.max(row + 1);
                    }
                }
            }
            if x1 <= x0 {
                return Vec::new();
            }
            let (w, h) = (w as f32, h as f32);
            vec![RawDetection {
                rect: Rect::from_corners(
                    x0 as f32 / w,
                    y0 as f32 / h,
                    x1 as f32 / w,
                    y1 as f32 / h,
                )
                .unwrap(),
                confidence: 0.8,
                label: 1,
            }]
        }))
    }
}

// --- Sink double ---

#[derive(Debug, Default, Clone)]
pub(super) struct TrackLog {
    pub(super) started: u32,
    pub(super) ended: u32,
    pub(super) reason: Option<EndReason>,
    pub(super) last_us: Us,
}

#[derive(Debug, Default, Clone)]
pub(super) struct IncidentLog {
    pub(super) opened: u32,
    pub(super) closed: u32,
    pub(super) reason: Option<CloseReason>,
    pub(super) end_us: Option<Us>,
    pub(super) activity_end_us: Us,
}

#[derive(Debug, Default)]
pub(super) struct CamLog {
    pub(super) pictures: u64,
    pub(super) steps: u64,
    pub(super) tracks: BTreeMap<Uuid, TrackLog>,
    /// When each track was confirmed, in the order of its id.
    pub(super) confirmed: BTreeMap<Uuid, Us>,
    pub(super) incidents: BTreeMap<Uuid, IncidentLog>,
    pub(super) cues: Vec<RecordingCue>,
    /// Motion incidents published, in order.
    pub(super) motions: Vec<sw_incident::IncidentState>,
    /// Motion intervals that ended as no incident.
    pub(super) motions_dropped: Vec<Uuid>,
    pub(super) previews_due: u64,
    pub(super) previews_dropped: u64,
    pub(super) snapshot_asks: u64,
    pub(super) held: VecDeque<(Us, HeldPicture)>,
    pub(super) held_max: usize,
    pub(super) tickets_seen: Vec<sw_cadence::Cause>,
    pub(super) last_track_ops_us: Option<Us>,
}

impl CamLog {
    fn step(&mut self, out: &StepOut) {
        for record in &out.report.lifecycle {
            if let Lifecycle::Confirmed(t) = record {
                self.confirmed
                    .insert(t.id, t.confirmed_us.unwrap_or(t.last_us));
            }
            // A track's first event: `Started`, or `Confirmed` of one first sent already confirmed.
            let starts = crate::runtime::sink::starts_track(record);
            match record {
                Lifecycle::Started(t) | Lifecycle::Confirmed(t) if starts => {
                    self.tracks.entry(t.id).or_default().started += 1;
                }
                Lifecycle::Ended(t) => {
                    let log = self.tracks.entry(t.id).or_default();
                    log.ended += 1;
                    log.reason = t.end;
                    log.last_us = t.last_us;
                }
                Lifecycle::Started(_) | Lifecycle::Confirmed(_) | Lifecycle::Changed(_) => {}
            }
        }
        for event in &out.incidents {
            match event {
                IncidentEvent::Opened(i) => self.incidents.entry(i.id).or_default().opened += 1,
                IncidentEvent::Closed(i) => {
                    let log = self.incidents.entry(i.id).or_default();
                    log.closed += 1;
                    log.reason = i.close;
                    log.end_us = i.end_us;
                    log.activity_end_us = i.activity_end_us;
                }
                IncidentEvent::Cue(cue) => self.cues.push(*cue),
                IncidentEvent::Motion(s) => self.motions.push(s.clone()),
                IncidentEvent::MotionDropped(id) => self.motions_dropped.push(*id),
                IncidentEvent::LeftObject(_) | IncidentEvent::Changed(_) => {}
            }
        }
    }

    /// Tracks started and not ended.
    pub(super) fn open_tracks(&self) -> usize {
        self.tracks.values().filter(|t| t.started > t.ended).count()
    }

    pub(super) fn ended_with(&self, reason: EndReason) -> usize {
        self.tracks
            .values()
            .filter(|t| t.reason == Some(reason))
            .count()
    }

    pub(super) fn open_incidents(&self) -> usize {
        self.incidents
            .values()
            .filter(|i| i.opened > i.closed)
            .count()
    }
}

/// Records lifecycle, incidents and cues per camera. With `slow` set it behaves as a slow image thread: it keeps
/// the preview and snapshot pictures it is given, at most 3 per camera (dropping the oldest preview, counted),
/// and lets one go per simulated `release_every_us`.
pub(super) struct TestSink {
    logs: Vec<Mutex<CamLog>>,
    slow: bool,
    release_every_us: Us,
    clock: Arc<ManualClock>,
    pub(super) dropped_writes: Vec<AtomicU64>,
    pub(super) calls: AtomicUsize,
    /// The next `picture` call blocks this long (real ms), holding the camera's lock as every sink call does.
    pub(super) block_next_ms: AtomicU64,
    /// A `picture` call is blocking.
    pub(super) blocking: AtomicBool,
}

impl TestSink {
    pub(super) fn log(&self, camera: usize) -> std::sync::MutexGuard<'_, CamLog> {
        self.logs[camera].lock().unwrap()
    }

    fn keep(&self, log: &mut CamLog, picture: &HeldPicture) {
        if !self.slow {
            return;
        }
        let now = self.clock.now();
        // A slow image thread: one picture done per release period.
        if let Some(&(since, _)) = log.held.front()
            && now - since >= self.release_every_us
        {
            log.held.pop_front();
        }
        if log.held.len() >= SINK_PICTURES {
            log.held.pop_front();
            log.previews_dropped += 1;
        }
        log.held.push_back((now, picture.clone()));
        log.held_max = log.held_max.max(log.held.len());
    }
}

impl Sink for TestSink {
    fn picture(&self, camera: CameraRef<'_>, out: PictureOut, picture: &HeldPicture) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let block = self.block_next_ms.swap(0, Ordering::AcqRel);
        if block > 0 {
            self.blocking.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(block));
            self.blocking.store(false, Ordering::Release);
        }
        let mut log = self.log(camera.index);
        log.pictures += 1;
        if let Some(t) = &out.ticket {
            log.tickets_seen.push(t.cause);
        }
        if !out.step.report.ops.is_empty() {
            log.last_track_ops_us = Some(out.step.report.sample_us);
        }
        log.step(&out.step);
        if out.step.snapshot.is_some() {
            log.snapshot_asks += 1;
        }
        if out.preview_due {
            log.previews_due += 1;
            self.keep(&mut log, picture);
        }
    }

    fn step(&self, camera: CameraRef<'_>, out: StepOut, picture: Option<&HeldPicture>) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let mut log = self.log(camera.index);
        log.steps += 1;
        log.step(&out);
        if out.snapshot.is_some() {
            log.snapshot_asks += 1;
            if let Some(p) = picture {
                self.keep(&mut log, p);
            }
        }
    }

    fn dropped_writes(&self, camera: CameraRef<'_>) -> u64 {
        self.dropped_writes[camera.index].load(Ordering::Relaxed)
    }
}

// --- Settings ---

pub(super) fn incident_settings(post_roll_us: Us) -> IncidentSettings {
    IncidentSettings {
        pre_roll_us: 5 * SEC,
        post_roll_us,
        max_len_us: 1_800 * SEC,
        motion_gap_us: 3 * SEC,
        motion_min_us: 2 * SEC,
        motion_max_us: 600 * SEC,
        activity_hold_us: 2 * SEC,
        motion_records: false,
        record_classes: sw_incident::RecordClasses::ANY,
    }
}

pub(super) fn camera_config(schedule: &str) -> CameraConfig {
    CameraConfig {
        camera_index: 0,
        cameras: 1,
        schedule: Schedule::named(schedule).unwrap(),
        aspect: 16.0 / 9.0,
        motion: MotionParams::default(),
        motion_mask: CellMask::empty(GRID_W, GRID_H),
        detection_masks: Vec::new(),
        zones: Vec::new(),
        tracker: TrackerSettings::default(),
        riders: RiderSettings::default(),
        report: ReportSettings::default(),
        incidents: incident_settings(10 * SEC),
        snapshot: SnapshotPolicy::default(),
        preview: Some(PreviewPolicy {
            quiet_us: SEC,
            busy_us: 200 * MS,
        }),
        left_zones: Vec::new(),
        tiles: 0,
        left_params: sw_motion::LeftObjectParams::default(),
        saved_left_states: Vec::new(),
    }
}

/// A person walking right across the picture for `len_us` from `start_us`, then gone; repeats every `period_us`.
pub(super) fn walker(t: Us, start_us: Us, len_us: Us, period_us: Us) -> Option<Rect> {
    let phase = (t - start_us).rem_euclid(period_us);
    if t < start_us || phase > len_us {
        return None;
    }
    let x = 0.1 + 0.7 * (phase as f32 / len_us as f32);
    Rect::new(x, 0.4, 0.08, 0.3).ok()
}

// --- The simulation ---

/// Spare sink logs for cameras a test adds.
const SPARE_SLOTS: usize = 4;

pub(super) use crate::outputs::tests::camera_id;

fn schedule_of(options: &SimOptions, i: usize) -> &'static str {
    options.schedules[i % options.schedules.len()]
}

/// A camera for the sim: its spec, bus and decoder control.
fn sim_camera(id: String, schedule: &str) -> (CameraSpec, PacketBus, Arc<DecoderControl>) {
    let bus = PacketBus::new(0);
    let ctl = Arc::new(DecoderControl::default());
    let decoder_ctl = Arc::clone(&ctl);
    let spec = CameraSpec {
        boxes: None,
        id,
        config: camera_config(schedule),
        enabled: true,
        bus: bus.clone(),
        decoder: Box::new(move |live: &LivePictures| {
            if decoder_ctl.factory_fails.load(Ordering::Acquire) {
                return Err(VisionError::Failed("sim: no decoder".to_string()));
            }
            decoder_ctl.made.fetch_add(1, Ordering::Relaxed);
            Ok(Box::new(SimDecoder {
                ctl: Arc::clone(&decoder_ctl),
                live: live.clone(),
            }) as Box<dyn Decoder>)
        }),
    };
    (spec, bus, ctl)
}

pub(super) struct SimOptions {
    pub(super) cameras: usize,
    pub(super) schedules: Vec<&'static str>,
    /// Each camera's native tiles, repeated over the cameras as `schedules` are.
    pub(super) tiles: Vec<u8>,
    pub(super) workers: usize,
    pub(super) cost_us: Us,
    pub(super) slow_sink: bool,
    /// The detector fails to load from the start.
    pub(super) load_fails: bool,
    /// Real outputs (store, mirror double, notices) beside the recording sink, with these bounds.
    pub(super) outputs: Option<crate::outputs::Limits>,
    /// The mirror double also publishes to a real control database.
    pub(super) control: bool,
    /// What the first camera says it sees, in place of the detector.
    pub(super) boxes: Option<Arc<CameraBoxes>>,
}

impl Default for SimOptions {
    fn default() -> Self {
        SimOptions {
            cameras: 10,
            schedules: vec!["steady-2"],
            tiles: vec![0],
            workers: 2,
            cost_us: 20 * MS,
            slow_sink: false,
            load_fails: false,
            outputs: None,
            control: false,
            boxes: None,
        }
    }
}

pub(super) struct Sim {
    _tokio: tokio::runtime::Runtime,
    pub(super) clock: Arc<ManualClock>,
    pub(super) buses: Vec<PacketBus>,
    pub(super) decoders: Vec<Arc<DecoderControl>>,
    pub(super) detector: Arc<DetectorControl>,
    pub(super) sink: Arc<TestSink>,
    pub(super) runtime: Option<Runtime>,
    /// The runtime's shared state, readable after shutdown.
    pub(super) shared: Arc<Shared>,
    published: Vec<u64>,
    sequence: Vec<u64>,
    /// Cameras whose threads the test stopped on purpose; `settle` does not wait for them.
    pub(super) hung: Vec<bool>,
    pub(super) ids: Vec<String>,
    /// A key every this many pictures of a camera (20 unless a test sets it).
    pub(super) key_every: u64,
    workers: usize,
    /// What the runtime's `unreadable_reads` reads.
    pub(super) unreadable: Arc<AtomicU64>,
    /// The real outputs, when the options asked for them.
    pub(super) out: Option<outputs::SimOutputs>,
    /// Cameras the test removed: no pictures are published for them.
    pub(super) removed: Vec<bool>,
}

impl Sim {
    pub(super) fn new(options: SimOptions) -> Sim {
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        let clock = ManualClock::new(T0);
        let detector = DetectorControl::new(Arc::clone(&clock), options.cost_us);
        detector
            .load_fails
            .store(options.load_fails, Ordering::Release);
        // Room for cameras a test adds.
        let slots = options.cameras + SPARE_SLOTS;
        let sink = Arc::new(TestSink {
            logs: (0..slots).map(|_| Mutex::new(CamLog::default())).collect(),
            slow: options.slow_sink,
            release_every_us: 3 * SEC,
            clock: Arc::clone(&clock),
            dropped_writes: (0..slots).map(|_| AtomicU64::new(0)).collect(),
            calls: AtomicUsize::new(0),
            block_next_ms: AtomicU64::new(0),
            blocking: AtomicBool::new(false),
        });
        let mut buses = Vec::new();
        let mut decoders = Vec::new();
        let mut specs = Vec::new();
        let mut ids = Vec::new();
        for i in 0..options.cameras {
            // The mirror takes only uuid camera ids, as the control database makes them; the runtime's own tests name
            // theirs.
            let id = if options.outputs.is_some() {
                camera_id(i)
            } else {
                format!("cam{i}")
            };
            let (mut spec, bus, ctl) = sim_camera(id.clone(), schedule_of(&options, i));
            spec.config.tiles = options.tiles[i % options.tiles.len()];
            spec.boxes = options.boxes.clone().filter(|_| i == 0);
            specs.push(spec);
            ids.push(id);
            buses.push(bus);
            decoders.push(ctl);
        }
        let clock_fn = Arc::clone(&clock);
        let unreadable = Arc::new(AtomicU64::new(0));
        let unreadable_fn = Arc::clone(&unreadable);
        let config = RuntimeConfig {
            workers: options.workers,
            clock: Arc::new(move || clock_fn.now()),
            detector: detector.factory(),
            unreadable_reads: Some(Arc::new(move || unreadable_fn.load(Ordering::Acquire))),
        };
        let out = options
            .outputs
            .map(|limits| outputs::SimOutputs::start(&clock, limits, options.control));
        let runtime_sink: Arc<dyn Sink> = match &out {
            Some(o) => Arc::new(outputs::Tee {
                test: Arc::clone(&sink),
                outputs: Arc::clone(&o.outputs),
            }),
            None => Arc::clone(&sink) as Arc<dyn Sink>,
        };
        let runtime = start(tokio.handle(), config, specs, runtime_sink).unwrap();
        Sim {
            _tokio: tokio,
            clock,
            buses,
            decoders,
            detector,
            sink,
            shared: Arc::clone(&runtime.shared),
            runtime: Some(runtime),
            published: vec![0; options.cameras],
            sequence: vec![0; options.cameras],
            hung: vec![false; options.cameras],
            ids,
            key_every: 20,
            workers: options.workers,
            unreadable,
            out,
            removed: vec![false; options.cameras],
        }
    }

    /// Adds a camera (steady-2) while the others run; returns its slot, which is also its index in the sim.
    pub(super) fn add_camera(&mut self, id: &str) -> usize {
        let (spec, bus, ctl) = sim_camera(id.to_string(), "steady-2");
        let handle = self._tokio.handle().clone();
        self.rt().add_camera(&handle, spec).unwrap();
        let slot = self.shared.camera_by_id(id).unwrap().index;
        assert_eq!(slot, self.buses.len(), "a new slot, never a reused one");
        assert!(slot < self.sink.logs.len(), "no spare log for slot {slot}");
        self.ids.push(id.to_string());
        self.buses.push(bus);
        self.decoders.push(ctl);
        self.published.push(0);
        self.sequence.push(0);
        self.hung.push(false);
        self.removed.push(false);
        slot
    }

    /// Removes the camera; returns how long the call took.
    pub(super) fn remove_camera(&mut self, camera: usize) -> Duration {
        let started = Instant::now();
        self.rt().remove_camera(&self.ids[camera]).unwrap();
        let took = started.elapsed();
        self.removed[camera] = true;
        took
    }

    pub(super) fn rt(&self) -> &Runtime {
        self.runtime.as_ref().unwrap()
    }

    pub(super) fn now(&self) -> Us {
        self.clock.now()
    }

    pub(super) fn counters(&self, camera: usize) -> CameraCounters {
        self.shared.cam(camera).snapshot()
    }

    pub(super) fn health(&self, camera: usize) -> CameraHealth {
        self.rt().health(&self.ids[camera]).unwrap()
    }

    pub(super) fn state(&self, camera: usize) -> AnalysisState {
        self.health(camera).state
    }

    /// Publishes one picture on the camera's bus at the clock's time; a key every 20 pictures.
    pub(super) fn frame(&mut self, camera: usize, object: Option<Rect>) {
        let seq = self.sequence[camera];
        self.sequence[camera] += 1;
        self.published[camera] += 1;
        self.buses[camera].publish(unit(
            self.now(),
            seq,
            seq.is_multiple_of(self.key_every),
            object,
        ));
    }

    /// Moves the clock to `t` and waits for the runtime to catch up.
    pub(super) fn set_time(&self, t: Us) {
        self.clock.set(t);
        self.settle();
    }

    /// Waits until the runtime has caught up with the clock: every camera thread not stopped on purpose has handled
    /// every item of its bus; every detector run due by the clock has returned; every job a worker took is in a run
    /// waiting for the clock; the detector is loaded (or failed); and no camera's job waits while a worker is free
    /// to take it. Then moving the clock is the only thing that can make anything happen.
    pub(super) fn settle(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let shared = &self.shared;
        loop {
            let now = self.now();
            let cameras = shared.live_cameras();
            let cameras_done = cameras.iter().all(|cam| {
                let c = &cam.counters;
                // `received` first: it is counted after the item was forwarded or skipped.
                self.hung[cam.index]
                    || (c.received.load(Ordering::Acquire) >= self.published[cam.index]
                        && c.handled.load(Ordering::Acquire) == c.forwarded.load(Ordering::Acquire))
            });
            let running = self.detector.running();
            // `finished` before `taken`: a job is counted finished only after it was taken, so this never goes
            // below the true number in flight.
            let finished = shared.finished.load(Ordering::Acquire);
            let in_flight = shared.queue.stats().taken.saturating_sub(finished);
            let failed = shared.det_failed.load(Ordering::Acquire);
            let loaded =
                failed || !shared.needs_detector() || shared.model_loaded.load(Ordering::Acquire);
            let job_waits = !failed
                && running < self.workers
                && cameras
                    .iter()
                    .any(|cam| cam.has_pending() && !cam.in_flight.load(Ordering::Acquire));
            if cameras_done
                && self.detector.due(now) == 0
                && in_flight == u64::try_from(running).unwrap()
                && loaded
                && !job_waits
            {
                self.wait_for_motion_encodes();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the runtime did not catch up with the clock"
            );
            std::thread::sleep(Duration::from_micros(50));
        }
    }

    /// Runs from the clock's time to `until`: a picture per camera every 50 ms (none for a camera whose `scene`
    /// gives `Err`), the clock moving in steps of `step_us`.
    pub(super) fn run(
        &mut self,
        until: Us,
        step_us: Us,
        scene: &dyn Fn(usize, Us) -> Result<Option<Rect>, ()>,
    ) {
        self.run_every(until, step_us, 50 * MS, scene);
    }

    /// As [`Sim::run`] with a picture every `frame_us`.
    pub(super) fn run_every(
        &mut self,
        until: Us,
        step_us: Us,
        frame_us: Us,
        scene: &dyn Fn(usize, Us) -> Result<Option<Rect>, ()>,
    ) {
        let mut t = self.now();
        while t < until {
            if (t - T0).rem_euclid(frame_us) == 0 {
                for camera in 0..self.buses.len() {
                    if self.removed[camera] {
                        continue;
                    }
                    if let Ok(object) = scene(camera, t) {
                        self.frame(camera, object);
                    }
                }
                // Pictures are handled at the time they carry.
                self.settle();
            }
            t += step_us;
            self.set_time(t);
        }
    }

    /// Waits (real time, up to 5 s) for `cond`.
    pub(super) fn wait_for(&self, what: &str, cond: impl Fn(&Sim) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// With real outputs, waits (up to 10 s of real time, then goes on) until every motion snapshot asked for has been
    /// encoded and taken by the writer. The image thread and the writer work in real time, and the writer publishes a
    /// motion incident without its snapshot once the clock is 2 s past the interval's close: a clock that runs on
    /// while a busy machine holds the image thread back would outrun them, and a test of what a snapshot did would
    /// then depend on the machine's load.
    fn wait_for_motion_encodes(&self) {
        let Some(out) = &self.out else { return };
        let inner = out.outputs.inner();
        let deadline = Instant::now() + Duration::from_secs(10);
        while inner.motion_jobs_in_flight() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Waits until camera `camera`'s thread is stopped inside a decode that `hang(true)` holds. A camera's state (such as
    /// `Behind`) follows the clock and the bus, so it can come before the thread has begun the decode: only this says the
    /// thread is in the call, so that a shutdown leaves it there.
    pub(super) fn wait_for_decode_parked(&self, camera: usize) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.decoders[camera].parked.load(Ordering::Acquire) == 0 {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for camera {camera}'s thread to stop in a decode"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Shuts the runtime down. Runs waiting for the clock are let go first: the clock stops at the call, and a real
    /// detector's run does not wait for it.
    pub(super) fn shutdown(&mut self) -> ShutdownReport {
        self.detector.release_all();
        self.runtime.take().unwrap().shutdown()
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        // Let anything a test left blocked return, so its threads end.
        self.detector.release_all();
        for d in &self.decoders {
            d.hang(false);
        }
    }
}

/// The decoder double's pool never ran out, and no camera held more decoded pictures at once than the runtime's
/// 3 plus what the sink held.
pub(super) fn assert_pictures_bounded(sim: &Sim) {
    for camera in (0..sim.ids.len()).filter(|&c| !sim.removed[c]) {
        let c = sim.counters(camera);
        let sink_max = sim.sink.log(camera).held_max;
        assert_eq!(sim.decoders[camera].pool_full.load(Ordering::Relaxed), 0);
        assert_eq!(c.skipped_pool, 0);
        assert!(sink_max <= SINK_PICTURES);
        assert!(
            c.pictures_held_max <= u64::try_from(RUNTIME_PICTURES + sink_max).unwrap(),
            "camera {camera}: {} held, sink {sink_max}",
            c.pictures_held_max
        );
    }
}

/// Every track the sink saw start ended exactly once, every incident opened closed exactly once, and the cues
/// alternate from a start.
pub(super) fn assert_lifecycle_complete(sim: &Sim) {
    for camera in 0..sim.ids.len() {
        let log = sim.sink.log(camera);
        for (id, t) in &log.tracks {
            assert_eq!(
                (t.started, t.ended),
                (1, 1),
                "camera {camera} track {id}: {t:?}"
            );
        }
        for (id, i) in &log.incidents {
            assert_eq!(
                (i.opened, i.closed),
                (1, 1),
                "camera {camera} incident {id}: {i:?}"
            );
        }
        for (n, cue) in log.cues.iter().enumerate() {
            let start = matches!(cue, RecordingCue::Start { .. });
            assert_eq!(start, n % 2 == 0, "camera {camera} cue {n}: {:?}", log.cues);
        }
        assert_eq!(log.cues.len() % 2, 0, "camera {camera}: {:?}", log.cues);
    }
}

/// Every ticket a camera's step issued was completed, discarded or merged into a newer one exactly once.
pub(super) fn assert_tickets_accounted(c: &CameraCounters) {
    assert_eq!(
        c.tickets_issued,
        c.tickets_completed + c.tickets_discarded + c.tickets_merged,
        "{c:?}"
    );
}
