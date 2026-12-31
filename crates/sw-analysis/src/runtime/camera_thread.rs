//! The bus reader task and the camera thread of one camera.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::Instant;

use sw_cadence::{FULL_PACE_US, Urgency};
use sw_geom::Us;
use sw_ingest::{Announcements, LiveItem};
use sw_media::AccessUnit;
use sw_motion::Luma;
use sw_vision::{Decoder, Picture, VisionError};
use uuid::Uuid;

use crate::boxes::{CameraBoxes, Feed};
use crate::camera::LOST_GAP_US;
use crate::missing::Missing;

use super::{
    CameraShared, DecoderFactory, Discard, HeldPicture, Job, JobPicture, NEXT_PICTURE, POLL,
    RETRY_US, STALL_AFTER_US, STALL_TICK_US, Shared, UNBLOCK_EVERY_US, add, bump,
};

/// Reads the camera's bus into the camera thread's channel and never waits: a full channel makes it stop
/// forwarding (counting each picture not forwarded), send `Discontinuity` once there is room, and resume at the
/// next key.
pub(crate) async fn read_bus(
    mut bus: Announcements,
    tx: SyncSender<LiveItem>,
    cam: Arc<CameraShared>,
    shared: Arc<Shared>,
) {
    let mut skipping = false;
    while let Some(item) = bus.next().await {
        if shared.stopping() {
            return;
        }
        let items = if let LiveItem::Lagged(n) = item { n } else { 1 };
        'item: {
            match item {
                LiveItem::Frame(unit) => {
                    let now = shared.now();
                    cam.lock_health().arrival(now);
                    shared.refresh(&cam, now);
                    if skipping {
                        if !unit.key {
                            bump(&cam.counters.skipped_full);
                            break 'item;
                        }
                        match send(&tx, &cam, LiveItem::Discontinuity) {
                            Sent::Yes => skipping = false,
                            Sent::Full => {
                                bump(&cam.counters.skipped_full);
                                break 'item;
                            }
                            Sent::Gone => return,
                        }
                    }
                    match send(&tx, &cam, LiveItem::Frame(unit)) {
                        Sent::Yes => {}
                        Sent::Full => {
                            skipping = true;
                            bump(&cam.counters.skipped_full);
                        }
                        Sent::Gone => return,
                    }
                }
                other => {
                    if let LiveItem::Lagged(n) = other {
                        add(&cam.counters.skipped_lagged, n);
                    }
                    // While skipping, the Discontinuity sent on resuming covers this item.
                    if !skipping {
                        match send(&tx, &cam, other) {
                            Sent::Yes => {}
                            Sent::Full => skipping = true,
                            Sent::Gone => return,
                        }
                    }
                }
            }
        }
        // Counted once the item is dealt with (forwarded, skipped or counted), so whoever sees it read also sees
        // what became of it.
        cam.counters.received.fetch_add(items, Ordering::Release);
    }
}

/// The most items kept until the camera has said what is on them: a second of pictures and then some, far fewer bytes than
/// their pictures would take.
const MAX_WAITING: usize = 128;

enum Sent {
    Yes,
    Full,
    Gone,
}

fn send(tx: &SyncSender<LiveItem>, cam: &CameraShared, item: LiveItem) -> Sent {
    // Counted before sending so the camera thread's decrement never comes first.
    cam.counters.queued.fetch_add(1, Ordering::AcqRel);
    match tx.try_send(item) {
        Ok(()) => {
            cam.counters.forwarded.fetch_add(1, Ordering::Release);
            Sent::Yes
        }
        Err(e) => {
            cam.counters.queued.fetch_sub(1, Ordering::AcqRel);
            match e {
                TrySendError::Full(_) => Sent::Full,
                TrySendError::Disconnected(_) => Sent::Gone,
            }
        }
    }
}

struct CameraThread<'a> {
    shared: &'a Shared,
    cam: &'a CameraShared,
    factory: DecoderFactory,
    decoder: Option<Box<dyn Decoder>>,
    decoder_retry_us: Us,
    need_key: bool,
    /// Why pictures are missing since the last analysed one.
    missing: Missing,
    /// Wall clock of the last analysed picture (or of start, or of the end of a pause or failure).
    last_picture_clock: Us,
    /// Wall clock of the last unit that came while analysing: a gap is carried only while units keep coming.
    last_unit_clock: Us,
    stalled: bool,
    last_stall_tick: Us,
    decode_failing: bool,
    new_id: fn() -> Uuid,
    /// Wall clock of the next [`Shared::try_unblock`] while the camera is blocked.
    next_unblock_us: Us,
    /// A camera that detects by itself has stopped saying what it sees, and its tracks have ended.
    silent: bool,
}

/// The camera thread: decode, step, sink, offer; the stall watchdog.
pub(crate) fn run(
    shared: &Shared,
    cam: &CameraShared,
    rx: &Receiver<LiveItem>,
    factory: DecoderFactory,
) {
    let now = shared.now();
    let mut thread = CameraThread {
        shared,
        cam,
        factory,
        decoder: None,
        decoder_retry_us: now,
        need_key: true,
        missing: Missing::default(),
        last_picture_clock: now,
        last_unit_clock: now,
        stalled: false,
        last_stall_tick: now,
        decode_failing: false,
        new_id: Uuid::new_v4,
        next_unblock_us: now,
        silent: false,
    };
    let mut wait = NEXT_PICTURE;
    // Of a camera that detects by itself: what came and when, until the camera has said what is on it. By a clock that
    // nobody sets: a picture's own time may be far from the server's after that was put right.
    let mut waiting: VecDeque<(Instant, LiveItem)> = VecDeque::new();
    let over = || shared.stopping() || cam.removed.load(Ordering::Acquire);
    while !over() {
        // The end of the reader, which a stop and a removal bring, ends the wait too.
        let item = rx.recv_timeout(wait);
        wait = if item.is_ok() && waiting.is_empty() {
            NEXT_PICTURE
        } else {
            POLL
        };
        if over() {
            break;
        }
        thread.outputs(shared.now());
        thread.controls();
        if let Some(boxes) = &cam.boxes {
            thread.listen(boxes);
        }
        match item {
            Ok(item) => {
                cam.counters.queued.fetch_sub(1, Ordering::AcqRel);
                if cam.boxes.is_some() {
                    waiting.push_back((Instant::now(), item));
                    wait = POLL;
                } else {
                    thread.item(item);
                }
                cam.counters.handled.fetch_add(1, Ordering::Release);
                // A decode can outlast shutdown or the camera's removal (the thread is then left detached):
                // nothing more of the camera may change.
                if over() {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The reader ended (the bus is gone): keep the watchdog running until shutdown.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
        }
        if let Some(boxes) = &cam.boxes {
            while !over()
                && let Some((_, item)) = waiting.pop_front_if(|(came, item)| {
                    let LiveItem::Frame(unit) = item else {
                        return true;
                    };
                    !cam.watching() || boxes.ready(unit.wall_us, came.elapsed())
                })
            {
                thread.item(item);
            }
            if over() {
                break;
            }
            if waiting.len() >= MAX_WAITING
                && let Some((_, item)) = waiting.pop_front()
            {
                thread.item(item);
            }
        }
        let now = shared.now();
        thread.watchdog(now);
        shared.refresh(cam, now);
        shared.check_unreadable(now);
        shared.check_pace(now);
    }
}

impl CameraThread<'_> {
    /// The camera's pictures are decoded and stepped: not paused, blocked or removed. A failed detector does not
    /// stop this: motion is watched while it is down.
    fn analysing(&self) -> bool {
        self.cam.watching()
    }

    /// The camera's tickets go to the detector: analysing, and the detector not failed.
    fn detecting(&self) -> bool {
        self.cam.detecting(self.shared)
    }

    /// A camera that detects by itself: once it says nothing more, its tracks end as they do when the detector fails, and
    /// its movement is watched alone.
    fn listen(&mut self, boxes: &CameraBoxes) {
        let silent = boxes.feed() == Feed::Failed;
        if silent && !self.silent {
            let mut slot = self.cam.lock_slot();
            if !slot.closed && self.analysing() {
                let at_us = slot.last_picture_us.unwrap_or_else(|| self.shared.now());
                let out = slot.step.detector_failed(at_us);
                self.shared.emit_step(self.cam, out, None);
            }
        }
        self.silent = silent;
    }

    /// The sink's side of the camera: snapshots it stored go to the step, and a camera stopped by a blocked sink
    /// asks it again every second.
    fn outputs(&mut self, now: Us) {
        if self.cam.blocked.load(Ordering::Acquire) {
            if now >= self.next_unblock_us {
                self.next_unblock_us = now.saturating_add(UNBLOCK_EVERY_US);
                self.shared.try_unblock(self.cam);
            }
            return;
        }
        self.next_unblock_us = now.saturating_add(UNBLOCK_EVERY_US);
        self.shared.pass_stored_snapshots(self.cam);
    }

    /// A re-enable from `paused` or from a blocked sink: reset the decoder and wait for a key. A model change or a
    /// detector's recovery is not one: the video was decoded all along, so the decoder keeps decoding.
    fn controls(&mut self) {
        if self.cam.restart.swap(false, Ordering::AcqRel) {
            self.reset_decoder();
            // A restart starts the watchdog over: a stall is called again 2 s after it if no picture comes.
            self.stalled = false;
            self.last_picture_clock = self.shared.now();
        }
    }

    /// The pictures handed to the decoder do not follow on from the last ones: it starts again at a key.
    fn reset_decoder(&mut self) {
        self.missing.source_broke();
        if let Some(decoder) = self.decoder.as_mut() {
            decoder.reset();
        }
        self.need_key = true;
    }

    fn item(&mut self, item: LiveItem) {
        match item {
            LiveItem::Frame(unit) => self.frame(&unit),
            LiveItem::Discontinuity | LiveItem::Lagged(_) => self.reset_decoder(),
            LiveItem::SourceReset => {
                self.reset_decoder();
                self.cam.lock_slot().step.source_boundary();
            }
        }
    }

    fn frame(&mut self, unit: &AccessUnit) {
        if !self.analysing() {
            // Paused or blocked: read and dropped, not decoded; the decoder restarts at a key afterwards. It is a
            // break, so a unit refused before it cannot carry anything across it, even if this thread analyses again
            // before it has seen the restart.
            self.missing.source_broke();
            self.need_key = true;
            return;
        }
        self.last_unit_clock = self.shared.now();
        if self.need_key && !unit.key {
            bump(&self.cam.counters.waiting_key);
            return;
        }
        let now = self.shared.now();
        if self.decoder.is_none() {
            if now < self.decoder_retry_us {
                return;
            }
            match (self.factory)(&self.cam.live) {
                Ok(decoder) => {
                    self.decoder = Some(decoder);
                    self.cam.lock_health().set_decoder_failed(false);
                }
                Err(e) => {
                    bump(&self.cam.counters.logs);
                    eprintln!(
                        "analysis: camera {}: no decoder, next try in 60 s: {e}",
                        self.cam.id
                    );
                    self.decoder_retry_us = now.saturating_add(RETRY_US);
                    self.cam.lock_health().set_decoder_failed(true);
                    return;
                }
            }
        }
        let Some(decoder) = self.decoder.as_mut() else {
            return;
        };
        // The native picture is kept only for a camera with tiles; it is the decoder's own buffer, not a copy.
        let tiles = self.cam.lock_slot().config.tiles;
        let decoded = if tiles > 0 {
            decoder.decode_with_native(unit)
        } else {
            decoder.decode(unit).map(|p| p.map(|p| (p, None)))
        };
        match decoded {
            Ok(Some((picture, native))) => {
                self.need_key = false;
                let held = HeldPicture::new(picture, &self.cam.live);
                // Read again: a decode can take long, and the watchdog measures from when the picture came out.
                let now = self.shared.now();
                self.analyse(held, native, now);
            }
            Ok(None) => {
                self.need_key = false;
                bump(&self.cam.counters.skipped_pool);
            }
            Err(VisionError::NeedKey) => {
                self.need_key = true;
                bump(&self.cam.counters.waiting_key);
            }
            Err(e) => {
                bump(&self.cam.counters.decode_errors);
                if !self.decode_failing {
                    bump(&self.cam.counters.logs);
                    eprintln!("analysis: camera {}: decode failed: {e}", self.cam.id);
                    self.decode_failing = true;
                }
                decoder.reset();
                self.need_key = true;
                self.missing.unit_refused();
            }
        }
    }

    fn analyse(&mut self, held: HeldPicture, native: Option<Picture>, now: Us) {
        let shared = self.shared;
        let cam = self.cam;
        let at_us = held.at_us();
        let mut new_id = self.new_id;
        let (ticket, rebuilds) = {
            let mut slot = cam.lock_slot();
            if slot.closed {
                return;
            }
            // Checked again under the lock: a pause or a blocked sink during the decode has already ended the camera,
            // and nothing more of it may reach the step, the sink, the counters or health. (A detector failure ends
            // its tracks and incidents too, but its pictures go on to the step for motion.)
            if !self.analysing() {
                drop(slot);
                self.need_key = true;
                return;
            }
            if self.missing.lost() {
                slot.step.pictures_lost();
            }
            slot.step.set_pace(if cam.boxes.is_some() {
                // What the camera says costs nothing, however busy the detector is.
                FULL_PACE_US
            } else {
                shared.pace_us.load(Ordering::Relaxed)
            });
            let out = held.with_luma(|data, width, height, stride| {
                slot.step.picture(
                    at_us,
                    Luma {
                        data,
                        width,
                        height,
                        stride,
                    },
                    &mut new_id,
                )
            });
            #[cfg(test)]
            let out = if shared.refuse_pictures.load(Ordering::Acquire) {
                Err(sw_motion::MotionError::BadGeometry)
            } else {
                out
            };
            let out = match out {
                Ok(out) => {
                    // Decoded and accepted: the next failure, of either kind, is logged again.
                    self.decode_failing = false;
                    out
                }
                Err(e) => {
                    drop(slot);
                    bump(&cam.counters.picture_errors);
                    if !self.decode_failing {
                        bump(&cam.counters.logs);
                        eprintln!("analysis: camera {}: picture refused: {e}", cam.id);
                        self.decode_failing = true;
                    }
                    return;
                }
            };
            self.missing = Missing::default();
            slot.last_picture_us = Some(at_us);
            let ticket = out.ticket.clone();
            if ticket.is_some() {
                bump(&cam.counters.issued);
            } else if out.held {
                bump(&cam.counters.held);
                bump(&shared.held);
            }
            shared.emit_picture(cam, out, &held);
            for interval in shared.sink.take_lost_snapshots(cam.camera_ref()) {
                slot.step.motion_snapshot_lost(interval);
            }
            (ticket, slot.rebuilds)
        };
        bump(&cam.counters.pictures);
        cam.lock_health().picture(at_us);
        self.last_picture_clock = now;
        self.stalled = false;
        shared.refresh(cam, now);

        let Some(ticket) = ticket else {
            return;
        };
        let key = cam.last_key.load(Ordering::Relaxed).wrapping_add(1);
        cam.last_key.store(key, Ordering::Relaxed);
        let job = Job {
            asked_us: shared.now(),
            ticket,
            key,
            rebuilds,
            merged: 0,
            merged_routine: 0,
        };
        if !self.detecting() {
            // No detector to run it (failed), or the camera stopped meanwhile: the step's ticket is let go at once.
            drop((held, native));
            shared.discard_job(cam, job, Discard::Unwanted);
            return;
        }
        if let Some(boxes) = &cam.boxes {
            drop(native);
            self.answer(boxes, job, &held);
            return;
        }
        // The picture first, then the job: a worker taking the job finds its picture. It releases the previous
        // job's picture, whose job the offer below merges into this one (or a worker already took).
        cam.put_pending(key, JobPicture { held, native });
        let urgency = if job.ticket.urgent() {
            Urgency::Urgent
        } else {
            Urgency::Routine
        };
        let at = job.ticket.at_us;
        match shared.queue.offer(cam.index, at, urgency, job) {
            None => shared.wake_workers(false),
            Some(back) => shared.discard_job(cam, back, Discard::Refused),
        }
    }

    /// Answers a ticket of a camera that detects by itself with what it said was on the picture.
    fn answer(&self, boxes: &CameraBoxes, job: Job, picture: &HeldPicture) {
        let (shared, cam) = (self.shared, self.cam);
        let mut new_id = self.new_id;
        let completed = {
            let mut slot = cam.lock_slot();
            // Checked again under the lock, as a worker does.
            let wanted = slot.rebuilds == job.rebuilds && !slot.closed && cam.detecting(shared);
            if wanted {
                let sure = slot.config.tracker.min_confidence;
                let found = boxes.at(job.ticket.at_us, sure);
                let out = slot.step.detections(&job.ticket, found, &mut new_id);
                shared.emit_step(cam, out, Some(picture));
            }
            wanted
        };
        if completed {
            bump(&cam.counters.completed);
            cam.lock_health().run(shared.now(), job.ticket.at_us, 0);
        } else {
            shared.discard_job(cam, job, Discard::Unwanted);
        }
    }

    /// No picture for 2 s by the wall clock: `CameraStep::stall(now)`, then again every 250 ms while it lasts. While
    /// the pictures are lost to the decoder the step, which would end the tracks, is left alone up to [`LOST_GAP_US`];
    /// health says there is no picture all the same.
    fn watchdog(&mut self, now: Us) {
        if !self.analysing() {
            // As in [`Self::frame`], for a pause in which the camera sends nothing.
            self.missing.source_broke();
            self.last_picture_clock = now;
            self.stalled = false;
            return;
        }
        if now.saturating_sub(self.last_picture_clock) < STALL_AFTER_US {
            return;
        }
        if self.stalled && now.saturating_sub(self.last_stall_tick) < STALL_TICK_US {
            return;
        }
        // Carried only while the camera keeps sending: once no unit has come for as long as a stall takes, the
        // gap is a silence, whatever the decoder refused before it.
        let carried = self.missing.lost()
            && now.saturating_sub(self.last_picture_clock) <= LOST_GAP_US
            && now.saturating_sub(self.last_unit_clock) < STALL_AFTER_US;
        {
            let mut slot = self.cam.lock_slot();
            if slot.closed || !self.analysing() {
                return;
            }
            if !carried {
                let out = slot.step.stall(now);
                self.shared.emit_step(self.cam, out, None);
            }
        }
        if !carried {
            bump(&self.cam.counters.stall_ticks);
            // The step is stalled: the gap is a plain one, whatever the decoder refuses from here.
            self.missing.source_broke();
        }
        // On every tick: a restart or model change in between may have cleared the health's flag.
        self.cam.lock_health().set_stalled(true);
        self.stalled = true;
        self.last_stall_tick = now;
    }
}
