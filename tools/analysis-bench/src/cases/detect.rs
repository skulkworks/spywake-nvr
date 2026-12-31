//! The detector cases, on `CoreMlDetector`, each worker an OS thread with its own detector calling the
//! blocking `detect`, as the analysis runtime's workers do.
//!
//! - Throughput: `in_flight` workers (1 serial, 2 two in flight) run the public images back to back.
//! - Load: ten paced streams decoded by `VtDecoder`; each camera offers its newest picture at its share of `rate`
//!   analyses a second to the real `DetectorQueue` (routine tickets, stale after 1 s, as the runtime sets it), and
//!   two workers take tickets. As in the runtime, a job in the queue holds no picture: the picture waits in the
//!   camera's own pending slot under the job's key, a newer one replaces (and releases) it, and the worker that takes
//!   the job takes the picture from the slot and drops it as soon as `detect` returns. So a camera has at most three
//!   pictures alive (being decoded, pending, in detection), well inside its decoder's 8.

use super::Window;
use super::streams::{self, Paced};
use crate::report::{DecoderCounters, Measured, Source, Tickets};
use crate::stats::Summary;
use anyhow::{Context, Result, anyhow};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use sw_analysis::tiles::{self, TilePlacement};
use sw_cadence::{Absorb, DetectorQueue, QueueStats, Urgency};
use sw_vision::{CoreMlDetector, Decoder, Detector, Picture, VtDecoder};

/// Tickets older than this are discarded unrun.
const STALE_US: i64 = 1_000_000;
/// Untimed runs per detector before the window opens.
const WARM_UP: usize = 3;
/// Detection confidence floor applied by the class map, as the runtime's default `tracker.min_confidence`.
const MIN_CONFIDENCE: f32 = 0.15;

/// A loaded detector and what the results say about it.
struct Loaded {
    detector: CoreMlDetector,
    load_ms: f64,
}

fn load(package: &Path, compute: &str, warm: &Picture) -> Result<Loaded> {
    let t = Instant::now();
    let mut detector = CoreMlDetector::load(package, compute).context("cannot load the model")?;
    let load_ms = streams::ms_since(t);
    for _ in 0..WARM_UP {
        detector.detect(warm).context("warm-up detection failed")?;
    }
    Ok(Loaded { detector, load_ms })
}

fn model_details(loaded: &[Loaded]) -> serde_json::Value {
    let first = loaded.first().map(|l| &l.detector);
    json!({
        "model": first.map(|d| d.model().id()),
        "package_sha256": first.map(|d| d.model().package_sha256.clone()),
        "compute": first.map(|d| d.model().compute.clone()),
        "policy_listed": first.map(CoreMlDetector::policy_listed),
        "load_ms": loaded.iter().map(|l| l.load_ms).collect::<Vec<_>>(),
    })
}

/// The throughput case, set up: `in_flight` detectors loaded and warmed, the pictures made.
pub struct ThroughputCase {
    workers: Vec<Loaded>,
    pictures: Arc<Vec<Picture>>,
}

impl ThroughputCase {
    /// Loads `in_flight` detectors and makes the pictures.
    pub fn prepare(
        package: &Path,
        compute: &str,
        in_flight: usize,
        pictures: Vec<Picture>,
    ) -> Result<ThroughputCase> {
        let warm = pictures.first().cloned().context("no pictures")?;
        let workers = (0..in_flight.max(1))
            .map(|_| load(package, compute, &warm))
            .collect::<Result<Vec<_>>>()?;
        Ok(ThroughputCase {
            workers,
            pictures: Arc::new(pictures),
        })
    }

    /// Runs the pictures back to back on every worker for `seconds`.
    pub fn run(&mut self, seconds: f64) -> Result<Measured> {
        self.timed(seconds).map(|(_, measured)| measured)
    }

    /// As [`run`](Self::run), with every run's time in milliseconds.
    pub fn timed(&mut self, seconds: f64) -> Result<(Vec<f64>, Measured)> {
        let window = Window::start();
        let end = Instant::now() + Duration::from_secs_f64(seconds);
        let n = self.workers.len();
        let results: Vec<Result<(Vec<f64>, u64)>> = thread::scope(|scope| {
            let handles: Vec<_> = self
                .workers
                .iter_mut()
                .enumerate()
                .map(|(w, loaded)| {
                    let pictures = Arc::clone(&self.pictures);
                    scope.spawn(move || -> Result<(Vec<f64>, u64)> {
                        let mut times = Vec::new();
                        let mut boxes = 0u64;
                        let mut i = w * pictures.len() / n;
                        while Instant::now() < end {
                            let t = Instant::now();
                            let raw = loaded
                                .detector
                                .detect(&pictures[i % pictures.len()])
                                .context("detection failed")?;
                            boxes += loaded
                                .detector
                                .class_map()
                                .apply(&raw, MIN_CONFIDENCE)
                                .len() as u64;
                            times.push(streams::ms_since(t));
                            i += 1;
                        }
                        Ok((times, boxes))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow!("a worker panicked")))
                })
                .collect()
        });
        let mut times = Vec::new();
        let mut boxes = 0;
        for r in results {
            let (t, b) = r?;
            times.extend(t);
            boxes += b;
        }
        let mut m = window.finish();
        let runs = times.len();
        m.ready_age_ms = Some(Summary::of(&times));
        m.compute_units_requested = self
            .workers
            .first()
            .map(|l| l.detector.compute_units().to_string());
        let mut details = model_details(&self.workers);
        details["in_flight"] = json!(n);
        details["images"] = json!(self.pictures.len());
        details["runs"] = json!(runs);
        details["runs_per_s"] = json!(runs as f64 / m.measured_s);
        details["boxes_per_run"] = json!(boxes as f64 / runs.max(1) as f64);
        m.details = details;
        Ok((times, m))
    }
}

/// A ticket in the queue: only the key of its picture in the camera's pending slot.
struct Job {
    key: u64,
}

impl Absorb for Job {
    fn absorb(&mut self, _older: Job) {
        // The older job's picture was already replaced (and released) in the camera's pending slot.
    }
}

/// A camera's newest offered picture, with its job key and when the picture was due.
type Pending = Mutex<Option<(u64, Offered, Instant)>>;

/// A picture offered for detection, with its native picture when the case cuts tiles from it.
struct Offered {
    picture: Picture,
    native: Option<Picture>,
}

fn take_pending(slot: &Pending, key: u64) -> Option<(Offered, Instant)> {
    let mut pending = slot.lock().unwrap_or_else(PoisonError::into_inner);
    match pending.as_ref() {
        Some((k, _, _)) if *k == key => pending.take().map(|(_, p, due)| (p, due)),
        _ => None,
    }
}

fn put_pending(slot: &Pending, key: u64, picture: Offered, due: Instant) {
    let old = slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace((key, picture, due));
    drop(old);
}

/// The load case, set up.
pub struct LoadCase {
    workers: Vec<Loaded>,
    streams: Vec<(String, Arc<crate::mp4::Clip>)>,
    rate: u32,
    /// Native tiles in each run; the native picture is kept from decoding only when above 0.
    tiles: u8,
    /// Decoders kept until the process exits, so their helpers are still there for the last sample.
    keep: Vec<VtDecoder>,
}

struct WorkerOut {
    ages: Vec<f64>,
    runs: u64,
    unwanted: u64,
    errors: u64,
    tile_calls: u64,
    full_us: u64,
    tile_us: u64,
}

impl LoadCase {
    /// Loads two detectors and reads the clips.
    pub fn prepare(
        package: &Path,
        compute: &str,
        rate: u32,
        sources: &[Source],
        warm: &Picture,
        tiles: u8,
    ) -> Result<LoadCase> {
        let workers = (0..2)
            .map(|_| load(package, compute, warm))
            .collect::<Result<Vec<_>>>()?;
        let streams = streams::load(sources)?;
        let keep = streams
            .iter()
            .map(|(_, c)| super::decode::warmed(c))
            .collect::<Result<_>>()?;
        Ok(LoadCase {
            workers,
            streams,
            rate: rate.max(1),
            tiles,
            keep,
        })
    }

    /// Offers `rate` analyses a second across the cameras for `seconds`.
    pub fn run(&mut self, seconds: f64) -> Result<Measured> {
        let cameras = self.streams.len();
        let queue: Arc<DetectorQueue<Job>> = Arc::new(DetectorQueue::new(cameras, STALE_US));
        let slots: Arc<Vec<Pending>> = Arc::new((0..cameras).map(|_| Mutex::new(None)).collect());
        let stop = Arc::new(AtomicBool::new(false));
        let start = Instant::now() + Duration::from_millis(20);
        let end = start + Duration::from_secs_f64(seconds);
        // The queue's clock counts from `start`, as the pictures' times do (0 before it), so a ticket ages from its
        // picture's time.
        let now_us = move || {
            i64::try_from(Instant::now().saturating_duration_since(start).as_micros())
                .unwrap_or(i64::MAX)
        };
        // Each camera offers one picture every `period_us`, the cameras staggered across one period.
        let period_us = 1_000_000 * cameras as i64 / i64::from(self.rate);
        let offered = Arc::new(AtomicU64::new(0));
        let tiles = self.tiles;
        let (cams, works, mut m) = thread::scope(|scope| {
            let workers: Vec<_> = self
                .workers
                .iter_mut()
                .map(|loaded| {
                    let (queue, slots, stop) =
                        (Arc::clone(&queue), Arc::clone(&slots), Arc::clone(&stop));
                    scope.spawn(move || {
                        worker(&mut loaded.detector, &queue, &slots, &stop, &now_us, tiles)
                    })
                })
                .collect();
            let decoders = std::mem::take(&mut self.keep);
            let camera_threads: Vec<_> = self
                .streams
                .iter()
                .zip(decoders)
                .enumerate()
                .map(|(i, ((label, clip), decoder))| {
                    let (queue, slots, offered) =
                        (Arc::clone(&queue), Arc::clone(&slots), Arc::clone(&offered));
                    let clip = Arc::clone(clip);
                    let label = label.clone();
                    scope.spawn(move || {
                        camera(
                            i, label, clip, decoder, start, end, cameras, period_us, &queue,
                            &slots, &offered, tiles,
                        )
                    })
                })
                .collect();
            // The threads are running; the window opens when the first picture is due and closes at `end`, before
            // the queue is closed and the workers finish what they hold.
            let window = Window::open_at(start);
            let cams: Vec<_> = camera_threads
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow!("a camera thread panicked")))
                })
                .collect();
            super::sleep_until(end);
            let m = window.finish();
            // Cameras done: close the queue, so the workers hand back what is pending and stop.
            queue.close();
            stop.store(true, Ordering::Release);
            let works: Vec<_> = workers
                .into_iter()
                .map(|h| h.join().map_err(|_| anyhow!("a worker panicked")))
                .collect();
            (cams, works, m)
        });
        let mut decoders = Vec::new();
        let mut decode_us = 0u64;
        let mut first_error = None;
        for c in cams {
            match c {
                Ok((decoder, counters, us)) => {
                    decode_us += us;
                    decoders.push(counters);
                    self.keep.push(decoder);
                }
                Err(e) => first_error = first_error.or(Some(e)),
            }
        }
        let mut ages = Vec::new();
        let (mut runs, mut unwanted, mut errors) = (0, 0, 0);
        let (mut tile_calls, mut full_us, mut tile_us) = (0u64, 0u64, 0u64);
        for w in works {
            match w {
                Ok(out) => {
                    ages.extend(out.ages);
                    runs += out.runs;
                    unwanted += out.unwanted;
                    errors += out.errors;
                    tile_calls += out.tile_calls;
                    full_us += out.full_us;
                    tile_us += out.tile_us;
                }
                Err(e) => first_error = first_error.or(Some(e)),
            }
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        // A worker that left before seeing the close never drained the queue: drain it here, so every ticket still
        // pending is counted as closed at the end.
        let _ = queue.next(0);
        // Every slot is empty by now: the workers drained the closed queue. Anything left is released here.
        for slot in slots.iter() {
            drop(slot.lock().unwrap_or_else(PoisonError::into_inner).take());
        }
        m.tickets = Some(tickets(&queue.stats(), unwanted));
        m.ready_age_ms = Some(Summary::of(&ages));
        m.compute_units_requested = self
            .workers
            .first()
            .map(|l| l.detector.compute_units().to_string());
        let pictures: u64 = decoders.iter().map(|d| d.pictures).sum();
        let mut details = model_details(&self.workers);
        details["cameras"] = json!(cameras);
        details["workers"] = json!(self.workers.len());
        details["offered_per_s"] = json!(self.rate);
        details["offered_per_s_measured"] =
            json!(offered.load(Ordering::Relaxed) as f64 / m.measured_s);
        details["runs"] = json!(runs);
        details["runs_per_s"] = json!(runs as f64 / m.measured_s);
        details["pictures_decoded"] = json!(pictures);
        details["detector_errors"] = json!(errors);
        // What one camera costs: detector time and decode time, in milliseconds a second. Decode time is how long the
        // blocking decode calls took, so it includes waiting for the media engine when streams share it.
        let per_camera_s = 1000.0 * cameras.max(1) as f64 * m.measured_s;
        details["tiles"] = json!(tiles);
        details["tile_calls"] = json!(tile_calls);
        details["detector_ms_per_run"] =
            json!((full_us + tile_us) as f64 / 1000.0 / runs.max(1) as f64);
        details["detector_ms_per_camera_per_s"] = json!((full_us + tile_us) as f64 / per_camera_s);
        details["decode_ms_per_picture"] =
            json!(decode_us as f64 / 1000.0 / pictures.max(1) as f64);
        details["decode_ms_per_camera_per_s"] = json!(decode_us as f64 / per_camera_s);
        m.details = details;
        m.decoders = decoders;
        Ok(m)
    }
}

/// The case's ticket counts: the queue's, less the jobs a worker took but found replaced (`unwanted`), which count
/// as discarded; tickets closed at the end are reported apart from the discards.
fn tickets(s: &QueueStats, unwanted: u64) -> Tickets {
    let unwanted = unwanted.min(s.taken);
    Tickets {
        offered: s.offered,
        taken: s.taken - unwanted,
        replaced: s.replaced,
        replaced_after_take: unwanted,
        stale_urgent: s.stale_urgent,
        stale_routine: s.stale_routine,
        closed_at_end: s.closed,
        promoted: s.promoted,
        discarded: s.replaced + unwanted + s.stale_urgent + s.stale_routine,
    }
}

/// `count` tiles in the corners of `native`: the product places them by what moves, which costs the detector the same.
fn corners(native: &Picture, count: u8) -> Vec<TilePlacement> {
    let (native_width, native_height) = (native.width(), native.height());
    let width = tiles::TILE_SIDE.min(native_width) & !1;
    let height = tiles::TILE_SIDE.min(native_height) & !1;
    let (right, bottom) = ((native_width - width) & !1, (native_height - height) & !1);
    [(0, 0), (right, bottom), (right, 0), (0, bottom)]
        .into_iter()
        .take(usize::from(count))
        .map(|(x, y)| TilePlacement {
            x,
            y,
            width,
            height,
            native_width,
            native_height,
            spare: false,
        })
        .collect()
}

fn micros_since(from: Instant) -> u64 {
    u64::try_from(from.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[allow(clippy::too_many_arguments)]
fn camera(
    index: usize,
    source: String,
    clip: Arc<crate::mp4::Clip>,
    mut decoder: VtDecoder,
    start: Instant,
    end: Instant,
    cameras: usize,
    period_us: i64,
    queue: &DetectorQueue<Job>,
    slots: &[Pending],
    offered: &AtomicU64,
    tiles: u8,
) -> Result<(VtDecoder, DecoderCounters, u64)> {
    let pool_full = decoder.pool_full_counter();
    let mut paced = Paced::new(clip, start, index, cameras);
    let mut counters = DecoderCounters {
        stream: format!("stream-{}", index + 1),
        source,
        ..DecoderCounters::default()
    };
    let mut next_offer = period_us * index as i64 / cameras as i64;
    let mut key = 0u64;
    let mut decode_us = 0u64;
    while let Some(due) = paced.next(end) {
        let started = Instant::now();
        let decoded = if tiles > 0 {
            decoder.decode_with_native(&due.unit)
        } else {
            decoder.decode(&due.unit).map(|p| p.map(|p| (p, None)))
        };
        decode_us += micros_since(started);
        let (picture, native) = match decoded {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(_) => {
                counters.errors += 1;
                continue;
            }
        };
        counters.pictures += 1;
        let at_us = due.unit.wall_us;
        if at_us < next_offer {
            continue;
        }
        while next_offer <= at_us {
            next_offer += period_us;
        }
        key += 1;
        // The picture first, then the ticket: a worker that takes the ticket finds its picture.
        put_pending(&slots[index], key, Offered { picture, native }, due.due);
        offered.fetch_add(1, Ordering::Relaxed);
        if queue
            .offer(index, at_us, Urgency::Routine, Job { key })
            .is_some()
        {
            drop(take_pending(&slots[index], key));
        }
    }
    counters.pool_full_counter = pool_full.load(Ordering::Relaxed);
    Ok((decoder, counters, decode_us))
}

fn worker(
    detector: &mut CoreMlDetector,
    queue: &DetectorQueue<Job>,
    slots: &[Pending],
    stop: &AtomicBool,
    now_us: &dyn Fn() -> i64,
    count: u8,
) -> WorkerOut {
    let mut out = WorkerOut {
        ages: Vec::new(),
        runs: 0,
        unwanted: 0,
        errors: 0,
        tile_calls: 0,
        full_us: 0,
        tile_us: 0,
    };
    let classes = detector.class_map().clone();
    loop {
        let next = queue.next_wait(now_us, Duration::from_millis(50));
        for d in next.discarded {
            if let Some(slot) = slots.get(d.camera) {
                drop(take_pending(slot, d.job.key));
            }
        }
        match next.job {
            Some(taken) => {
                let picked = slots
                    .get(taken.camera)
                    .and_then(|slot| take_pending(slot, taken.job.key));
                match picked {
                    Some((Offered { picture, native }, due)) => {
                        // As the runtime's worker: the tiles hold the native picture's buffer until the run is over.
                        let crops = native.map_or_else(Vec::new, |native| {
                            tiles::cut(&native, &corners(&native, count))
                        });
                        let run =
                            tiles::detect(detector, &picture, &crops, &classes, MIN_CONFIDENCE);
                        drop((picture, crops));
                        out.tile_calls += run.tile_calls;
                        out.full_us += run.full_time_us;
                        out.tile_us += run.tile_time_us;
                        match run.result {
                            Ok(raw) => {
                                let _ = classes.apply(&raw, MIN_CONFIDENCE);
                                out.ages.push(streams::ms_since(due));
                                out.runs += 1;
                            }
                            Err(_) => out.errors += 1,
                        }
                    }
                    // A newer ticket replaced this one between the queue and the slot: it runs next instead.
                    None => out.unwanted += 1,
                }
                queue.done(taken.camera);
            }
            None if stop.load(Ordering::Acquire) => break,
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_tickets_are_apart_from_discards_and_replaced_jobs_are_not_taken() {
        let stats = QueueStats {
            offered: 100,
            replaced: 3,
            crowded_out: 3,
            taken: 90,
            stale_urgent: 0,
            stale_routine: 2,
            closed: 5,
            promoted: 1,
        };
        let t = tickets(&stats, 4);
        assert_eq!((t.taken, t.replaced_after_take), (86, 4));
        assert_eq!(t.closed_at_end, 5);
        assert_eq!(t.discarded, 3 + 4 + 2);
        assert_eq!(t.offered, t.taken + t.discarded + t.closed_at_end);
    }
}
