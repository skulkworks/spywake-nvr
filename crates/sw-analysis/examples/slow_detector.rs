//! Plays recorded cameras through the camera step, the detector queue and the pace as the server joins them, against a
//! detector that takes a given time for each look, to measure what a server names when its detector can't keep up
//! Time is virtual, so 24 minutes of five cameras take about half a minute and a run
//! repeats exactly.
//!
//! ```text
//! cargo run --release -p sw-analysis --example slow_detector -- looks PACKAGE OUT.jsonl FILE.mp4...
//! cargo run --release -p sw-analysis --example slow_detector -- play LOOK_MS WORKERS FASTER FROM_S TO_S NAME=LOOKS.jsonl=FOLDER[=LATER_S]...
//! ```
//!
//! `looks` takes one camera's sub-stream recordings in time order and writes what the detector finds on the first picture
//! of a tenth of a second, the only ones a look is ever asked for on, one JSON line each: every one while something moves and
//! for 10 s after, and two a second otherwise, which stand for the ones between. `play` takes those files with
//! the folders of the same recordings, plays the pictures between two times (Unix seconds) and prints JSON lines:
//! `look` for every look (its camera, picture time, cause, delay, what was found and the tracks sent then), `event` for
//! everything that would be an event, and at last `sum`. The settings are the server's defaults with no masks and no
//! zones; `play-zones` has two, the lower half and the left half of the picture, and prints a `zone` line for each entry.
//! LATER_S plays a camera that many seconds later than it was (earlier when negative), to have several busy at once. FASTER plays only every that many pictures, that much closer together: 2 has everybody pass at double speed (1 as
//! it was). LOOK_MS may be MS~SEED, for looks that take up to 15% more or less, by chance that repeats with the seed. On Linux `SPYWAKE_LIB_DIR` names the folder of ONNX Runtime. Nothing leaves the computer.
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead as _, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, sync_channel};

use serde_json::{Value, json};
use sw_analysis::{CameraConfig, CameraStep};
use sw_cadence::{
    Absorb, DetectorQueue, FULL_PACE_US, Load, Pace, QUIET_WAIT_US, Schedule, Taken, Ticket,
    Urgency, tick,
};
use sw_geom::{CellMask, ClassCode, Point, Polygon, Rect, Us};
use sw_incident::IncidentEvent;
use sw_track::{Lifecycle, ReportSettings, RiderSettings, TrackerSettings, ZoneRule};
use sw_vision::{ClassMap, Decoder, Detector, Picture};

mod recording;

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;
type Found = Vec<(Rect, f32, ClassCode)>;

const SEC: Us = 1_000_000;
/// The server's default `min_confidence` and `strong_confidence`.
const MIN: f32 = 0.15;
const STRONG: f32 = 0.35;
/// The runtime's `STALE_US`.
const STALE_US: Us = SEC;
/// From a picture's time to its being decoded.
const DECODED_US: Us = 10_000;

fn main() -> Fallible<()> {
    // SAFETY: nothing has been started yet, so this is the only thread.
    #[cfg(target_os = "linux")]
    unsafe {
        sw_vision::linux::silence_onnx_runtime()
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match &args[..] {
        #[cfg(target_os = "linux")]
        [trial, package, precision] if trial == "--detector-trial" => {
            let precision = sw_vision::linux::Precision::parse(precision).ok_or("fp16 or fp32")?;
            sw_vision::linux::run_trial(Path::new(package), precision);
            Ok(())
        }
        [mode, package, out, files @ ..] if mode == "looks" => looks(package, out, files),
        [mode, look_ms, workers, faster, from_s, to_s, cameras @ ..]
            if mode == "play" || mode == "play-zones" =>
        {
            play(
                mode == "play-zones",
                LookTime::parse(look_ms)?,
                workers.parse()?,
                faster.parse()?,
                from_s.parse::<Us>()? * SEC..to_s.parse::<Us>()? * SEC,
                cameras,
            )
        }
        _ => Err("see the top of slow_detector.rs for how to call it".into()),
    }
}

#[cfg(target_os = "macos")]
fn load(package: &Path) -> Fallible<(Box<dyn Detector>, ClassMap)> {
    let detector = sw_vision::CoreMlDetector::load(package, "gpu")?;
    let classes = detector.class_map().clone();
    Ok((Box::new(detector), classes))
}

#[cfg(target_os = "macos")]
fn decoder() -> Fallible<Box<dyn Decoder>> {
    Ok(Box::new(sw_vision::VtDecoder::new(None)?))
}

#[cfg(target_os = "linux")]
fn load(package: &Path) -> Fallible<(Box<dyn Detector>, ClassMap)> {
    let detector = sw_vision::OnnxDetector::load(package, "gpu", &|package, precision| {
        let mut command = std::process::Command::new("/proc/self/exe");
        command.arg("--detector-trial").arg(package);
        command.arg(precision.name());
        command
    })?;
    let classes = detector.class_map().clone();
    Ok((Box::new(detector), classes))
}

#[cfg(target_os = "linux")]
fn decoder() -> Fallible<Box<dyn Decoder>> {
    Ok(Box::new(sw_vision::LinuxDecoder::new(None)?))
}

/// The pictures of `files`, decoded on a thread of their own, each at its time.
fn pictures(files: Vec<PathBuf>) -> Receiver<(Us, Picture)> {
    let (tx, rx) = sync_channel(4);
    std::thread::spawn(move || {
        let run = || -> Fallible<()> {
            let mut decoder = decoder()?;
            for file in files {
                for unit in recording::units(&file)? {
                    match decoder.decode(&unit) {
                        Ok(Some(picture)) => tx.send((unit.wall_us, picture))?,
                        Ok(None) => return Err("a picture was dropped".into()),
                        Err(_) => decoder.reset(),
                    }
                }
            }
            Ok(())
        };
        // A reader that has seen enough hangs up, which ends this too.
        if let Err(e) = run() {
            eprintln!("decoding ended: {e}");
        }
    });
    rx
}

fn looks(package: &str, out: &str, files: &[String]) -> Fallible<()> {
    let (mut detector, classes) = load(Path::new(package))?;
    let mut out = BufWriter::new(std::fs::File::create(out)?);
    let mut step = CameraStep::new(config(0, 1)?)?;
    let (mut last, mut busy_until) = (i64::MIN, Us::MIN);
    for (at_us, picture) in pictures(files.iter().map(PathBuf::from).collect()) {
        let seen = picture.with_luma(|data, width, height, stride| {
            let luma = sw_motion::Luma {
                data,
                width,
                height,
                stride,
            };
            step.picture(at_us, luma, &mut uuid::Uuid::nil)
        })?;
        if !seen.motion.regions.is_empty() {
            busy_until = at_us + 10 * SEC;
        }
        if tick(at_us) <= last || at_us > busy_until && tick(at_us) / 5 == last / 5 {
            continue;
        }
        last = tick(at_us);
        let found: Vec<Value> = classes
            .apply(&detector.detect(&picture)?, MIN)
            .into_iter()
            .map(|(r, confidence, class)| json!([class, confidence, r.x, r.y, r.w, r.h]))
            .collect();
        writeln!(out, "{}", json!([at_us, found]))?;
    }
    Ok(out.flush()?)
}

fn read_looks(path: &str) -> Fallible<BTreeMap<Us, Found>> {
    let mut all = BTreeMap::new();
    for line in std::io::BufReader::new(std::fs::File::open(path)?).lines() {
        type Row = (ClassCode, f32, f32, f32, f32, f32);
        let (at_us, rows): (Us, Vec<Row>) = serde_json::from_str(&line?)?;
        let found = rows
            .into_iter()
            .map(|(class, confidence, x, y, w, h)| (Rect { x, y, w, h }, confidence, class));
        all.insert(at_us, found.collect());
    }
    Ok(all)
}

fn config(camera_index: usize, cameras: usize) -> Fallible<CameraConfig> {
    Ok(CameraConfig {
        camera_index,
        cameras,
        schedule: Schedule::named("steady-1")?,
        aspect: 16.0 / 9.0,
        motion: sw_motion::MotionParams {
            clutter: sw_motion::Clutter::Normal,
            ..Default::default()
        },
        motion_mask: CellMask::empty(sw_motion::GRID_W, sw_motion::GRID_H),
        detection_masks: Vec::new(),
        zones: Vec::new(),
        tracker: TrackerSettings {
            min_confidence: MIN,
            strong: STRONG,
            ..TrackerSettings::default()
        },
        riders: RiderSettings::default(),
        report: ReportSettings::default(),
        incidents: sw_incident::IncidentSettings {
            pre_roll_us: 5 * SEC,
            post_roll_us: 10 * SEC,
            max_len_us: 1_800 * SEC,
            motion_gap_us: 3 * SEC,
            motion_min_us: 2 * SEC,
            motion_max_us: 600 * SEC,
            activity_hold_us: 2 * SEC,
            motion_records: true,
            record_classes: sw_incident::RecordClasses::ANY,
        },
        snapshot: sw_incident::SnapshotPolicy::default(),
        preview: None,
        left_zones: Vec::new(),
        left_params: sw_motion::LeftObjectParams::default(),
        saved_left_states: Vec::new(),
        tiles: 0,
    })
}

/// The lower half and the left half of the picture.
fn halves() -> Fallible<Vec<ZoneRule>> {
    [(1, 0.0, 0.5, 1.0), (2, 0.0, 0.0, 0.5)]
        .map(|(id, x, y, right)| {
            let corners = [(x, y), (right, y), (right, 1.0), (x, 1.0)];
            Ok(ZoneRule {
                id: uuid::Uuid::from_u128(id),
                polygon: Polygon::new(corners.map(|(x, y)| Point { x, y }).to_vec())?,
                classes: Vec::new(),
            })
        })
        .into_iter()
        .collect()
}

/// How long the detector takes for a look.
struct LookTime {
    us: Us,
    /// The state of the chance it varies by; 0 for none.
    chance: u64,
}

impl LookTime {
    fn parse(text: &str) -> Fallible<LookTime> {
        let (ms, seed) = text.split_once('~').unwrap_or((text, "0"));
        Ok(LookTime {
            us: ms.parse::<Us>()? * 1_000,
            chance: seed.parse()?,
        })
    }

    fn next(&mut self) -> Us {
        if self.chance == 0 {
            return self.us;
        }
        // Xorshift, which needs nothing and repeats.
        self.chance ^= self.chance << 13;
        self.chance ^= self.chance >> 7;
        self.chance ^= self.chance << 17;
        self.us * (850 + (self.chance >> 20) as Us % 301) / 1_000
    }
}

struct Job(Ticket);

impl Absorb for Job {
    fn absorb(&mut self, older: Self) {
        self.0.absorb(older.0);
    }
}

struct Camera {
    name: String,
    step: CameraStep,
    /// By the time each was played at.
    found: BTreeMap<Us, Found>,
    looks: u64,
}

/// The server's part around the camera steps: the queue, the workers and the pace.
struct Server {
    cameras: Vec<Camera>,
    queue: DetectorQueue<Job>,
    pace: Pace,
    held: u64,
    /// What each worker is at, and when it will be done.
    workers: Vec<Option<(Us, Taken<Job>)>>,
    look: LookTime,
    ids: u128,
    delays: Vec<Us>,
}

impl Server {
    /// Gives idle workers what waits at `now_us`.
    fn hand_out(&mut self, now_us: Us) {
        for worker in self.workers.iter_mut().filter(|w| w.is_none()) {
            let next = self.queue.next(now_us);
            for stale in next.discarded {
                self.cameras[stale.camera].step.discarded(&stale.job.0);
            }
            *worker = next.job.map(|job| (now_us + self.look.next(), job));
        }
    }

    /// Lets the workers go on until `to_us`.
    fn work(&mut self, to_us: Us) {
        loop {
            let due = |w: &Option<(Us, _)>| w.as_ref().map(|(done, _)| *done);
            let first = self.workers.iter().filter_map(due).min();
            let Some(now_us) = first.filter(|&done| done <= to_us) else {
                return;
            };
            for n in 0..self.workers.len() {
                if due(&self.workers[n]) == Some(now_us)
                    && let Some((_, taken)) = self.workers[n].take()
                {
                    self.finish(now_us, taken);
                }
            }
            self.hand_out(now_us);
        }
    }

    fn finish(&mut self, now_us: Us, taken: Taken<Job>) {
        let camera = &mut self.cameras[taken.camera];
        let ticket = taken.job.0;
        let known = camera
            .found
            .range(ticket.at_us - SEC / 2..=ticket.at_us)
            .next_back();
        let found = known.map(|(_, found)| found.clone()).unwrap_or_default();
        let boxes: Vec<Value> = found
            .iter()
            .map(|(r, c, class)| json!([class, c, r.x, r.y, r.w, r.h]))
            .collect();
        let ids = &mut self.ids;
        let mut new_id = || {
            *ids += 1;
            uuid::Uuid::from_u128(*ids)
        };
        let out = camera.step.detections(&ticket, found, &mut new_id);
        self.queue.done(taken.camera);
        camera.looks += 1;
        self.delays.push(now_us - ticket.at_us);
        let sent: Vec<Value> = camera
            .step
            .live_tracks()
            .iter()
            .map(|t| {
                json!([
                    t.id.as_u128() as u64,
                    t.class,
                    t.confirmed_us.is_some(),
                    t.moved_us.is_some(),
                    t.last_us == ticket.at_us,
                    [t.last_rect.x, t.last_rect.y, t.last_rect.w, t.last_rect.h]
                ])
            })
            .collect();
        println!(
            "{}",
            json!({"look": camera.name, "at_us": ticket.at_us, "cause": format!("{:?}", ticket.cause),
                "pace_ms": ticket.pace_us / 1_000, "delay_ms": (now_us - ticket.at_us) / 1_000,
                "moving": ticket.regions.len(), "found": boxes, "sent": sent})
        );
        tell(&camera.name, &out.incidents);
        for change in &out.report.lifecycle {
            let Lifecycle::Ended(t) = change else {
                continue;
            };
            for (zone, at_us) in &t.zones {
                println!(
                    "{}",
                    json!({"zone": camera.name, "track": t.id.as_u128() as u64, "class": t.class,
                        "start_us": t.start_us, "which": zone.as_u128() as u64, "at_us": at_us})
                );
            }
        }
    }

    fn picture(&mut self, camera: usize, at_us: Us, picture: &Picture) -> Fallible<()> {
        let now_us = at_us + DECODED_US;
        self.work(now_us);
        let ids = &mut self.ids;
        let mut new_id = || {
            *ids += 1;
            uuid::Uuid::from_u128(*ids)
        };
        let cam = &mut self.cameras[camera];
        cam.step.set_pace(self.pace.interval_us());
        let out = picture.with_luma(|data, width, height, stride| {
            let luma = sw_motion::Luma {
                data,
                width,
                height,
                stride,
            };
            cam.step.picture(at_us, luma, &mut new_id)
        })?;
        tell(&cam.name, &out.step.incidents);
        self.held += u64::from(out.held);
        if let Some(ticket) = out.ticket {
            let urgency = if ticket.urgent() {
                Urgency::Urgent
            } else {
                Urgency::Routine
            };
            if self
                .queue
                .offer(camera, at_us, urgency, Job(ticket))
                .is_some()
            {
                return Err("the queue refused a job".into());
            }
        }
        self.hand_out(now_us);
        let load = Load::new(&self.queue.stats(), self.held);
        if self.pace.observe(now_us, load) {
            let slowed = self.pace.slowed();
            self.queue.set_patience(slowed.then_some(QUIET_WAIT_US));
        }
        Ok(())
    }
}

/// Prints the events in `events`: what opened, changed or closed, and movement nothing was seen in.
fn tell(camera: &str, events: &[IncidentEvent]) {
    for event in events {
        let (IncidentEvent::Opened(s)
        | IncidentEvent::Changed(s)
        | IncidentEvent::Closed(s)
        | IncidentEvent::Motion(s)) = event
        else {
            continue;
        };
        println!(
            "{}",
            json!({"event": camera, "id": s.id.as_u128() as u64, "kind": format!("{:?}", s.kind), "classes": s.classes,
                "start_us": s.activity_start_us, "end_us": s.activity_end_us, "closed": s.close.is_some(),
                "looked": s.detector_ran})
        );
    }
}

fn play(
    zones: bool,
    look: LookTime,
    workers: usize,
    faster: Us,
    span: std::ops::Range<Us>,
    cameras: &[String],
) -> Fallible<()> {
    let mut server = Server {
        cameras: Vec::new(),
        queue: DetectorQueue::new(cameras.len(), STALE_US),
        pace: Pace::new(),
        held: 0,
        workers: (0..workers).map(|_| None).collect(),
        look,
        ids: 0,
        delays: Vec::new(),
    };
    let played = |at_us: Us| span.start + (at_us - span.start) / faster;
    let mut streams = Vec::new();
    for (n, camera) in cameras.iter().enumerate() {
        let (name, looks, folder, later) = match camera.split('=').collect::<Vec<_>>()[..] {
            [name, looks, folder] => (name, looks, folder, 0),
            [name, looks, folder, later] => (name, looks, folder, later.parse::<Us>()? * SEC),
            _ => return Err("a camera is NAME=LOOKS.jsonl=FOLDER[=LATER_S]".into()),
        };
        // A file is named by the time it begins; one holds a minute.
        let begins = |p: &PathBuf| -> Option<Us> {
            p.file_name()?.to_str()?.split_once('_')?.0.parse().ok()
        };
        let mut files: Vec<PathBuf> = std::fs::read_dir(folder)?
            .map(|f| f.map(|f| f.path()))
            .collect::<Result<_, _>>()?;
        files.retain(|f| {
            begins(f).is_some_and(|b| b + later < span.end && b + later > span.start - 90 * SEC)
        });
        files.sort();
        let mut pictures = pictures(files)
            .into_iter()
            .map(move |(at_us, picture)| (at_us + later, picture));
        streams.push((pictures.next(), pictures));
        server.cameras.push(Camera {
            name: name.to_owned(),
            step: CameraStep::new(CameraConfig {
                zones: if zones { halves()? } else { Vec::new() },
                ..config(n, cameras.len())?
            })?,
            found: read_looks(looks)?
                .into_iter()
                .map(|(at_us, found)| (played(at_us + later), found))
                .collect(),
            looks: 0,
        });
    }
    let (mut slowed_us, mut last_us) = (0, span.start);
    loop {
        let next = streams
            .iter()
            .enumerate()
            .filter_map(|(n, (next, _))| Some((next.as_ref()?.0, n)))
            .min();
        let Some((at_us, n)) = next.filter(|(at_us, _)| *at_us < span.end) else {
            break;
        };
        let (next, rest) = &mut streams[n];
        let picture = std::mem::replace(next, rest.nth(faster as usize - 1));
        if let Some((_, picture)) = picture
            && at_us >= span.start
        {
            let at_us = played(at_us);
            server.picture(n, at_us, &picture)?;
            if server.pace.interval_us() > FULL_PACE_US {
                slowed_us += at_us - last_us;
            }
            last_us = at_us;
        }
    }
    server.work(Us::MAX - SEC);
    for camera in &mut server.cameras {
        let out = camera.step.end(last_us, sw_track::EndReason::ServerRestart);
        tell(&camera.name, &out.incidents);
    }
    server.delays.sort_unstable();
    let p95 = server.delays.get(server.delays.len() * 95 / 100);
    let looks: HashMap<&str, u64> = server
        .cameras
        .iter()
        .map(|c| (c.name.as_str(), c.looks))
        .collect();
    let load = Load::new(&server.queue.stats(), server.held);
    println!(
        "{}",
        json!({"sum": looks, "asked": load.offered + load.held, "held": load.held, "lost": load.lost, "seconds": (last_us - span.start) / SEC, "slowed_s": slowed_us / SEC,
            "delay_p95_ms": p95.map(|d| d / 1_000)})
    );
    Ok(())
}
