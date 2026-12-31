//! A detector worker: one OS thread calling the blocking `detect`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;

use sw_cadence::{FULL_PACE_US, Taken, Urgency};
use sw_vision::{RawDetection, VisionError};
use uuid::Uuid;

use crate::tiles;

use super::{
    DetectorFactory, Discard, IDLE, Job, JobPicture, LoadedDetector, POLL, Shared, TILES_LATE_US,
    add, bump,
};

/// Calls the factory and reads the loaded model's id; a panic in either is a load error, so a broken model package
/// never ends the worker (nor leaves a retry it claimed unanswered).
fn load(factory: &DetectorFactory) -> Result<(LoadedDetector, String), VisionError> {
    catch_unwind(AssertUnwindSafe(|| {
        let detector = factory()?;
        let model = detector.detector.model().id();
        Ok((detector, model))
    }))
    .unwrap_or_else(|_| {
        Err(VisionError::NotLoaded(
            "the model's load panicked".to_string(),
        ))
    })
}

/// How a run ended: detections, an error, or a panic (the detector is not to be trusted after one).
enum Run {
    Done(Result<Vec<RawDetection>, VisionError>),
    Panicked,
}

/// Takes tickets from the queue until shutdown, loading (and after a failure, retrying) the detector.
pub(crate) fn run(shared: &Shared) {
    let mut loaded: Option<(LoadedDetector, u64, u64)> = None;
    while !shared.stopping() {
        if !shared.needs_detector() {
            let seen = shared.wake_seq();
            if loaded.take().is_some() {
                shared.detector_let_go();
            }
            // Looked at again: the last camera may have come to need one meanwhile.
            if !shared.needs_detector() {
                shared.wait_wake(seen, IDLE);
            }
            continue;
        }
        let now = shared.now();
        let (failed, generation, epoch, factory) = shared.detector_view();
        if failed {
            loaded = None;
            if let Some((factory, at_generation, at_epoch)) = shared.claim_retry(now) {
                match load(&factory) {
                    Ok((detector, model)) => {
                        if let Some(new_generation) = shared.recovered(at_generation, model) {
                            loaded = Some((detector, new_generation, at_epoch));
                        }
                    }
                    Err(e) => shared.retry_failed(at_generation, shared.now(), &e),
                }
            }
        } else if loaded.as_ref().map(|(_, g, _)| *g) != Some(generation) {
            loaded = None;
            match load(&factory) {
                Ok((detector, model)) => {
                    if !shared.detector_loaded(generation, model) {
                        // Overtaken by a model change (or a failure) during the load: no job runs with it; load
                        // the current model at once.
                        continue;
                    }
                    loaded = Some((detector, generation, epoch));
                }
                // A model change while loading leaves this failure to the new model's own load.
                Err(e) => shared.fail_detector(generation, &format!("load error: {e}")),
            }
        }
        // `next`, not `next_wait`, with our own wake condvar. A job in the queue holds no picture (it waits in the
        // camera's pending slot), so a stale job handed back costs no picture however long it is kept here.
        let seen = shared.wake_seq();
        let now = shared.now();
        let next = shared.queue.next(now);
        #[cfg(test)]
        {
            let hold = shared.hold_after_next_us.load(Ordering::Relaxed);
            if hold > 0 && !next.discarded.is_empty() {
                std::thread::sleep(std::time::Duration::from_micros(hold));
            }
        }
        // A closed queue hands back every pending job whatever its age; an open one hands back only stale jobs. (A
        // job handed back as stale in the instant of a close counts as closed too.) The runtime's own mark, not
        // `QueueStats::closed`, which also counts a removed camera's job.
        let closed = !next.discarded.is_empty() && shared.queue_closed();
        for taken in next.discarded {
            let why = if closed {
                Discard::Closed
            } else {
                match taken.urgency {
                    Urgency::Urgent => Discard::StaleUrgent,
                    Urgency::Routine => Discard::StaleRoutine,
                }
            };
            if let Some(cam) = shared.camera_at(taken.camera) {
                shared.discard_job(&cam, taken.job, why);
            }
        }
        match next.job {
            Some(taken) => {
                let camera = taken.camera;
                let cam = shared.camera_at(camera);
                if let Some(cam) = &cam {
                    cam.in_flight.store(true, Ordering::Release);
                }
                run_job(shared, taken, loaded.as_mut().map(|(d, g, e)| (d, *g, *e)));
                if let Some(cam) = &cam {
                    cam.in_flight.store(false, Ordering::Release);
                }
                shared.queue.done(camera);
                // Another of this camera's jobs may be waiting for `done`; a sleeping worker takes it at once if
                // this one goes on to something slow (a model load).
                if shared.queue.pending() > 0 {
                    shared.wake_workers(false);
                }
                // After `done`: a count of finished jobs never includes one whose camera is still in flight.
                shared.finished.fetch_add(1, Ordering::Release);
            }
            // A failed detector's next try, and a job's growing too old, have their time.
            None if failed || shared.queue.pending() > 0 => shared.wait_wake(seen, POLL),
            None => shared.wait_wake(seen, IDLE),
        }
    }
    #[cfg(test)]
    shared.workers_done.fetch_add(1, Ordering::Release);
}

/// Runs one ticket: detect with no lock held, then `CameraStep::detections` under the camera's lock. A ticket that
/// is no longer wanted (detector failed or not loaded, camera disabled or closed, step rebuilt, or a detector of
/// another model than the step's) is discarded unrun, or its detections are. A run that panics fails the detector.
/// The job's picture is released before the caller marks the camera done in the queue.
fn run_job(shared: &Shared, taken: Taken<Job>, detector: Option<(&mut LoadedDetector, u64, u64)>) {
    let Some(cam) = shared.camera_at(taken.camera) else {
        // A removed camera: its step has ended; the queue's `done` still follows.
        return;
    };
    let cam = &*cam;
    let job = taken.job;
    // The job's picture, unless a newer job replaced it in the moment between the queue handing this one out and
    // now: then the newer one runs instead, and this ticket is discarded.
    let Some(picture) = cam.take_pending(job.key) else {
        shared.discard_job(cam, job, Discard::Unwanted);
        return;
    };
    let epoch = detector.as_ref().map(|(_, _, e)| *e);
    // Whole pictures come first: no tiles in a run that starts while a worker could be looking at another camera's, that is
    // late, or that replaced one of its own camera's. Without them it is quick, so the next can have them again. Nor while
    // the cameras are slowed down: every camera's whole pictures come before any camera's tiles.
    let behind = job.merged > 0
        || shared.pace_us.load(Ordering::Relaxed) > FULL_PACE_US
        || shared.now().saturating_sub(job.ticket.at_us) > TILES_LATE_US
        || shared.queue.waiting() > 0;
    let settings = {
        let mut slot = cam.lock_slot();
        let wanted = slot.rebuilds == job.rebuilds
            && !slot.closed
            && cam.detecting(shared)
            && !shared.stopping()
            && epoch == Some(cam.model.load(Ordering::Acquire));
        // Placed now rather than when the ticket was issued: from the tracks as the last run left them, and the motion of
        // every ticket this one absorbed.
        wanted.then(|| {
            let tiles = match &picture.native {
                Some(native) if behind => {
                    let (width, height) = (native.width(), native.height());
                    if !slot.step.asked_tiles(&job.ticket, width, height).is_empty() {
                        bump(&cam.counters.tiles_dropped);
                    }
                    Vec::new()
                }
                Some(native) => {
                    let (width, height) = (native.width(), native.height());
                    let at = slot.step.plan_tiles(&job.ticket, width, height);
                    tiles::cut(native, &at)
                }
                None => Vec::new(),
            };
            (slot.config.tracker.min_confidence, tiles)
        })
    };
    let (Some((min_confidence, tiles)), Some((detector, generation, epoch))) = (settings, detector)
    else {
        drop(picture);
        shared.discard_job(cam, job, Discard::Unwanted);
        return;
    };
    let JobPicture {
        held: picture,
        native,
    } = picture;
    // The tiles hold the native picture's buffer now, and only until the run is over.
    drop(native);
    let run = catch_unwind(AssertUnwindSafe(|| {
        tiles::detect(
            detector.detector.as_mut(),
            picture.picture(),
            &tiles,
            &detector.classes,
            min_confidence,
        )
    }))
    .map_or(Run::Panicked, |run| {
        add(&cam.counters.tile_calls, run.tile_calls);
        Run::Done(run.result)
    });
    drop(tiles);
    match run {
        Run::Panicked => {
            // A panic leaves the detector in an unknown state: the detector fails at once (not after three runs), so
            // the worker drops it and the factory is retried in 60 s, and the camera's health says `failed`.
            drop(picture);
            shared.discard_job(cam, job, Discard::DetectorError);
            shared.fail_detector(generation, "a detector run panicked");
        }
        Run::Done(Err(e)) => {
            shared.discard_job(cam, job, Discard::DetectorError);
            shared.run_failed(generation, &e);
        }
        Run::Done(Ok(raw)) => {
            shared.run_ok(generation);
            let detections = detector.classes.apply(&raw, min_confidence);
            let now = shared.now();
            let mut new_id = Uuid::new_v4;
            let completed = {
                let mut slot = cam.lock_slot();
                // Checked again under the lock: a pause, a detector failure, a rebuild or a shutdown during the run
                // ended the step this ticket belonged to. (A shutdown that could not take this lock in time leaves
                // the step unclosed, so `closed` alone does not tell.)
                if slot.rebuilds == job.rebuilds
                    && !slot.closed
                    && cam.detecting(shared)
                    && !shared.stopping()
                    && epoch == cam.model.load(Ordering::Acquire)
                {
                    let out = slot.step.detections(&job.ticket, detections, &mut new_id);
                    shared.emit_step(cam, out, Some(&picture));
                    true
                } else {
                    false
                }
            };
            if completed {
                bump(&cam.counters.completed);
                job.count_merged(&cam.counters);
                let waited_us = now.saturating_sub(job.asked_us).max(0);
                cam.lock_health().run(now, job.ticket.at_us, waited_us);
                shared.answered(now, waited_us);
                drop(job);
            } else {
                shared.discard_job(cam, job, Discard::Unwanted);
            }
        }
    }
}
