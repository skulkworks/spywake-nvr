//! The replay's checks: a simulated hour analysed live (nothing dropped) and replayed with the same settings gives the
//! same rows; a replay with another schedule is a separate run the reader returns only when named; a detector slower
//! than real time still runs every ticket; a recording gap gives the live run's tracks; an interrupted or failed
//! replay ends its run and leaves what it wrote readable.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use sw_analysis_store::{
    AnalysisStore, IncidentQuery, IncidentRow, NewRun, RunId, RunKind, RunRow, SampleRow,
    StoreReader, TrackRow,
};
use sw_cadence::Schedule;
use sw_geom::{CellMask, Rect, Us};
use sw_incident::{IncidentSettings, PreviewPolicy, SnapshotPolicy};
use sw_ingest::PacketBus;
use sw_media::{AccessUnit, Codec, Parameters};
use sw_motion::{GRID_H, GRID_W, MotionParams};
use sw_track::report::ReportSettings;
use sw_track::rider::RiderSettings;
use sw_track::tracker::TrackerSettings;
use sw_vision::fake::{FakeDecoder, FakeDetector, FakeEncoder};
use sw_vision::{ClassMap, Decoder, RawDetection, VisionError};
use uuid::Uuid;

use super::*;
use crate::outputs::tests::{Names, T0, TempDir, open_store};
use crate::outputs::{Outputs, OutputsConfig};
use crate::runtime::{self, CameraSpec, LivePictures, LoadedDetector, RuntimeConfig, Sink};

pub(super) const SEC: Us = 1_000_000;
const MS: Us = 1_000;
/// Pictures every 200 ms (a 5 fps sub stream), a key every second.
const FRAME: Us = 200 * MS;
const CAMERA: &str = "00000000-0000-4000-8000-000000000001";
const WIDTH: u16 = 160;
const HEIGHT: u16 = 90;

// --- The scene: a person walking right for 10 s in every minute ---

fn walker(t: Us) -> Option<Rect> {
    let phase = (t - T0).rem_euclid(60 * SEC);
    if phase >= 10 * SEC {
        return None;
    }
    let x = 0.1 + 0.6 * (phase as f32 / (10 * SEC) as f32);
    Rect::new(x, 0.4, 0.08, 0.3).ok()
}

fn paint(t: Us, y: &mut [u8]) {
    y.fill(40);
    let Some(r) = walker(t) else { return };
    let (w, h) = (usize::from(WIDTH), usize::from(HEIGHT));
    let (x0, x1) = ((r.x * w as f32) as usize, ((r.x + r.w) * w as f32) as usize);
    let (y0, y1) = ((r.y * h as f32) as usize, ((r.y + r.h) * h as f32) as usize);
    for row in y0..y1.min(h) {
        y[row * w + x0..row * w + x1.min(w)].fill(220);
    }
}

pub(super) fn decoder() -> Box<dyn Decoder> {
    Box::new(FakeDecoder::new(WIDTH, HEIGHT, Box::new(paint)))
}

pub(super) type Script = Arc<dyn Fn(Us) -> Result<Vec<RawDetection>, VisionError> + Send + Sync>;

pub(super) fn seen(t: Us) -> Result<Vec<RawDetection>, VisionError> {
    Ok(walker(t)
        .map(|rect| RawDetection {
            rect,
            confidence: 0.8,
            label: 1,
        })
        .into_iter()
        .collect())
}

pub(super) fn factory(script: Script, delay: Duration) -> DetectorFactory {
    Arc::new(move || {
        let script = Arc::clone(&script);
        Ok(LoadedDetector {
            detector: Box::new(FakeDetector::new(Box::new(move |t| script(t))).with_delay(delay)),
            classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
        })
    })
}

pub(super) fn config(schedule: &str) -> CameraConfig {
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
        incidents: IncidentSettings {
            pre_roll_us: 5 * SEC,
            post_roll_us: 10 * SEC,
            max_len_us: 1_800 * SEC,
            motion_gap_us: 3 * SEC,
            motion_min_us: 2 * SEC,
            motion_max_us: 600 * SEC,
            activity_hold_us: 2 * SEC,
            motion_records: false,
            record_classes: sw_incident::RecordClasses::ANY,
        },
        snapshot: SnapshotPolicy::default(),
        preview: Some(PreviewPolicy::default()),
        left_zones: Vec::new(),
        tiles: 0,
        left_params: sw_motion::LeftObjectParams::default(),
        saved_left_states: Vec::new(),
    }
}

/// Footage times from `T0` for `len_us`, every 200 ms, leaving out `[gap.0, gap.1)` (offsets from `T0`).
pub(super) fn times(len_us: Us, gap: Option<(Us, Us)>) -> Vec<Us> {
    (0..len_us / FRAME)
        .map(|n| n * FRAME)
        .filter(|t| gap.is_none_or(|(a, b)| *t < a || *t >= b))
        .map(|t| T0 + t)
        .collect()
}

/// Access units at `times`: a key every second and at the first picture after a gap.
pub(super) fn units(times: &[Us]) -> Vec<AccessUnit> {
    let parameters = Arc::new(Parameters {
        codec: Codec::H264,
        sample_entry: Default::default(),
        width: WIDTH,
        height: HEIGHT,
    });
    let mut out = Vec::with_capacity(times.len());
    let mut previous: Option<Us> = None;
    for (n, &t) in times.iter().enumerate() {
        let after_gap = previous.is_some_and(|p| t - p > FRAME);
        out.push(AccessUnit {
            parameters: Arc::clone(&parameters),
            key: (t - T0) % SEC == 0 || after_gap || n == 0,
            wall_us: t,
            arrival_us: t,
            camera_tick: (t - T0) * 9 / 100,
            sequence: n as u64 + 1,
            nominal_ticks: 18_000,
            data: vec![0u8; 4].into(),
        });
        previous = Some(t);
    }
    out
}

/// The units as replay footage, with a `Gap` where the recording stopped.
pub(super) fn footage(units: &[AccessUnit]) -> Box<dyn Footage> {
    let mut items = VecDeque::new();
    let mut previous: Option<Us> = None;
    for u in units {
        if let Some(p) = previous
            && u.wall_us - p > FRAME
        {
            items.push_back(FootageItem::Gap {
                start_us: p + FRAME,
                end_us: u.wall_us,
            });
        }
        items.push_back(FootageItem::Unit(u.clone()));
        previous = Some(u.wall_us);
    }
    Box::new(items)
}

fn clock_of(now: &Arc<AtomicI64>) -> Clock {
    let now = Arc::clone(now);
    Arc::new(move || now.load(Ordering::Acquire))
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "waiting for {what}"
        );
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// Everything the writer was given is applied (a store task runs after every write queued before it).
fn flush(outputs: &Outputs) {
    let (tx, rx) = mpsc::channel();
    outputs.run_on_writer(Box::new(move |_| {
        let _ = tx.send(());
    }));
    rx.recv_timeout(Duration::from_secs(60)).unwrap();
}

// --- The live run, with nothing dropped ---

/// Analyses `units` with the live runtime and its outputs into the store's live run, dropping nothing: the clock
/// moves to each unit's time before it is published, and the next unit waits until the camera thread has analysed
/// this one and its ticket has run, so no ticket is ever older than the clock allows (1 s) or replaced in the queue,
/// and the camera thread's channel never holds more than one unit. Across a recording gap the clock steps through
/// the stall ticks the live watchdog makes (2 s after the last picture, then every 250 ms). Ends with the runtime's
/// shutdown, which ends the tracks with `server_restart` at the last picture.
fn live(dir: &Path, units: &[AccessUnit], schedule: &str) -> RunRow {
    live_with(dir, units, config(schedule), decoder)
}

/// [`live`] with the camera's decoder made by `decoder`, whose refusals are waited for as its pictures are.
fn live_with(
    dir: &Path,
    units: &[AccessUnit],
    config: CameraConfig,
    decoder: fn() -> Box<dyn Decoder>,
) -> RunRow {
    let (store, run) = open_store(dir);
    let now = Arc::new(AtomicI64::new(units[0].wall_us));
    let clock = clock_of(&now);
    let outputs = Arc::new(
        Outputs::start(OutputsConfig {
            store: Box::new(store),
            run: run.clone(),
            mirror: None,
            encoder: Box::new(FakeEncoder),
            notices: None,
            names: Arc::new(Names),
            clock: Arc::clone(&clock),
        })
        .unwrap(),
    );
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let bus = PacketBus::new(0);
    let spec = CameraSpec {
        boxes: None,
        id: CAMERA.to_string(),
        config,
        enabled: true,
        bus: bus.clone(),
        decoder: Box::new(move |_: &LivePictures| Ok(decoder())),
    };
    let rt = runtime::start(
        tokio.handle(),
        RuntimeConfig {
            workers: 2,
            clock,
            detector: factory(Arc::new(seen), Duration::ZERO),
            unreadable_reads: None,
        },
        vec![spec],
        Arc::clone(&outputs) as Arc<dyn Sink>,
    )
    .unwrap();
    let counters = || rt.counters(CAMERA).unwrap();
    let mut previous: Option<Us> = None;
    for (n, unit) in units.iter().enumerate() {
        if let Some(p) = previous
            && unit.wall_us - p >= 2 * SEC
        {
            let mut tick = p + 2 * SEC;
            while tick < unit.wall_us {
                let before = counters().stall_ticks;
                now.store(tick, Ordering::Release);
                wait("a stall tick", || counters().stall_ticks > before);
                tick += 250 * MS;
            }
        }
        now.store(unit.wall_us, Ordering::Release);
        bus.publish(unit.clone());
        let pictures = n as u64 + 1;
        wait("the picture and its run", || {
            let c = counters();
            c.pictures + c.decode_errors + c.waiting_key == pictures
                && c.tickets_issued == c.tickets_completed + c.tickets_discarded
        });
        previous = Some(unit.wall_us);
    }
    let c = counters();
    assert_eq!(c.tickets_discarded, 0, "{c:?}");
    assert_eq!(c.skipped_pictures(), 0, "{c:?}");
    flush(&outputs);
    rt.shutdown();
    flush(&outputs);
    assert_eq!(outputs.stats().dropped_writes, 0);
    outputs.shutdown();
    run
}

// --- The replay ---

fn replay_run(
    dir: &Path,
    cameras: Vec<ReplayCamera>,
    start_us: Us,
    end_us: Us,
    detector: DetectorFactory,
    stop: Arc<AtomicBool>,
) -> ReplayReport {
    replay_with(
        dir,
        cameras,
        (start_us, end_us),
        detector,
        stop,
        2,
        runtime::system_clock(),
    )
}

fn replay_with(
    dir: &Path,
    cameras: Vec<ReplayCamera>,
    (start_us, end_us): (Us, Us),
    detector: DetectorFactory,
    stop: Arc<AtomicBool>,
    workers: usize,
    clock: Clock,
) -> ReplayReport {
    let store = AnalysisStore::open(&dir.join("analysis.db"), &dir.join("images")).unwrap();
    replay(
        ReplayConfig {
            start_us,
            end_us,
            workers,
            source: None,
            schedule: None,
            skipped: Vec::new(),
            detector,
            run: NewRun {
                kind: RunKind::Live,
                model: "fake@0".to_string(),
                model_sha256: "0".repeat(64),
                compute: "gpu".to_string(),
                label: Some("test".to_string()),
                started_us: T0,
            },
            stop,
            clock,
        },
        store,
        cameras,
    )
    .unwrap()
}

fn camera(id: &str, units: &[AccessUnit], schedule: &str) -> ReplayCamera {
    ReplayCamera {
        id: id.to_string(),
        config: config(schedule),
        settings: format!("{{\"schedule\":\"{schedule}\"}}"),
        source: Some("sub".to_string()),
        footage: footage(units),
        decoder: decoder(),
    }
}

fn reader(dir: &Path) -> StoreReader {
    AnalysisStore::open(&dir.join("analysis.db"), &dir.join("images"))
        .unwrap()
        .reader()
        .unwrap()
}

/// The run's tracks with their samples and zones, in start order, ids and run cleared.
type Tracks = Vec<(TrackRow, Vec<(String, Us)>, Vec<SampleRow>)>;

fn tracks(dir: &Path, run: RunId) -> (Tracks, Vec<Uuid>) {
    let db = rusqlite::Connection::open(dir.join("analysis.db")).unwrap();
    let ids: Vec<Vec<u8>> = db
        .prepare("SELECT uuid FROM tracks WHERE run = ?1 ORDER BY camera, start_us, id")
        .unwrap()
        .query_map([run.0], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let reader = reader(dir);
    let mut out = Vec::new();
    let mut uuids = Vec::new();
    for id in ids {
        let uuid = Uuid::from_slice(&id).unwrap();
        let (record, samples) = reader
            .track_with_samples(uuid, Us::MIN, usize::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(record.row.run, run);
        let mut row = record.row;
        row.uuid = Uuid::nil();
        row.run = RunId(0);
        out.push((row, record.zones, samples));
        uuids.push(uuid);
    }
    (out, uuids)
}

/// The run's incidents (`None`: the live runs), per camera and oldest first, with ids, run and snapshot cleared and tracks given as
/// their place in the run's start order.
fn incidents(
    dir: &Path,
    run: Option<RunId>,
    track_order: &[Uuid],
) -> Vec<(IncidentRow, Vec<usize>)> {
    let reader = reader(dir);
    let (page, _) = reader
        .incidents(&IncidentQuery {
            ascending: true,
            run,
            ..IncidentQuery::default()
        })
        .unwrap();
    let mut out = page
        .into_iter()
        .map(|i| {
            let mut row = i.row;
            let places = row
                .tracks
                .iter()
                .map(|t| track_order.iter().position(|o| o == t).unwrap())
                .collect();
            row.uuid = Uuid::nil();
            row.run = RunId(0);
            row.snapshot = None;
            row.tracks.clear();
            (row, places)
        })
        .collect::<Vec<_>>();
    // Per camera, oldest first: cameras with the same footage tie on time.
    out.sort_by(|(a, _), (b, _)| (&a.camera, a.start_us).cmp(&(&b.camera, b.start_us)));
    out
}

/// The second run's rows equal the first's (the live run's when it is live), field for field apart from ids, run and
/// snapshot.
fn assert_same_rows(dir: &Path, live: &RunRow, replay: &RunRow) {
    let (live_tracks, live_order) = tracks(dir, live.id);
    let (replay_tracks, replay_order) = tracks(dir, replay.id);
    assert!(!live_tracks.is_empty());
    assert_eq!(live_tracks.len(), replay_tracks.len());
    for (n, (l, r)) in live_tracks.iter().zip(&replay_tracks).enumerate() {
        assert_eq!(l, r, "track {n}");
    }
    let first = (live.run.kind != RunKind::Live).then_some(live.id);
    let live_incidents = incidents(dir, first, &live_order);
    let replay_incidents = incidents(dir, Some(replay.id), &replay_order);
    assert!(!live_incidents.is_empty());
    assert_eq!(live_incidents, replay_incidents);
}

#[test]
fn a_replay_of_a_simulated_hour_with_the_live_settings_gives_the_live_rows() {
    let dir = TempDir::new("replay-hour");
    let units = units(&times(3_600 * SEC, None));
    let live_run = live(dir.path(), &units, "steady-2");
    let end = units.last().unwrap().wall_us + FRAME;
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        T0,
        end,
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(report.outcome, Outcome::Completed);
    assert!(report.run_ended);
    assert_eq!(report.dropped_writes, 0);
    assert_eq!(report.run.run.kind, RunKind::Replay);
    let cam = &report.cameras[0];
    assert_eq!(cam.pictures, units.len() as u64);
    assert_eq!(cam.runs, cam.tickets);
    assert_eq!(cam.tracks, 60);
    assert_same_rows(dir.path(), &live_run, &report.run);

    // The comparison: the same counts on both sides, every incident overlapping.
    let comparison = compare::compare(&reader(dir.path()), &report).unwrap();
    let c = &comparison.cameras[0];
    assert_eq!(c.replay_tracks, c.live_tracks);
    assert!((c.hours - 1.0).abs() < 0.001, "{}", c.hours);
    let object = c.incidents.iter().find(|k| k.kind == "object").unwrap();
    assert_eq!(object.replay, 60);
    assert_eq!(
        (
            object.live,
            object.replay_overlapping,
            object.live_overlapping
        ),
        (60, 60, 60)
    );
    assert_eq!(comparison.total.runs, cam.runs);
}

#[test]
fn a_replay_with_another_schedule_is_a_separate_run_returned_only_when_named() {
    let dir = TempDir::new("replay-separate");
    let units = units(&times(180 * SEC, None));
    let live_run = live(dir.path(), &units, "steady-2");
    let (live_tracks, live_order) = tracks(dir.path(), live_run.id);
    let live_incidents = incidents(dir.path(), None, &live_order);
    // The live run kept a record of where the walker moved, a replay of the same hours adds nothing to it.
    let record = || -> Vec<(i64, Vec<u8>)> {
        let db = rusqlite::Connection::open(dir.path().join("analysis.db")).unwrap();
        let mut stmt = db
            .prepare("SELECT minute_us, seconds FROM movement ORDER BY minute_us")
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    };
    let live_record = record();
    assert!(live_record.len() >= 3);
    let live_camera_tracks = reader(dir.path())
        .camera_tracks(CAMERA, T0, T0 + 180 * SEC, true)
        .unwrap();

    let end = units.last().unwrap().wall_us + FRAME;
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "always-10")],
        T0,
        end,
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!(report.run.run.kind, RunKind::Replay);
    assert_ne!(report.run.id, live_run.id);
    assert_eq!(record(), live_record);

    // Unnamed, the reader answers with the live run alone, unchanged.
    assert_eq!(incidents(dir.path(), None, &live_order), live_incidents);
    let reader = reader(dir.path());
    assert_eq!(
        reader
            .camera_tracks(CAMERA, T0, T0 + 180 * SEC, true)
            .unwrap(),
        live_camera_tracks
    );
    assert_eq!(tracks(dir.path(), live_run.id).0, live_tracks);

    // Named, the replay's rows, all of its run.
    let (page, _) = reader
        .incidents(&IncidentQuery {
            run: Some(report.run.id),
            ..IncidentQuery::default()
        })
        .unwrap();
    assert!(!page.is_empty());
    assert!(page.iter().all(|i| i.row.run == report.run.id));
    let (replay_tracks, replay_order) = tracks(dir.path(), report.run.id);
    assert!(!replay_tracks.is_empty());
    let one = reader.track(replay_order[0]).unwrap().unwrap();
    assert_eq!(
        (one.row.run, one.run_uuid),
        (report.run.id, report.run.uuid)
    );
    // At 10 Hz the replay ran more often than the live run's steady-2.
    assert!(report.cameras[0].runs > 180 * 2);

    // The run and its settings are recorded.
    let db = rusqlite::Connection::open(dir.path().join("analysis.db")).unwrap();
    let (kind, label, ended): (String, Option<String>, Option<i64>) = db
        .query_row(
            "SELECT kind, label, ended_us FROM runs WHERE id = ?1",
            [report.run.id.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((kind.as_str(), label.as_deref()), ("replay", Some("test")));
    assert!(ended.is_some());
    let settings: String = db
        .query_row(
            "SELECT settings FROM camera_settings WHERE run = ?1 AND camera = ?2",
            rusqlite::params![report.run.id.0, CAMERA],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(settings, "{\"schedule\":\"always-10\"}");
}

#[test]
fn a_detector_slower_than_real_time_runs_every_ticket() {
    let dir = TempDir::new("replay-slow");
    let all = units(&times(6 * SEC, None));
    let second = "00000000-0000-4000-8000-000000000002";
    let cameras = || {
        vec![
            camera(CAMERA, &all, "always-10"),
            camera(second, &all, "always-10"),
        ]
    };
    // Two cameras, one ticket per picture (always-10 at 5 fps): an instant detector on one worker, then each run
    // taking 300 ms against 200 ms between pictures on four.
    let instant = replay_with(
        dir.path(),
        cameras(),
        (T0, T0 + 6 * SEC),
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
        1,
        runtime::system_clock(),
    );
    let slow = replay_with(
        dir.path(),
        cameras(),
        (T0, T0 + 6 * SEC),
        factory(Arc::new(seen), Duration::from_millis(300)),
        Arc::new(AtomicBool::new(false)),
        4,
        runtime::system_clock(),
    );
    assert_eq!(slow.outcome, Outcome::Completed);
    for (cam, fast) in slow.cameras.iter().zip(&instant.cameras) {
        assert_eq!(cam.pictures, all.len() as u64);
        assert_eq!(cam.tickets, all.len() as u64);
        assert_eq!(cam.runs, cam.tickets);
        assert_eq!(cam.runs, fast.runs);
        assert_eq!(cam.tracks, fast.tracks);
    }
    // The same rows, field for field, whatever the detector's speed and the number of workers.
    assert_same_rows(dir.path(), &instant.run, &slow.run);
}

#[test]
fn a_recording_gap_gives_the_live_tracks() {
    let dir = TempDir::new("replay-gap");
    // The walker is in the picture from 0 to 10 s; the recording stops from 4.0 s to 7.2 s.
    let units = units(&times(30 * SEC, Some((4 * SEC, 7_200 * MS))));
    let live_run = live(dir.path(), &units, "steady-2");
    let end = units.last().unwrap().wall_us + FRAME;
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        T0,
        end,
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(report.cameras[0].gaps, 1);
    // Ticks at 5.8, 6.05, 6.3, 6.55, 6.8 and 7.05 s.
    assert_eq!(report.cameras[0].stall_ticks, 6);
    assert_same_rows(dir.path(), &live_run, &report.run);
    let (tracks, _) = tracks(dir.path(), report.run.id);
    assert_eq!(tracks[0].0.end_reason.as_deref(), Some("stalled"));
    assert_eq!(tracks[0].0.end_us, Some(T0 + 3_800 * MS));
    assert!(tracks.len() >= 2);
}

/// Refuses the units at these times (offsets from `T0`), as VideoToolbox refuses a damaged picture.
const REFUSED: [Us; 2] = [3_200 * MS, 6_200 * MS];

struct RefusingDecoder(Box<dyn Decoder>, &'static [Us]);

impl Decoder for RefusingDecoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<sw_vision::Picture>, VisionError> {
        if self.1.contains(&(unit.wall_us - T0)) {
            return Err(VisionError::Failed("damaged".into()));
        }
        self.0.decode(unit)
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

fn refusing() -> Box<dyn Decoder> {
    Box::new(RefusingDecoder(decoder(), &REFUSED))
}

/// Refuses the first unit after a camera's silence that ends at 6 s.
fn refusing_after_a_silence() -> Box<dyn Decoder> {
    Box::new(RefusingDecoder(decoder(), &[6 * SEC]))
}

/// `len_us` of units with a key every `every_us`.
fn units_keyed(len_us: Us, every_us: Us) -> Vec<AccessUnit> {
    let mut units = units(&times(len_us, None));
    for u in &mut units {
        u.key = (u.wall_us - T0) % every_us == 0;
    }
    units
}

#[test]
fn pictures_lost_to_the_decoder_keep_the_tracks_live_and_in_a_replay() {
    let dir = TempDir::new("replay-decode-loss");
    // The walker is in the picture from 0 to 10 s, with keys every 3 s: the units refused after the keys at 3 and 6 s
    // leave no picture from there to 6 and 9 s.
    let units = units_keyed(30 * SEC, 3 * SEC);
    let live_run = live_with(dir.path(), &units, config("steady-2"), refusing);
    let end = units.last().unwrap().wall_us + FRAME;
    let mut cam = camera(CAMERA, &units, "steady-2");
    cam.decoder = refusing();
    let report = replay_run(
        dir.path(),
        vec![cam],
        T0,
        end,
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    let c = &report.cameras[0];
    assert_eq!((c.decode_errors, c.gaps, c.stall_ticks), (2, 0, 0));
    assert_same_rows(dir.path(), &live_run, &report.run);
    let (tracks, _) = tracks(dir.path(), report.run.id);
    for (track, _, _) in &tracks {
        let reason = track.end_reason.as_deref();
        assert!(
            !matches!(reason, Some("stalled" | "source_reset")),
            "{track:?}"
        );
    }
}

#[test]
fn a_replay_stalls_past_the_limit_and_where_the_source_broke() {
    let stalls = |label: &str, every_us: Us, reset_at: Option<Us>| {
        let dir = TempDir::new(label);
        let mut items: VecDeque<FootageItem> = VecDeque::new();
        for u in units_keyed(20 * SEC, every_us) {
            if reset_at == Some(u.wall_us - T0) {
                items.push_back(FootageItem::Reset);
            }
            items.push_back(FootageItem::Unit(u));
        }
        let mut cam = camera(CAMERA, &[], "steady-2");
        cam.footage = Box::new(items);
        cam.decoder = refusing();
        let report = replay_run(
            dir.path(),
            vec![cam],
            T0,
            T0 + 20 * SEC,
            factory(Arc::new(seen), Duration::ZERO),
            Arc::new(AtomicBool::new(false)),
        );
        let (tracks, _) = tracks(dir.path(), report.run.id);
        let stalled = tracks
            .iter()
            .filter(|(t, _, _)| t.end_reason.as_deref() == Some("stalled"))
            .count();
        (report.cameras[0].stall_ticks, stalled)
    };
    // The last picture is at 3.0 s. With the next key at 13 s the gap is the longest carried; at 15 s there are ticks
    // from 13.25 s, the first over 10 s, to 14.75 s.
    assert_eq!(stalls("replay-loss-limit", 13 * SEC, None), (0, 0));
    assert_eq!(stalls("replay-loss-long", 15 * SEC, None), (7, 1));
    // The source broke at 4 s, while the decoder waited for the key at 6 s: ticks from 5.0 s (2 s after the picture
    // at 3.0 s) to 5.75 s. The loss from 6.0 s to 9 s after it is carried.
    assert_eq!(stalls("replay-loss-break", 3 * SEC, Some(4 * SEC)), (4, 1));
}

/// Replays `items` with `decoder` over 20 s and returns the stall ticks and the tracks that ended `stalled`.
fn stalls_of(label: &str, items: Vec<FootageItem>, decoder: Box<dyn Decoder>) -> (u64, usize) {
    let dir = TempDir::new(label);
    let mut cam = camera(CAMERA, &[], "steady-2");
    cam.footage = Box::new(VecDeque::from(items));
    cam.decoder = decoder;
    let report = replay_run(
        dir.path(),
        vec![cam],
        T0,
        T0 + 20 * SEC,
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    let (tracks, _) = tracks(dir.path(), report.run.id);
    let stalled = tracks
        .iter()
        .filter(|(t, _, _)| t.end_reason.as_deref() == Some("stalled"))
        .count();
    (report.cameras[0].stall_ticks, stalled)
}

/// The camera sends nothing from 3.0 s to 6.0 s, too short for the recording to mark a gap, and the decoder refuses
/// the first unit after it: the silence stalled the camera before the refusal, live and in a replay.
#[test]
fn a_silence_before_a_refused_unit_stalls_live_and_in_a_replay() {
    let dir = TempDir::new("replay-silence");
    let units = units(&times(20 * SEC, Some((3_200 * MS, 6 * SEC))));
    let live_run = live_with(
        dir.path(),
        &units,
        config("steady-2"),
        refusing_after_a_silence,
    );
    let end = units.last().unwrap().wall_us + FRAME;
    let mut cam = camera(CAMERA, &[], "steady-2");
    cam.footage = Box::new(
        units
            .iter()
            .cloned()
            .map(FootageItem::Unit)
            .collect::<VecDeque<_>>(),
    );
    cam.decoder = refusing_after_a_silence();
    let report = replay_run(
        dir.path(),
        vec![cam],
        T0,
        end,
        factory(Arc::new(seen), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    let c = &report.cameras[0];
    // Ticks from 5.0 s, 2 s after the last picture, to 6.75 s, before the picture at the key at 7.0 s.
    assert_eq!((c.decode_errors, c.gaps, c.stall_ticks), (1, 0, 8));
    assert_same_rows(dir.path(), &live_run, &report.run);
    let (tracks, _) = tracks(dir.path(), report.run.id);
    assert_eq!(tracks[0].0.end_reason.as_deref(), Some("stalled"));
}

/// A unit refused at 3.2 s, units the decoder waits through for a key until 6.0 s, and then a reset, or a recording
/// gap from then: the ticks before the break are those of a loss (none), and only those after it stall.
#[test]
fn a_break_long_after_a_refused_unit_does_not_stall_the_time_before_it() {
    let units = units_keyed(20 * SEC, 8 * SEC);
    let items = |marks: [FootageItem; 1]| {
        let before = units.iter().filter(|u| u.wall_us < T0 + 6 * SEC);
        let after = units.iter().filter(|u| u.wall_us >= T0 + 6 * SEC);
        before
            .cloned()
            .map(FootageItem::Unit)
            .chain(marks)
            .chain(after.cloned().map(FootageItem::Unit))
            .collect::<Vec<_>>()
    };
    // Ticks from 6.0 s to 7.75 s, before the picture at the key at 8.0 s.
    let reset = stalls_of("replay-late-reset", items([FootageItem::Reset]), refusing());
    assert_eq!(reset, (8, 1));
    let gap = FootageItem::Gap {
        start_us: T0 + 6 * SEC,
        end_us: T0 + 8 * SEC,
    };
    assert_eq!(
        stalls_of("replay-late-gap", items([gap]), refusing()),
        (8, 1)
    );
}

/// A unit refused at 3.2 s and then nothing from the camera until a reset at 6.0 s: the silence is not a loss, so it
/// stalls from 2 s after the last unit, before the reset, as live.
#[test]
fn a_silence_right_after_a_refused_unit_stalls_before_the_break() {
    let units = units_keyed(20 * SEC, 8 * SEC);
    let before = units.iter().filter(|u| u.wall_us <= T0 + 3_200 * MS);
    let after = units.iter().filter(|u| u.wall_us >= T0 + 6 * SEC);
    let items = before
        .cloned()
        .map(FootageItem::Unit)
        .chain([FootageItem::Reset])
        .chain(after.cloned().map(FootageItem::Unit))
        .collect::<Vec<_>>();
    let (ticks, _) = stalls_of("replay-silent-refusal", items, refusing());
    assert!(ticks > 8, "{ticks} ticks: none before the reset");
}

/// Stops the replay once the detector sees a picture at or after `at`; the run ends with what was written.
#[test]
fn an_interrupted_replay_ends_its_run_and_leaves_what_it_wrote() {
    let dir = TempDir::new("replay-stop");
    let units = units(&times(180 * SEC, None));
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let script: Script = Arc::new(move |t| {
        if t >= T0 + 65 * SEC {
            flag.store(true, Ordering::Release);
        }
        seen(t)
    });
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        T0,
        T0 + 180 * SEC,
        factory(script, Duration::ZERO),
        stop,
    );
    assert_eq!(report.outcome, Outcome::Interrupted);
    assert!(report.run_ended);
    assert!(report.cameras[0].last_us.unwrap() < T0 + 70 * SEC);
    assert_written_and_ended(dir.path(), &report, "server_restart");
}

#[test]
fn a_replay_whose_detector_fails_ends_its_run_and_leaves_what_it_wrote() {
    let dir = TempDir::new("replay-fail");
    let units = units(&times(180 * SEC, None));
    let script: Script = Arc::new(|t| {
        if t >= T0 + 65 * SEC {
            return Err(VisionError::Failed("injected".to_string()));
        }
        seen(t)
    });
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        T0,
        T0 + 180 * SEC,
        factory(script, Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    assert!(
        matches!(&report.outcome, Outcome::Failed(why) if why.contains("injected")),
        "{:?}",
        report.outcome
    );
    assert!(report.run_ended);
    assert_eq!(report.cameras[0].runs + 1, report.cameras[0].tickets);
    assert_written_and_ended(dir.path(), &report, "analysis_failed");
}

/// The run has ended, its first minute's incident and track are stored and ended, and the track in progress when it
/// stopped ended with `reason`.
fn assert_written_and_ended(dir: &Path, report: &ReplayReport, reason: &str) {
    let db = rusqlite::Connection::open(dir.join("analysis.db")).unwrap();
    let ended: Option<i64> = db
        .query_row(
            "SELECT ended_us FROM runs WHERE id = ?1",
            [report.run.id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert!(ended.is_some());
    let (tracks, _) = tracks(dir, report.run.id);
    assert_eq!(tracks.len(), 2);
    assert!(tracks.iter().all(|t| t.0.end_us.is_some()));
    assert_eq!(tracks[1].0.end_reason.as_deref(), Some(reason));
    let open: i64 = db
        .query_row(
            "SELECT count(*) FROM incidents WHERE run = ?1 AND end_us IS NULL",
            [report.run.id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, 0);
    let (page, _) = reader(dir)
        .incidents(&IncidentQuery {
            run: Some(report.run.id),
            kinds: vec!["object".to_string()],
            ..IncidentQuery::default()
        })
        .unwrap();
    assert_eq!(page.len(), 2);
}

/// The live server's open preview pack: its row and its file's bytes.
fn live_pack(dir: &Path) -> (i64, i64, Vec<u8>) {
    let db = rusqlite::Connection::open(dir.join("analysis.db")).unwrap();
    let rows: Vec<(String, i64, i64)> = db
        .prepare("SELECT path, sealed, bytes FROM packs")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (path, sealed, bytes) = rows.into_iter().next().unwrap();
    (
        sealed,
        bytes,
        std::fs::read(dir.join("images").join(path)).unwrap(),
    )
}

/// The live writer's preview pack stays open and unchanged however long the replay runs: the replay never seals,
/// appends to or opens an image pack.
#[test]
fn a_replay_never_seals_or_appends_to_the_live_image_packs() {
    let dir = TempDir::new("replay-packs");
    let mut store =
        AnalysisStore::open(&dir.path().join("analysis.db"), &dir.path().join("images")).unwrap();
    let image = sw_analysis_store::Image {
        width: 320,
        height: 180,
        bytes: vec![1; 16],
    };
    store
        .append_preview("cam", T0, image, "image/webp")
        .unwrap();
    drop(store);
    let before = live_pack(dir.path());
    assert_eq!(before.0, 0);

    // The clock starts two hours after the pack's hour and jumps 120 s at every detector run, so the writer's
    // 60 s sealing turn comes many times during the replay.
    let now = Arc::new(AtomicI64::new(T0 + 7_200 * SEC));
    let bump = Arc::clone(&now);
    let script: Script = Arc::new(move |t| {
        bump.fetch_add(120 * SEC, Ordering::AcqRel);
        seen(t)
    });
    let units = units(&times(60 * SEC, None));
    let report = replay_with(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        (T0, T0 + 60 * SEC),
        factory(script, Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
        2,
        clock_of(&now),
    );
    assert_eq!(report.outcome, Outcome::Completed);
    assert!(now.load(Ordering::Acquire) > T0 + 7_200 * SEC + 600 * SEC);
    assert_eq!(live_pack(dir.path()), before);
}

/// Motion with nothing detected makes motion incidents, and the report counts them as the store holds them.
#[test]
fn the_report_counts_motion_incidents() {
    let dir = TempDir::new("replay-motion");
    let units = units(&times(30 * SEC, None));
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        T0,
        T0 + 30 * SEC,
        factory(Arc::new(|_| Ok(Vec::new())), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    let comparison = compare::compare(&reader(dir.path()), &report).unwrap();
    let motion = comparison.cameras[0]
        .incidents
        .iter()
        .find(|k| k.kind == "motion")
        .unwrap();
    assert!(motion.replay >= 1);
    assert_eq!(
        report.cameras[0].incidents.get("motion"),
        Some(&motion.replay)
    );
}

/// With the clutter filter on, the report gives the plain motion incidents' starts with the filter at the
/// camera's level and, counted beside, with it off. Foliage swaying all along is one long interval with the filter
/// off; with it on, each walk (one a minute) is its own incident and the foliage makes at most one while it is learned.
#[test]
fn the_report_counts_plain_motion_with_the_filter_on_and_off() {
    let dir = TempDir::new("replay-clutter");
    let units = units(&times(180 * SEC, None));
    let w = usize::from(WIDTH);
    let scene = move |t: Us, y: &mut [u8]| {
        paint(t, y);
        // Foliage: 2×2-pixel leaves over the top right, each flipping 40 codes with its own period.
        let mut seed = 5_u32;
        for row in (4..26).step_by(2) {
            for col in (80..150).step_by(2) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let period = 400 * MS + Us::from(seed >> 8) % (1_000 * MS);
                let level = if (t - T0) % period < period / 2 {
                    80
                } else {
                    0
                };
                for r in row..row + 2 {
                    y[r * w + col..r * w + col + 2].fill(level);
                }
            }
        }
    };
    let mut cam = camera(CAMERA, &units, "steady-2");
    cam.config.motion.clutter = sw_motion::Clutter::Normal;
    cam.decoder = Box::new(FakeDecoder::new(WIDTH, HEIGHT, Box::new(scene)));
    let report = replay_run(
        dir.path(),
        vec![cam],
        T0,
        T0 + 180 * SEC,
        factory(Arc::new(|_| Ok(Vec::new())), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    let c = &report.cameras[0];
    assert_eq!(c.clutter, sw_motion::Clutter::Normal);
    assert_eq!(c.unfiltered_motion_starts.len(), 1, "{c:?}");
    assert_eq!(
        c.incidents.get("motion").copied(),
        Some(c.motion_starts.len() as u64)
    );
    let walks: Vec<Us> = c
        .motion_starts
        .iter()
        .map(|&t| t - T0)
        .filter(|&t| t >= 20 * SEC)
        .collect();
    assert_eq!(walks.len(), 2, "{:?}", c.motion_starts);
    for (n, start) in walks.iter().enumerate() {
        let walk = (n as Us + 1) * 60 * SEC;
        assert!((walk..=walk + SEC).contains(start), "{walks:?}");
    }
    assert!(c.motion_starts.len() <= 4, "{:?}", c.motion_starts);

    // With the filter off the two lists are the same.
    let dir = TempDir::new("replay-clutter-off");
    let report = replay_run(
        dir.path(),
        vec![camera(CAMERA, &units, "steady-2")],
        T0,
        T0 + 180 * SEC,
        factory(Arc::new(|_| Ok(Vec::new())), Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
    );
    let c = &report.cameras[0];
    assert_eq!(c.clutter, sw_motion::Clutter::Off);
    assert!(!c.motion_starts.is_empty());
    assert_eq!(c.motion_starts, c.unfiltered_motion_starts);
}

/// A detector that panics takes its worker with it; when the last worker has gone, every queued run fails, so no
/// camera waits forever and the replay fails with its run ended.
#[test]
fn a_panicking_detector_fails_the_replay_instead_of_hanging_it() {
    let dir = TempDir::new("replay-panic");
    let units = units(&times(10 * SEC, None));
    let second = "00000000-0000-4000-8000-000000000002";
    let cameras = vec![
        camera(CAMERA, &units, "always-10"),
        camera(second, &units, "always-10"),
    ];
    let path = dir.path().to_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let script: Script = Arc::new(|_| panic!("injected detector panic"));
        let report = replay_with(
            &path,
            cameras,
            (T0, T0 + 10 * SEC),
            factory(script, Duration::from_millis(50)),
            Arc::new(AtomicBool::new(false)),
            1,
            runtime::system_clock(),
        );
        let _ = tx.send(report);
    });
    let report = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the replay hung after its only detector worker panicked");
    assert!(
        matches!(report.outcome, Outcome::Failed(_)),
        "{:?}",
        report.outcome
    );
    assert!(report.run_ended);
}

#[test]
fn replay_summary_reports_left_object_counts_per_zone() {
    let dir = TempDir::new("replay-left-objects");
    let zone_id = Uuid::from_u128(0x7777);
    let poly = sw_geom::Polygon::new(vec![
        sw_geom::Point { x: 0.1, y: 0.1 },
        sw_geom::Point { x: 0.9, y: 0.1 },
        sw_geom::Point { x: 0.9, y: 0.9 },
        sw_geom::Point { x: 0.1, y: 0.9 },
    ])
    .unwrap();
    // 100 seconds at 1 fps:
    // t = 0..5s: plain grey
    // t = 5..40s: box A stays 35s -> fires left_object at t = 35s
    // t = 41..75s: box A removed -> fires object_removed at t = 71s
    // t = 76..95s: box B stays 19s -> reaches half-hold (15s) but not full hold (30s) -> half_hold = 1
    let mut ts = Vec::new();
    for s in 0..=96 {
        ts.push(T0 + s * SEC);
    }
    let units = units(&ts);
    let mut cam = camera(CAMERA, &units, "gate");
    cam.config.left_zones = vec![sw_motion::WatchedZone {
        id: *zone_id.as_bytes(),
        polygon: poly,
    }];
    cam.decoder = Box::new(sw_vision::fake::FakeDecoder::new(
        640,
        360,
        Box::new(move |at_us, y| {
            y.fill(80);
            let s = (at_us - T0) / SEC;
            let paint = |y: &mut [u8], x0: usize, y0: usize, w: usize, h: usize, val: u8| {
                for row in y0..(y0 + h) {
                    y[row * 640 + x0..row * 640 + x0 + w].fill(val);
                }
            };
            if s == 4 || s == 40 {
                paint(y, 112, 112, 48, 48, 190);
            }
            if (5..=40).contains(&s) {
                paint(y, 160, 112, 48, 48, 190);
            }
            if s == 75 {
                paint(y, 272, 160, 48, 48, 190);
            }
            if (76..=94).contains(&s) {
                paint(y, 320, 160, 48, 48, 190);
            }
        }),
    ));

    let script: Script = Arc::new(|_| Ok(Vec::new()));
    let report = replay_with(
        dir.path(),
        vec![cam],
        (T0, T0 + 97 * SEC),
        factory(script, Duration::ZERO),
        Arc::new(AtomicBool::new(false)),
        1,
        runtime::system_clock(),
    );
    assert_eq!(report.outcome, Outcome::Completed);
    let c = &report.cameras[0];
    assert_eq!(c.left_objects.len(), 1);
    assert_eq!(c.left_objects[0].zone_id, zone_id.hyphenated().to_string());
    assert_eq!(c.left_objects[0].stats.left_object, 1);
    assert_eq!(c.left_objects[0].stats.object_removed, 1);
    assert_eq!(c.left_objects[0].stats.half_hold, 1);
}

// --- Tiled replay, run-pair comparison, and live path unchanged ---

/// A tiny distant walker (height 0.04 = 14.4 analysis pixels at 360p) moving across the upper-right of the picture
/// from t = 2 s to t = 12 s. Painted bright so motion sees it, and only detected on native tiles (never on the
/// full 640×360 picture).
fn distant_walker(t: Us) -> Option<Rect> {
    let dt = t - T0;
    if !(2 * SEC..12 * SEC).contains(&dt) {
        return None;
    }
    let frac = (dt - 2 * SEC) as f32 / (10 * SEC) as f32;
    let x = 0.65 + 0.12 * frac;
    Rect::new(x, 0.25, 0.03, 0.04).ok()
}

fn paint_distant(t: Us, y: &mut [u8], width: usize, height: usize) {
    y.fill(40);
    // Background motion box for the large walker (seen on both full and tile).
    if let Some(big) = walker(t) {
        fill_rect(y, width, height, big, 220);
    }
    if let Some(small) = distant_walker(t) {
        fill_rect(y, width, height, small, 230);
    }
}

fn fill_rect(y: &mut [u8], width: usize, height: usize, rect: Rect, val: u8) {
    let x0 = (rect.x * width as f32) as usize;
    let y0 = (rect.y * height as f32) as usize;
    let x1 = ((rect.x + rect.w) * width as f32) as usize;
    let y1 = ((rect.y + rect.h) * height as f32) as usize;
    for row in y0..y1.min(height) {
        let start = row * width;
        y[start + x0..start + x1.min(width)].fill(val);
    }
}

/// Detector that sees the large walker on full pictures, and the small distant walker only on native tiles (mapping
/// its global rect into the tile's local normalised coordinates).
fn tile_aware_detector() -> DetectorFactory {
    Arc::new(|| {
        Ok(LoadedDetector {
            detector: Box::new(FakeDetector::with_picture(Box::new(|pic| {
                let t = pic.at_us();
                if !pic.is_cropped() {
                    // Full picture sees only the large walker.
                    return Ok(walker(t)
                        .map(|rect| RawDetection {
                            rect,
                            confidence: 0.8,
                            label: 1,
                        })
                        .into_iter()
                        .collect());
                }
                // Tile picture: project `distant_walker` into tile-local coords if inside this tile.
                let Some(small) = distant_walker(t) else {
                    return Ok(Vec::new());
                };
                let (ox, oy) = pic.crop_origin();
                let (nw, nh) = pic.source_size();
                let (tw, th) = (f64::from(pic.width()), f64::from(pic.height()));
                let gx0 = f64::from(small.x) * f64::from(nw);
                let gy0 = f64::from(small.y) * f64::from(nh);
                let gx1 = f64::from(small.right()) * f64::from(nw);
                let gy1 = f64::from(small.bottom()) * f64::from(nh);
                let tx0 = f64::from(ox);
                let ty0 = f64::from(oy);
                if gx0 >= tx0 && gy0 >= ty0 && gx1 <= tx0 + tw && gy1 <= ty0 + th {
                    let local = Rect::from_corners(
                        ((gx0 - tx0) / tw) as f32,
                        ((gy0 - ty0) / th) as f32,
                        ((gx1 - tx0) / tw) as f32,
                        ((gy1 - ty0) / th) as f32,
                    )
                    .unwrap();
                    return Ok(vec![RawDetection {
                        rect: local,
                        confidence: 0.85,
                        label: 1,
                    }]);
                }
                Ok(Vec::new())
            }))),
            classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
        })
    })
}

fn native_decoder() -> Box<dyn Decoder> {
    Box::new(
        FakeDecoder::new(640, 360, Box::new(|t, y| paint_distant(t, y, 640, 360))).with_native(
            3840,
            2160,
            Box::new(|t, y| paint_distant(t, y, 3840, 2160)),
        ),
    )
}

#[test]
fn tiled_replay_runs_tiles_merges_detections_and_records_options() {
    let dir = TempDir::new("replay-tiles");
    let units = units(&times(30 * SEC, None));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");

    let run_one = |tiles: u8, label: &str| {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 30 * SEC,
                workers: 2,
                source: Some("main".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: tile_aware_detector(),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some(label.to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            vec![ReplayCamera {
                id: CAMERA.to_string(),
                config: CameraConfig {
                    tiles,
                    ..config("steady-2")
                },
                settings: "{\"source\":\"main\"}".to_string(),
                source: Some("main".to_string()),
                footage: footage(&units),
                decoder: native_decoder(),
            }],
        )
        .unwrap()
    };

    let no_tiles = run_one(0, "main-t0");
    let with_tiles = run_one(2, "main-t2");

    assert_eq!(no_tiles.outcome, Outcome::Completed);
    assert_eq!(with_tiles.outcome, Outcome::Completed);
    assert_eq!(no_tiles.cameras[0].tile_calls, 0);
    assert!(no_tiles.cameras[0].full_calls > 0);
    assert!(
        with_tiles.cameras[0].tile_calls > 0,
        "expected tile calls with --tiles 2: {:?}",
        with_tiles.cameras[0]
    );
    // Tiles found the distant walker as an extra confirmed track!
    assert!(
        with_tiles.cameras[0].confirmed_tracks > no_tiles.cameras[0].confirmed_tracks,
        "tiles should confirm the distant walker: t0={} t2={}",
        no_tiles.cameras[0].confirmed_tracks,
        with_tiles.cameras[0].confirmed_tracks
    );

    // Options stored in `runs.options` distinguish the two runs.
    let r = reader(dir.path());
    let stored_a = r.run(no_tiles.run.id).unwrap().unwrap();
    let stored_b = r.run(with_tiles.run.id).unwrap().unwrap();
    let opts_a =
        options::ReplayOptionsRecord::from_json(stored_a.options.as_deref().unwrap()).unwrap();
    let opts_b =
        options::ReplayOptionsRecord::from_json(stored_b.options.as_deref().unwrap()).unwrap();
    assert_eq!(opts_a.source.as_deref(), Some("main"));
    assert_eq!(opts_a.tiles, 0);
    assert_eq!(opts_b.tiles, 2);
    assert_eq!(
        opts_b.cameras[0].tile_calls,
        with_tiles.cameras[0].tile_calls
    );
}

#[test]
fn compare_two_replay_runs_reports_calls_time_and_tile_only_median_height() {
    let dir = TempDir::new("replay-compare-runs");
    // 2 minutes: large walker at t=0..10s and t=60..70s; distant walker only in minute 1 at t=30..40s (separate from
    // large walker so its object incident does not overlap the large walker's!).
    let units = units(&times(90 * SEC, None));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");

    let small_box = |t: Us| -> Option<Rect> {
        let dt = t - T0;
        if !(30 * SEC..40 * SEC).contains(&dt) {
            return None;
        }
        let frac = (dt - 30 * SEC) as f32 / (10 * SEC) as f32;
        Rect::new(0.65 + 0.12 * frac, 0.25, 0.03, 0.04).ok()
    };
    let make_decoder = move || -> Box<dyn Decoder> {
        Box::new(
            FakeDecoder::new(
                640,
                360,
                Box::new(move |t, y| {
                    y.fill(40);
                    if let Some(big) = walker(t) {
                        fill_rect(y, 640, 360, big, 220);
                    }
                    if let Some(sm) = small_box(t) {
                        fill_rect(y, 640, 360, sm, 230);
                    }
                }),
            )
            .with_native(
                3840,
                2160,
                Box::new(move |t, y| {
                    y.fill(40);
                    if let Some(big) = walker(t) {
                        fill_rect(y, 3840, 2160, big, 220);
                    }
                    if let Some(sm) = small_box(t) {
                        fill_rect(y, 3840, 2160, sm, 230);
                    }
                }),
            ),
        )
    };
    let detector: DetectorFactory = Arc::new(move || {
        Ok(LoadedDetector {
            detector: Box::new(FakeDetector::with_picture(Box::new(move |pic| {
                let t = pic.at_us();
                if !pic.is_cropped() {
                    return Ok(walker(t)
                        .map(|rect| RawDetection {
                            rect,
                            confidence: 0.8,
                            label: 1,
                        })
                        .into_iter()
                        .collect());
                }
                let Some(sm) = small_box(t) else {
                    return Ok(Vec::new());
                };
                let (ox, oy) = pic.crop_origin();
                let (nw, nh) = pic.source_size();
                let (tw, th) = (f64::from(pic.width()), f64::from(pic.height()));
                let gx0 = f64::from(sm.x) * f64::from(nw);
                let gy0 = f64::from(sm.y) * f64::from(nh);
                let gx1 = f64::from(sm.right()) * f64::from(nw);
                let gy1 = f64::from(sm.bottom()) * f64::from(nh);
                let tx0 = f64::from(ox);
                let ty0 = f64::from(oy);
                if gx0 >= tx0 && gy0 >= ty0 && gx1 <= tx0 + tw && gy1 <= ty0 + th {
                    let local = Rect::from_corners(
                        ((gx0 - tx0) / tw) as f32,
                        ((gy0 - ty0) / th) as f32,
                        ((gx1 - tx0) / tw) as f32,
                        ((gy1 - ty0) / th) as f32,
                    )
                    .unwrap();
                    return Ok(vec![RawDetection {
                        rect: local,
                        confidence: 0.85,
                        label: 1,
                    }]);
                }
                Ok(Vec::new())
            }))),
            classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
        })
    });

    let run_one = |tiles: u8, label: &str| {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 90 * SEC,
                workers: 2,
                source: Some("main".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: Arc::clone(&detector),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some(label.to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            vec![ReplayCamera {
                id: CAMERA.to_string(),
                config: CameraConfig {
                    tiles,
                    ..config("steady-2")
                },
                settings: "{\"source\":\"main\"}".to_string(),
                source: Some("main".to_string()),
                footage: footage(&units),
                decoder: make_decoder(),
            }],
        )
        .unwrap()
    };

    let run_a = run_one(0, "main");
    let run_b = run_one(2, "main-tiles-2");

    let r = reader(dir.path());
    let cmp = compare::compare_runs(&r, run_a.run.id, run_b.run.id).unwrap();
    assert_eq!(cmp.a.options.tiles, 0);
    assert_eq!(cmp.b.options.tiles, 2);
    assert_eq!(cmp.cameras.len(), 1);
    let cam = &cmp.cameras[0];
    assert_eq!(cam.a_detector.tile_calls, 0);
    assert!(cam.b_detector.tile_calls > 0);
    assert!(cam.b_detector.tile_calls_per_camera_hour > 0.0);
    let obj = cam.incidents.iter().find(|k| k.kind == "object").unwrap();
    // Run A sees 2 large-walker object incidents (t=0..10s and t=60..70s).
    // Run B sees those 2 PLUS 1 distant-walker object incident (t=30..40s).
    assert_eq!((obj.a, obj.b), (2, 3));
    assert_eq!((obj.only_a, obj.only_b), (0, 1));
    assert_eq!(obj.only_a_median_height_px, None);
    // Distant walker height is 0.04 * 360 = 14.4 px.
    let h = obj
        .only_b_median_height_px
        .expect("median height for tile-only object incident");
    assert!((h - 14.4).abs() < 0.2, "got {h}");
    let total_obj = cmp
        .total
        .incidents
        .iter()
        .find(|k| k.kind == "object")
        .unwrap();
    assert_eq!((total_obj.only_a, total_obj.only_b), (0, 1));
    assert!((total_obj.only_b_median_height_px.unwrap() - 14.4).abs() < 0.2);
}

/// What a live camera asked of its decoder and detector, and what it stored.
struct LiveCalls {
    units: u64,
    decode: u64,
    native: u64,
    detect: u64,
    cropped: u64,
    counters: runtime::CameraCounters,
    run: RunRow,
    /// Its confirmed tracks.
    tracks: usize,
}

fn confirmed_tracks(dir: &Path, run: RunId) -> usize {
    let (tracks, _) = tracks(dir, run);
    tracks
        .iter()
        .filter(|(t, _, _)| t.confirmed_us.is_some())
        .count()
}

/// Runs the live runtime over 14 s of the two walkers with `tiles` native tiles, its clock `lag_us` ahead of each
/// picture's time, waiting for each detector run before the next picture.
fn live_with_tiles(dir: &Path, tiles: u8, lag_us: Us) -> LiveCalls {
    live_with_tiles_under(dir, tiles, lag_us, Load::None)
}

/// What else the detector has to do in [`live_with_tiles_under`].
enum Load {
    None,
    /// It is held in its run while the camera's pictures numbered so arrive.
    Held(std::ops::Range<usize>),
}

/// As [`live_with_tiles`], under `load`.
fn live_with_tiles_under(dir: &Path, tiles: u8, lag_us: Us, load: Load) -> LiveCalls {
    use std::sync::atomic::AtomicU64;

    struct SpyDecoder {
        inner: Box<dyn Decoder>,
        decode_calls: Arc<AtomicU64>,
        native_calls: Arc<AtomicU64>,
    }

    impl Decoder for SpyDecoder {
        fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, VisionError> {
            self.decode_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.decode(unit)
        }

        fn decode_with_native(
            &mut self,
            unit: &AccessUnit,
        ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
            self.native_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.decode_with_native(unit)
        }

        fn reset(&mut self) {
            self.inner.reset();
        }
    }

    let units = units(&times(14 * SEC, None));
    let (store, run) = open_store(dir);
    let now = Arc::new(AtomicI64::new(units[0].wall_us));
    let clock = clock_of(&now);
    let outputs = Arc::new(
        Outputs::start(OutputsConfig {
            store: Box::new(store),
            run: run.clone(),
            mirror: None,
            encoder: Box::new(FakeEncoder),
            notices: None,
            names: Arc::new(Names),
            clock: Arc::clone(&clock),
        })
        .unwrap(),
    );
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let decode_calls = Arc::new(AtomicU64::new(0));
    let native_calls = Arc::new(AtomicU64::new(0));
    let detect_calls = Arc::new(AtomicU64::new(0));
    let cropped_calls = Arc::new(AtomicU64::new(0));

    let dc = Arc::clone(&decode_calls);
    let nc = Arc::clone(&native_calls);
    let bus = PacketBus::new(0);
    let spec = CameraSpec {
        boxes: None,
        id: CAMERA.to_string(),
        config: CameraConfig {
            tiles,
            ..config("steady-2")
        },
        enabled: true,
        bus: bus.clone(),
        decoder: Box::new(move |_: &LivePictures| {
            Ok(Box::new(SpyDecoder {
                inner: native_decoder(),
                decode_calls: Arc::clone(&dc),
                native_calls: Arc::clone(&nc),
            }))
        }),
    };
    let det_c = Arc::clone(&detect_calls);
    let crop_c = Arc::clone(&cropped_calls);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let det_gate = Arc::clone(&gate);
    let det_factory: DetectorFactory = Arc::new(move || {
        let det_c = Arc::clone(&det_c);
        let crop_c = Arc::clone(&crop_c);
        let gate = Arc::clone(&det_gate);
        let mut inner = tile_aware_detector()()?;
        Ok(LoadedDetector {
            detector: Box::new(FakeDetector::with_picture(Box::new(move |pic| {
                det_c.fetch_add(1, Ordering::Relaxed);
                if pic.is_cropped() {
                    crop_c.fetch_add(1, Ordering::Relaxed);
                }
                let held = gate.0.lock().unwrap();
                drop(gate.1.wait_while(held, |held| *held).unwrap());
                inner.detector.detect(pic)
            }))),
            classes: inner.classes,
        })
    });
    let rt = runtime::start(
        tokio.handle(),
        RuntimeConfig {
            workers: 2,
            clock,
            detector: det_factory,
            unreadable_reads: None,
        },
        vec![spec],
        Arc::clone(&outputs) as Arc<dyn Sink>,
    )
    .unwrap();
    let counters = || rt.counters(CAMERA).unwrap();
    let hold = |held: bool| {
        *gate.0.lock().unwrap() = held;
        gate.1.notify_all();
    };
    for (n, unit) in units.iter().enumerate() {
        now.store(unit.wall_us + lag_us, Ordering::Release);
        let held = matches!(&load, Load::Held(pictures) if pictures.contains(&n));
        hold(held);
        bus.publish(unit.clone());
        let pictures = n as u64 + 1;
        wait("picture and run", || {
            let c = counters();
            c.pictures == pictures
                && (held
                    || c.tickets_issued
                        == c.tickets_completed + c.tickets_discarded + c.tickets_merged)
        });
    }
    let c = counters();
    rt.shutdown();
    flush(&outputs);
    outputs.shutdown();

    LiveCalls {
        units: units.len() as u64,
        decode: decode_calls.load(Ordering::Relaxed),
        native: native_calls.load(Ordering::Relaxed),
        detect: detect_calls.load(Ordering::Relaxed),
        cropped: cropped_calls.load(Ordering::Relaxed),
        counters: c,
        tracks: confirmed_tracks(dir, run.id),
        run,
    }
}

/// With tiles off, live analysis asks the decoder for nothing but analysis pictures and the detector for one call a run.
#[test]
fn a_live_camera_with_tiles_off_never_uses_the_native_picture() {
    let dir = TempDir::new("live-tiles-off");
    let live = live_with_tiles(dir.path(), 0, 0);
    assert_eq!((live.decode, live.native), (live.units, 0));
    assert_eq!(live.detect, live.counters.tickets_completed);
    assert_eq!(live.cropped, 0);
    assert_eq!(
        (live.counters.tile_calls, live.counters.tiles_dropped),
        (0, 0)
    );
    // The large walker only: the distant one is never seen on the scaled picture.
    assert_eq!(live.tracks, 1);
}

/// With tiles on, live analysis finds the distant walker, and the same tracks as a replay with the same setting.
#[test]
fn a_live_camera_with_tiles_finds_what_the_replay_finds() {
    let dir = TempDir::new("live-tiles");
    let live = live_with_tiles(dir.path(), 2, 0);
    assert_eq!((live.decode, live.native), (0, live.units));
    assert!(live.cropped > 0);
    assert_eq!(live.counters.tile_calls, live.cropped);
    assert_eq!(live.detect, live.counters.tickets_completed + live.cropped);
    assert_eq!(live.counters.tiles_dropped, 0);
    assert_eq!(live.tracks, 2);

    let units = units(&times(14 * SEC, None));
    let mut camera = camera(CAMERA, &units, "steady-2");
    camera.config.tiles = 2;
    camera.decoder = native_decoder();
    let report = replay_with(
        dir.path(),
        vec![camera],
        (T0, T0 + 14 * SEC),
        tile_aware_detector(),
        Arc::new(AtomicBool::new(false)),
        2,
        runtime::system_clock(),
    );
    assert_eq!(report.tiles, 2);
    assert_eq!(report.cameras[0].tile_calls, live.cropped);
    assert_same_rows(dir.path(), &live.run, &report.run);
}

/// A detector that is behind leaves the tiles out, not the runs: pictures over half a second old get the full picture
/// alone.
#[test]
fn a_late_run_leaves_its_tiles_out() {
    let dir = TempDir::new("live-tiles-late");
    let live = live_with_tiles(dir.path(), 2, 600_000);
    // Counted only where there was something to look at closer: nothing moves at first.
    assert!(live.counters.tiles_dropped > 0);
    assert!(live.counters.tiles_dropped < live.counters.tickets_completed);
    assert_eq!((live.cropped, live.counters.tile_calls), (0, 0));
    assert_eq!(live.tracks, 1);
}

/// A run that replaced an older ticket in the queue leaves its tiles out, however new its picture is: the detector could
/// not keep up. The runs after it have theirs again.
#[test]
fn a_run_that_replaced_another_leaves_its_tiles_out() {
    let dir = TempDir::new("live-tiles-behind");
    let live = live_with_tiles_under(dir.path(), 2, 0, Load::Held(60..66));
    assert!(live.counters.tickets_merged > 0);
    assert_eq!(live.counters.tiles_dropped, 1);
    assert!(live.counters.tile_calls > 0);
    assert_eq!(live.counters.tile_calls, live.cropped);
    assert_eq!(live.tracks, 2);
}

// --- Compare only finished, complete, lossless runs ---

#[test]
fn compare_refuses_in_progress_interrupted_failed_and_lossy_runs() {
    let dir = TempDir::new("replay-compare-incomplete");
    let units = units(&times(20 * SEC, None));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");

    // Complete baseline run A and complete run B.
    let run_complete = |label: &str| {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 20 * SEC,
                workers: 1,
                source: Some("sub".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: factory(Arc::new(seen), Duration::ZERO),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some(label.to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            vec![camera(CAMERA, &units, "steady-2")],
        )
        .unwrap()
    };
    let ok_a = run_complete("ok-a");
    let ok_b = run_complete("ok-b");

    // Interrupted run (stopped immediately on start).
    let interrupted = {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 20 * SEC,
                workers: 1,
                source: Some("sub".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: factory(Arc::new(seen), Duration::ZERO),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some("interrupted".to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(true)),
                clock: runtime::system_clock(),
            },
            store,
            vec![camera(CAMERA, &units, "steady-2")],
        )
        .unwrap()
    };
    assert_eq!(interrupted.outcome, Outcome::Interrupted);

    // Failed run (detector returns an error).
    let failed = {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 20 * SEC,
                workers: 1,
                source: Some("sub".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: factory(
                    Arc::new(|_| Err(VisionError::Failed("injected".to_string()))),
                    Duration::ZERO,
                ),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some("failed".to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            vec![camera(CAMERA, &units, "steady-2")],
        )
        .unwrap()
    };
    assert!(matches!(failed.outcome, Outcome::Failed(_)));

    // In-progress run (started, not ended, outcome = None) and lossy run (completed with dropped_writes > 0).
    let (in_progress_id, lossy_id) = {
        let mut store = AnalysisStore::open(&store_path, &images_path).unwrap();
        let in_prog_opts = options::ReplayOptionsRecord {
            from_us: T0,
            to_us: T0 + 20 * SEC,
            source: Some("sub".to_string()),
            tiles: 0,
            schedule: Some("steady-2".to_string()),
            workers: 1,
            outcome: None,
            dropped_writes: 0,
            cameras: vec![options::CameraRunStats {
                id: CAMERA.to_string(),
                source: Some("sub".to_string()),
                analysis_height: 360,
                ..options::CameraRunStats::default()
            }],
            skipped: Vec::new(),
        };
        let in_prog = store
            .start_replay_with_options(
                NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some("in-progress".to_string()),
                    started_us: T0,
                },
                Some(&in_prog_opts.to_json()),
            )
            .unwrap();
        let lossy_opts = options::ReplayOptionsRecord {
            outcome: Some("completed".to_string()),
            dropped_writes: 3,
            ..in_prog_opts
        };
        let lossy = store
            .start_replay_with_options(
                NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some("lossy".to_string()),
                    started_us: T0,
                },
                Some(&lossy_opts.to_json()),
            )
            .unwrap();
        store
            .end_run_with_options(lossy.id, T0 + 20 * SEC, &lossy_opts.to_json())
            .unwrap();
        (in_prog.id, lossy.id)
    };

    let r = reader(dir.path());
    // Two completed lossless runs are accepted.
    assert!(compare::compare_runs(&r, ok_a.run.id, ok_b.run.id).is_ok());
    // In-progress run refused.
    assert!(matches!(
        compare::compare_runs(&r, ok_a.run.id, in_progress_id),
        Err(compare::CompareError::InProgress(id)) if id == in_progress_id.0
    ));
    // Interrupted run refused.
    assert!(matches!(
        compare::compare_runs(&r, ok_a.run.id, interrupted.run.id),
        Err(compare::CompareError::Interrupted(id)) if id == interrupted.run.id.0
    ));
    // Failed run refused.
    assert!(matches!(
        compare::compare_runs(&r, failed.run.id, ok_a.run.id),
        Err(compare::CompareError::Failed(id)) if id == failed.run.id.0
    ));
    // Lossy run refused.
    assert!(matches!(
        compare::compare_runs(&r, ok_a.run.id, lossy_id),
        Err(compare::CompareError::LostWrites { run, dropped: 3 }) if run == lossy_id.0
    ));
}

// --- Matching camera sets, footage coverage, gaps, decode errors and warning ---

#[test]
fn compare_refuses_mismatched_cameras_and_warns_on_missing_coverage() {
    let dir = TempDir::new("replay-compare-coverage");
    let full_units = units(&times(60 * SEC, None));
    // Missing a 15-second interval (t = 20..35 s): 25% of the 60 s window is absent.
    let gapped_units = units(&times(60 * SEC, Some((20 * SEC, 35 * SEC))));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");
    let cam2 = "00000000-0000-4000-8000-0000000000c2";

    let run_cams = |cams: Vec<ReplayCamera>, label: &str| {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 60 * SEC,
                workers: 1,
                source: Some("sub".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: factory(Arc::new(seen), Duration::ZERO),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some(label.to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            cams,
        )
        .unwrap()
    };

    let run_one_cam = run_cams(vec![camera(CAMERA, &full_units, "steady-2")], "one-cam");
    let run_two_cams = run_cams(
        vec![
            camera(CAMERA, &full_units, "steady-2"),
            camera(cam2, &full_units, "steady-2"),
        ],
        "two-cams",
    );

    // Simple continuous fixture: 299 consecutive 200 ms spans = 59.8 s.
    assert_eq!(run_one_cam.cameras[0].coverage_us, 59_800_000);
    assert_eq!(run_one_cam.cameras[0].gaps, 0);

    // Gapped stream (with an explicit FootageItem::Gap).
    let mut gapped_items: VecDeque<FootageItem> = VecDeque::new();
    let mut inserted_gap = false;
    for u in &gapped_units {
        if !inserted_gap && u.wall_us >= T0 + 35 * SEC {
            gapped_items.push_back(FootageItem::Gap {
                start_us: T0 + 20 * SEC,
                end_us: T0 + 35 * SEC,
            });
            inserted_gap = true;
        }
        gapped_items.push_back(FootageItem::Unit(u.clone()));
    }
    let mut gapped_cam = camera(CAMERA, &[], "steady-2");
    gapped_cam.footage = Box::new(gapped_items);
    let run_gapped = run_cams(vec![gapped_cam], "gapped");
    assert_eq!(run_gapped.cameras[0].gaps, 1);
    // 99 spans before gap (19.8 s) + 124 spans after gap (24.8 s) = 44.6 s.
    assert_eq!(run_gapped.cameras[0].coverage_us, 44_600_000);

    let r = reader(dir.path());
    // Camera mismatch refused, naming the camera present in only one run.
    let err = compare::compare_runs(&r, run_one_cam.run.id, run_two_cams.run.id).unwrap_err();
    match &err {
        compare::CompareError::DifferentCameras { only_a, only_b, .. } => {
            assert!(only_a.is_empty(), "{only_a:?}");
            assert_eq!(only_b, &[cam2.to_string()]);
        }
        other => panic!("expected DifferentCameras, got {other:?}"),
    }
    assert!(err.to_string().contains(cam2), "{err}");

    // Missing interval produces coverage warning (>1% difference) and records gap counts.
    let cmp = compare::compare_runs(&r, run_one_cam.run.id, run_gapped.run.id).unwrap();
    let cam = &cmp.cameras[0];
    assert_eq!(cam.a_coverage_us, 59_800_000);
    assert_eq!(cam.b_coverage_us, 44_600_000);
    assert_eq!((cam.a_gaps, cam.b_gaps), (0, 1));
    assert!(
        cam.coverage_warning.is_some(),
        "expected coverage warning for 25% gap"
    );

    // Two identical continuous runs produce no warning.
    let run_same = run_cams(vec![camera(CAMERA, &full_units, "steady-2")], "same");
    let cmp_ok = compare::compare_runs(&r, run_one_cam.run.id, run_same.run.id).unwrap();
    assert_eq!(cmp_ok.cameras[0].coverage_warning, None);
}

// --- Failed tile keeps prior call counts and time, and counts the failure ---

#[test]
fn failed_second_tile_keeps_prior_call_counts_and_time() {
    use std::sync::atomic::AtomicU64;

    let dir = TempDir::new("replay-failed-second-tile");
    let units = units(&times(10 * SEC, None));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");
    let store = AnalysisStore::open(&store_path, &images_path).unwrap();

    // Paint two well-separated small moving objects so motion yields two separate 640x640 tiles on the same ticket.
    let paint_two = |t: Us, y: &mut [u8], w: usize, h: usize| {
        y.fill(40);
        let dt = t - T0;
        if dt < SEC {
            return;
        }
        let step = ((dt - SEC) / FRAME) as f32 * 0.004;
        if let Ok(r1) = Rect::new(0.10 + step, 0.15, 0.03, 0.04) {
            fill_rect(y, w, h, r1, 230);
        }
        if let Ok(r2) = Rect::new(0.75 + step, 0.65, 0.03, 0.04) {
            fill_rect(y, w, h, r2, 230);
        }
    };
    let dec: Box<dyn Decoder> = Box::new(
        FakeDecoder::new(640, 360, Box::new(move |t, y| paint_two(t, y, 640, 360))).with_native(
            3840,
            2160,
            Box::new(move |t, y| paint_two(t, y, 3840, 2160)),
        ),
    );

    let full_ok = Arc::new(AtomicU64::new(0));
    let tile_ok = Arc::new(AtomicU64::new(0));
    let tile_seen = Arc::new(AtomicU64::new(0));
    let full_ok_d = Arc::clone(&full_ok);
    let tile_ok_d = Arc::clone(&tile_ok);
    let tile_seen_d = Arc::clone(&tile_seen);
    let detector: DetectorFactory = Arc::new(move || {
        let full_ok = Arc::clone(&full_ok_d);
        let tile_ok = Arc::clone(&tile_ok_d);
        let tile_seen = Arc::clone(&tile_seen_d);
        Ok(LoadedDetector {
            detector: Box::new(
                FakeDetector::with_picture(Box::new(move |pic| {
                    if !pic.is_cropped() {
                        full_ok.fetch_add(1, Ordering::AcqRel);
                        return Ok(Vec::new());
                    }
                    let n = tile_seen.fetch_add(1, Ordering::AcqRel);
                    if n == 1 {
                        return Err(VisionError::Failed("second tile failed".to_string()));
                    }
                    tile_ok.fetch_add(1, Ordering::AcqRel);
                    Ok(Vec::new())
                }))
                .with_delay(Duration::from_millis(2)),
            ),
            classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
        })
    });

    let report = replay(
        ReplayConfig {
            start_us: T0,
            end_us: T0 + 10 * SEC,
            workers: 1,
            source: Some("main".to_string()),
            schedule: Some("steady-2".to_string()),
            skipped: Vec::new(),
            detector,
            run: NewRun {
                kind: RunKind::Replay,
                model: "fake@0".to_string(),
                model_sha256: "0".repeat(64),
                compute: "gpu".to_string(),
                label: Some("fail-tile2".to_string()),
                started_us: T0,
            },
            stop: Arc::new(AtomicBool::new(false)),
            clock: runtime::system_clock(),
        },
        store,
        vec![ReplayCamera {
            id: CAMERA.to_string(),
            config: CameraConfig {
                tiles: 2,
                ..config("steady-2")
            },
            settings: "{\"source\":\"main\"}".to_string(),
            source: Some("main".to_string()),
            footage: footage(&units),
            decoder: dec,
        }],
    )
    .unwrap();

    assert!(
        matches!(report.outcome, Outcome::Failed(ref why) if why.contains("second tile failed")),
        "expected failure on second tile, got {:?}",
        report.outcome
    );
    let expected_full = full_ok.load(Ordering::Acquire);
    let expected_tile = tile_ok.load(Ordering::Acquire);
    assert!(expected_full >= 1, "expected at least 1 full call");
    assert_eq!(
        expected_tile, 1,
        "first tile must succeed before second fails"
    );

    let cam = &report.cameras[0];
    assert_eq!(
        cam.full_calls, expected_full,
        "full call from the failed ticket must be counted"
    );
    assert_eq!(
        cam.tile_calls, expected_tile,
        "first tile call from the failed ticket must be counted"
    );
    assert_eq!(
        cam.failed_calls, 1,
        "failed second tile call must be counted separately"
    );
    assert!(
        cam.full_time_us > 0,
        "full_time_us must include prior full calls"
    );
    assert!(
        cam.tile_time_us > 0,
        "tile_time_us must include first tile call"
    );

    // Persisted options JSON and single-run comparison carry the same counts.
    let r = reader(dir.path());
    let stored = r.run(report.run.id).unwrap().unwrap();
    let opts = options::ReplayOptionsRecord::from_json(stored.options.as_deref().unwrap()).unwrap();
    assert_eq!(opts.outcome.as_deref(), Some("failed"));
    assert_eq!(opts.cameras[0].full_calls, expected_full);
    assert_eq!(opts.cameras[0].tile_calls, expected_tile);
    assert_eq!(opts.cameras[0].failed_calls, 1);
    assert_eq!(opts.cameras[0].full_time_us, cam.full_time_us);
    assert_eq!(opts.cameras[0].tile_time_us, cam.tile_time_us);

    let cmp = compare::compare(&r, &report).unwrap();
    assert_eq!(cmp.cameras[0].detector.full_calls, expected_full);
    assert_eq!(cmp.cameras[0].detector.tile_calls, expected_tile);
    assert_eq!(cmp.cameras[0].detector.failed_calls, 1);
    assert_eq!(cmp.total.detector.failed_calls, 1);
}

// --- Coverage breaks at every decoder reset, short gap, NeedKey, and decode error ---

#[test]
fn coverage_breaks_on_reset_short_gap_need_key_and_decode_error() {
    let dir = TempDir::new("replay-coverage-reset");
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");

    let make_units = |offsets_ms: &[Us], keys: &[bool]| -> Vec<AccessUnit> {
        let parameters = Arc::new(Parameters {
            codec: Codec::H264,
            sample_entry: Default::default(),
            width: WIDTH,
            height: HEIGHT,
        });
        offsets_ms
            .iter()
            .zip(keys)
            .enumerate()
            .map(|(n, (&ms, &key))| AccessUnit {
                parameters: Arc::clone(&parameters),
                key,
                wall_us: T0 + ms * MS,
                arrival_us: T0 + ms * MS,
                camera_tick: (ms * MS) * 9 / 100,
                sequence: n as u64 + 1,
                nominal_ticks: 18_000,
                data: vec![0u8; 4].into(),
            })
            .collect()
    };

    let run_items = |items: VecDeque<FootageItem>, dec: Box<dyn Decoder>, label: &str| {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        let mut cam = camera(CAMERA, &[], "steady-2");
        cam.footage = Box::new(items);
        cam.decoder = dec;
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 10 * SEC,
                workers: 1,
                source: Some("sub".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped: Vec::new(),
                detector: factory(Arc::new(seen), Duration::ZERO),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some(label.to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            vec![cam],
        )
        .unwrap()
    };

    // 1. Pictures at 0.0 and 0.2 s, a Reset, then key at 1.7 s and 1.9 s -> 0.4 s (not 1.9 s).
    let u = make_units(&[0, 200, 1700, 1900], &[true, false, true, false]);
    let reset_items = VecDeque::from([
        FootageItem::Unit(u[0].clone()),
        FootageItem::Unit(u[1].clone()),
        FootageItem::Reset,
        FootageItem::Unit(u[2].clone()),
        FootageItem::Unit(u[3].clone()),
    ]);
    let rep_reset = run_items(reset_items, decoder(), "reset");
    assert_eq!(
        rep_reset.cameras[0].coverage_us, 400_000,
        "coverage must break across Reset"
    );

    // 2. Explicit Gap shorter than 2 s (1.5 s between 0.2 and 1.7 s) -> 0.4 s (not 1.9 s).
    let gap_items = VecDeque::from([
        FootageItem::Unit(u[0].clone()),
        FootageItem::Unit(u[1].clone()),
        FootageItem::Gap {
            start_us: T0 + 200 * MS,
            end_us: T0 + 1700 * MS,
        },
        FootageItem::Unit(u[2].clone()),
        FootageItem::Unit(u[3].clone()),
    ]);
    let rep_gap = run_items(gap_items, decoder(), "short-gap");
    assert_eq!(
        rep_gap.cameras[0].coverage_us, 400_000,
        "coverage must break across a short explicit Gap"
    );
    assert_eq!(rep_gap.cameras[0].gaps, 1);

    // 3. NeedKey and decode error (< 2 s span) each break coverage continuity.
    struct FlakyDecoder {
        inner: FakeDecoder,
        fail_at_us: Us,
        err_kind: bool, // true = NeedKey, false = Failed
    }
    impl Decoder for FlakyDecoder {
        fn decode(&mut self, unit: &AccessUnit) -> Result<Option<sw_vision::Picture>, VisionError> {
            if unit.wall_us == self.fail_at_us {
                return if self.err_kind {
                    Err(VisionError::NeedKey)
                } else {
                    Err(VisionError::Failed("bad frame".into()))
                };
            }
            self.inner.decode(unit)
        }
        fn reset(&mut self) {
            self.inner.reset();
        }
    }

    let u_err = make_units(
        &[0, 200, 1000, 1700, 1900],
        &[true, false, false, true, false],
    );
    let items_err: VecDeque<FootageItem> = u_err.iter().cloned().map(FootageItem::Unit).collect();
    let rep_need_key = run_items(
        items_err.clone(),
        Box::new(FlakyDecoder {
            inner: FakeDecoder::new(WIDTH, HEIGHT, Box::new(paint)),
            fail_at_us: T0 + 1000 * MS,
            err_kind: true,
        }),
        "need-key",
    );
    assert_eq!(
        rep_need_key.cameras[0].coverage_us, 400_000,
        "coverage must break on NeedKey"
    );

    let rep_decode_err = run_items(
        items_err,
        Box::new(FlakyDecoder {
            inner: FakeDecoder::new(WIDTH, HEIGHT, Box::new(paint)),
            fail_at_us: T0 + 1000 * MS,
            err_kind: false,
        }),
        "decode-err",
    );
    assert_eq!(
        rep_decode_err.cameras[0].coverage_us, 400_000,
        "coverage must break on decode error"
    );
    assert_eq!(rep_decode_err.cameras[0].decode_errors, 1);
}

// --- failed_calls counts only detect() errors; load/pool/reply errors are ticket_errors ---

#[test]
fn load_failure_counts_as_ticket_error_and_full_call_failure_counts_zero_successes() {
    let dir = TempDir::new("replay-ticket-errors");
    let u = units(&times(5 * SEC, None));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");

    // 1. Model-load failure: detect() never runs, so failed_calls must be 0.
    let load_fail_factory: DetectorFactory =
        Arc::new(|| Err(VisionError::Failed("model failed to load".to_string())));
    let store = AnalysisStore::open(&store_path, &images_path).unwrap();
    let rep_load = replay(
        ReplayConfig {
            start_us: T0,
            end_us: T0 + 5 * SEC,
            workers: 1,
            source: Some("sub".to_string()),
            schedule: Some("steady-2".to_string()),
            skipped: Vec::new(),
            detector: load_fail_factory,
            run: NewRun {
                kind: RunKind::Replay,
                model: "fake@0".to_string(),
                model_sha256: "0".repeat(64),
                compute: "gpu".to_string(),
                label: Some("load-fail".to_string()),
                started_us: T0,
            },
            stop: Arc::new(AtomicBool::new(false)),
            clock: runtime::system_clock(),
        },
        store,
        vec![camera(CAMERA, &u, "steady-2")],
    )
    .unwrap();
    assert!(
        matches!(rep_load.outcome, Outcome::Failed(ref why) if why.contains("model failed to load")),
        "{:?}",
        rep_load.outcome
    );
    let cam_load = &rep_load.cameras[0];
    assert_eq!(
        cam_load.failed_calls, 0,
        "model-load failure must not be counted as a failed detect call"
    );
    assert_eq!(
        cam_load.ticket_errors, 1,
        "model-load failure must be counted as a ticket error"
    );
    assert_eq!(cam_load.full_calls, 0);
    assert_eq!(cam_load.tile_calls, 0);
    assert_eq!(cam_load.full_time_us, 0);
    assert_eq!(cam_load.tile_time_us, 0);

    let r = reader(dir.path());
    let stored_load = r.run(rep_load.run.id).unwrap().unwrap();
    let opts_load =
        options::ReplayOptionsRecord::from_json(stored_load.options.as_deref().unwrap()).unwrap();
    assert_eq!(opts_load.cameras[0].failed_calls, 0);
    assert_eq!(opts_load.cameras[0].ticket_errors, 1);
    let cmp_load = compare::compare(&r, &rep_load).unwrap();
    assert_eq!(cmp_load.cameras[0].detector.failed_calls, 0);
    assert_eq!(cmp_load.cameras[0].detector.ticket_errors, 1);
    assert_eq!(cmp_load.total.detector.ticket_errors, 1);

    // 2. Full-picture detect() failure on first ticket: 1 failed call, 0 successful calls, 0 successful-call time.
    let detect_fail_factory: DetectorFactory = Arc::new(|| {
        Ok(LoadedDetector {
            detector: Box::new(
                FakeDetector::new(Box::new(|_| {
                    Err(VisionError::Failed("full call failed".to_string()))
                }))
                .with_delay(Duration::from_millis(2)),
            ),
            classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
        })
    });
    let store2 = AnalysisStore::open(&store_path, &images_path).unwrap();
    let rep_detect = replay(
        ReplayConfig {
            start_us: T0,
            end_us: T0 + 5 * SEC,
            workers: 1,
            source: Some("main".to_string()),
            schedule: Some("steady-2".to_string()),
            skipped: Vec::new(),
            detector: detect_fail_factory,
            run: NewRun {
                kind: RunKind::Replay,
                model: "fake@0".to_string(),
                model_sha256: "0".repeat(64),
                compute: "gpu".to_string(),
                label: Some("full-fail".to_string()),
                started_us: T0,
            },
            stop: Arc::new(AtomicBool::new(false)),
            clock: runtime::system_clock(),
        },
        store2,
        vec![ReplayCamera {
            id: CAMERA.to_string(),
            config: CameraConfig {
                tiles: 2,
                ..config("steady-2")
            },
            settings: "{\"source\":\"main\"}".to_string(),
            source: Some("main".to_string()),
            footage: footage(&u),
            decoder: native_decoder(),
        }],
    )
    .unwrap();
    assert!(
        matches!(rep_detect.outcome, Outcome::Failed(ref why) if why.contains("full call failed")),
        "{:?}",
        rep_detect.outcome
    );
    let cam_det = &rep_detect.cameras[0];
    assert_eq!(cam_det.failed_calls, 1);
    assert_eq!(cam_det.ticket_errors, 0);
    assert_eq!(cam_det.full_calls, 0);
    assert_eq!(cam_det.tile_calls, 0);
    assert_eq!(cam_det.full_time_us, 0);
    assert_eq!(cam_det.tile_time_us, 0);

    let stored_det = r.run(rep_detect.run.id).unwrap().unwrap();
    let opts_det =
        options::ReplayOptionsRecord::from_json(stored_det.options.as_deref().unwrap()).unwrap();
    assert_eq!(opts_det.cameras[0].failed_calls, 1);
    assert_eq!(opts_det.cameras[0].ticket_errors, 0);
    assert_eq!(opts_det.cameras[0].full_calls, 0);
    assert_eq!(opts_det.cameras[0].full_time_us, 0);
}

#[test]
fn compare_treats_skipped_camera_as_not_compared_without_coverage_warning() {
    let dir = TempDir::new("replay-compare-skipped");
    let full_units = units(&times(60 * SEC, None));
    let store_path = dir.path().join("analysis.db");
    let images_path = dir.path().join("images");
    let cam2 = "00000000-0000-4000-8000-0000000000c2";

    let run_with = |cams: Vec<ReplayCamera>, skipped: Vec<SkippedCamera>, label: &str| {
        let store = AnalysisStore::open(&store_path, &images_path).unwrap();
        replay(
            ReplayConfig {
                start_us: T0,
                end_us: T0 + 60 * SEC,
                workers: 1,
                source: Some("main".to_string()),
                schedule: Some("steady-2".to_string()),
                skipped,
                detector: factory(Arc::new(seen), Duration::ZERO),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_string(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_string(),
                    label: Some(label.to_string()),
                    started_us: T0,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: runtime::system_clock(),
            },
            store,
            cams,
        )
        .unwrap()
    };

    let skipped_cam2 = SkippedCamera {
        camera_id: cam2.to_string(),
        name: "Backyard".to_string(),
        stream: "main".to_string(),
        reason: "no_footage".to_string(),
    };
    let run_both = run_with(
        vec![
            camera(CAMERA, &full_units, "steady-2"),
            camera(cam2, &full_units, "steady-2"),
        ],
        Vec::new(),
        "both",
    );
    let run_one_skipped = run_with(
        vec![camera(CAMERA, &full_units, "steady-2")],
        vec![skipped_cam2.clone()],
        "one-skipped",
    );
    assert_eq!(run_one_skipped.skipped, vec![skipped_cam2.clone()]);

    let r = reader(dir.path());
    let stored = r.run(run_one_skipped.run.id).unwrap().unwrap();
    let opts = options::ReplayOptionsRecord::from_json(stored.options.as_deref().unwrap()).unwrap();
    assert_eq!(opts.skipped, vec![skipped_cam2.clone()]);

    // Comparing a run that skipped cam2 with one that did not: cam2 is listed as not compared,
    // no unequal-coverage warning on cam1 or total, and cam1 is compared as before.
    let cmp = compare::compare_runs(&r, run_both.run.id, run_one_skipped.run.id).unwrap();
    assert_eq!(cmp.cameras.len(), 1);
    assert_eq!(cmp.cameras[0].camera, CAMERA);
    assert_eq!(cmp.cameras[0].coverage_warning, None);
    assert_eq!(cmp.total.coverage_warning, None);
    assert_eq!(cmp.total.a_pictures, cmp.cameras[0].a_pictures);
    assert_eq!(cmp.total.b_pictures, cmp.cameras[0].b_pictures);
    assert_eq!(
        cmp.not_compared,
        vec![compare::PairSkippedCamera {
            camera_id: cam2.to_string(),
            name: "Backyard".to_string(),
            skipped_in_a: None,
            skipped_in_b: Some(skipped_cam2.clone()),
        }]
    );

    // Reverse order (skipped in A, present in B).
    let cmp_rev = compare::compare_runs(&r, run_one_skipped.run.id, run_both.run.id).unwrap();
    assert_eq!(cmp_rev.cameras.len(), 1);
    assert_eq!(cmp_rev.cameras[0].camera, CAMERA);
    assert_eq!(cmp_rev.total.coverage_warning, None);
    assert_eq!(
        cmp_rev.not_compared,
        vec![compare::PairSkippedCamera {
            camera_id: cam2.to_string(),
            name: "Backyard".to_string(),
            skipped_in_a: Some(skipped_cam2.clone()),
            skipped_in_b: None,
        }]
    );

    // Both runs skipped cam2: listed in not_compared for both A and B.
    let run_one_skipped_b = run_with(
        vec![camera(CAMERA, &full_units, "steady-2")],
        vec![skipped_cam2.clone()],
        "one-skipped-b",
    );
    let cmp_both_skipped =
        compare::compare_runs(&r, run_one_skipped.run.id, run_one_skipped_b.run.id).unwrap();
    assert_eq!(cmp_both_skipped.cameras.len(), 1);
    assert_eq!(cmp_both_skipped.total.coverage_warning, None);
    assert_eq!(
        cmp_both_skipped.not_compared,
        vec![compare::PairSkippedCamera {
            camera_id: cam2.to_string(),
            name: "Backyard".to_string(),
            skipped_in_a: Some(skipped_cam2.clone()),
            skipped_in_b: Some(skipped_cam2),
        }]
    );
}

/// An area drawn afterwards gives the events that a zone with the same outline was given live, and the moment the zone was
/// entered. The walker's foot goes from 0.14 to 0.74 of the way across, at 0.7 down, in steps of 0.012; no edge is exactly
/// on one of them, because stored boxes are rounded to a 65,535th of the picture and the live ones are not.
#[test]
fn an_area_gives_the_events_of_a_zone_with_its_outline() {
    let point = |x: f32, y: f32| sw_geom::Point { x, y };
    let mut outlines: Vec<Vec<sw_geom::Point>> = Vec::new();
    for n in 0..19 {
        let x = n as f32 * 0.05 + 0.003;
        // Narrow ones the walker crosses in one box or two, beside it, above it, and a triangle it cuts the tip of.
        for (w, top, foot) in [(0.02, 0.6, 0.8), (0.05, 0.69, 0.71), (0.05, 0.0, 0.69)] {
            outlines.push(vec![
                point(x, top),
                point(x + w, top),
                point(x + w, foot),
                point(x, foot),
            ]);
        }
        outlines.push(vec![
            point(x, 1.0),
            point(x + 0.05, 1.0),
            point(x + 0.02, 0.69),
        ]);
    }
    let zones: Vec<sw_track::report::ZoneRule> = outlines
        .into_iter()
        .enumerate()
        .map(|(n, points)| sw_track::report::ZoneRule {
            id: uuid::Uuid::from_u128(n as u128 + 1),
            polygon: sw_geom::Polygon::new(points).unwrap(),
            classes: vec![],
        })
        .collect();
    let dir = TempDir::new("area-and-zone");
    let units = units(&times(180 * SEC, None));
    let settings = CameraConfig {
        zones: zones.clone(),
        ..config("steady-2")
    };
    live_with(dir.path(), &units, settings, decoder);
    let reader = reader(dir.path());
    let (mut some, mut none) = (0, 0);
    for zone in zones {
        let list = |query: IncidentQuery| {
            let query = IncidentQuery {
                cameras: vec![CAMERA.into()],
                kinds: vec!["object".into()],
                ..query
            };
            reader.incidents(&query).unwrap().0
        };
        let by_zone = list(IncidentQuery {
            zones: vec![zone.id.hyphenated().to_string()],
            ..IncidentQuery::default()
        });
        let by_area = list(IncidentQuery {
            area: Some(sw_analysis_store::Area::new(zone.polygon)),
            ..IncidentQuery::default()
        });
        let ids = |found: &[sw_analysis_store::IncidentRecord]| -> Vec<uuid::Uuid> {
            found.iter().map(|r| r.row.uuid).collect()
        };
        assert_eq!(ids(&by_area), ids(&by_zone), "zone {}", zone.id);
        for event in &by_area {
            let track = reader.track(event.row.tracks[0]).unwrap().unwrap();
            let entered = track
                .zones
                .iter()
                .find(|z| z.0 == zone.id.hyphenated().to_string());
            let entered = entered.unwrap().1.max(event.row.activity_start_us);
            assert_eq!(event.area_us, Some(entered));
        }
        if by_area.is_empty() {
            none += 1;
        } else {
            some += 1;
        }
    }
    assert!(
        some >= 10 && none >= 10,
        "{some} with events, {none} without"
    );
}
