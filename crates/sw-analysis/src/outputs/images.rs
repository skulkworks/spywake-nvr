//! The image thread: preview pictures and incident snapshots encoded with the [`StillEncoder`], then handed to the
//! writer.
//!
//! A job holds a CPU copy of the analysis picture (made when the sink takes the job), never the decoder's picture, so
//! the sink holds no decoder picture once its call returns. Jobs are bounded: at most 24 previews and 8
//! snapshots, at most 3 of one camera. Previews give way first: a new job of a camera at its bound replaces the
//! camera's oldest preview, a new preview past the global bound replaces the oldest preview, and a new snapshot of an
//! incident with a snapshot still waiting replaces that one. Motion intervals' snapshots take at most 4 of the 8, and
//! object incidents' come first: an object snapshot that finds no room displaces the newest
//! waiting motion snapshot (the camera's own when the camera is at its bound) instead of being dropped. Any other
//! snapshot that finds no room is dropped. A motion interval's ask that comes to nothing (refused, displaced, replaced,
//! or failed) is told to its camera's step, which asks again until one of the interval's asks is left. The thread
//! encodes object snapshots first, then motion snapshots, then previews, each oldest first.
//!
//! An object snapshot with stored boxes also gets its subject crop ([`subject`](super::subject)), cut from the same
//! copy and encoded with the snapshot's quality at its own width, at most 320.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use sw_geom::Us;
use sw_vision::{Picture, StillEncoder};
use uuid::Uuid;

use super::subject::{self, Crop};
use super::{IDLE, Inner, Msg, SnapshotMsg, add, bump, convert, copy_picture};
use crate::camera::SnapshotAsk;
use crate::runtime::HeldPicture;

/// Preview stills: 320 wide, quality 60.
const PREVIEW_WIDTH: u16 = 320;
const PREVIEW_QUALITY: u8 = 60;
/// Snapshot stills: 640 and 320 wide, quality 70.
pub(crate) const SNAPSHOT_WIDTHS: [u16; 2] = [640, 320];
pub(crate) const SNAPSHOT_QUALITY: u8 = 70;

pub(crate) struct SharedTarget {
    incident: Uuid,
    snapshot: Uuid,
    subject: Option<Crop>,
}

pub(crate) enum JobKind {
    Preview,
    Snapshot {
        incident: Uuid,
        snapshot: Uuid,
        boxes_json: String,
        /// The subject crop to cut, if the snapshot has one.
        subject: Option<Crop>,
        /// A motion interval's snapshot (uses motion queue priority and notifies the step if lost).
        motion: bool,
        /// Held by the writer until its incident is published (motion intervals and left/removed objects).
        hold_for_incident: bool,
    },
    /// Several left-object / object-removed incidents on the same picture sharing one full-picture encode (Item 8).
    SharedSnapshots {
        targets: Vec<SharedTarget>,
    },
}

pub(crate) struct Job {
    camera_index: usize,
    camera: Arc<str>,
    at_us: Us,
    picture: Picture,
    kind: JobKind,
}

impl Job {
    fn preview(&self) -> bool {
        matches!(self.kind, JobKind::Preview)
    }

    /// A motion interval's snapshot job.
    fn motion(&self) -> bool {
        matches!(self.kind, JobKind::Snapshot { motion: true, .. })
    }

    /// An object incident's (or shared left-object's) snapshot job.
    fn object(&self) -> bool {
        matches!(
            self.kind,
            JobKind::Snapshot { motion: false, .. } | JobKind::SharedSnapshots { .. }
        )
    }

    /// A snapshot job (for the tests).
    #[cfg(test)]
    pub(crate) fn is_snapshot(&self) -> bool {
        !self.preview()
    }

    /// The job's camera and kind, `object`, `motion` or `preview` (for the tests).
    #[cfg(test)]
    pub(crate) fn summary(&self) -> (usize, &'static str) {
        let kind = if self.object() {
            "object"
        } else if self.motion() {
            "motion"
        } else {
            "preview"
        };
        (self.camera_index, kind)
    }
}

/// The waiting jobs, oldest first.
#[derive(Default)]
pub(crate) struct ImageQueue {
    jobs: VecDeque<Job>,
}

impl ImageQueue {
    fn count(&self, f: impl Fn(&Job) -> bool) -> usize {
        self.jobs.iter().filter(|j| f(j)).count()
    }

    /// Removes the oldest preview matching `f`; true when there was one.
    fn evict_preview(&mut self, f: impl Fn(&Job) -> bool) -> bool {
        match self.jobs.iter().position(|j| j.preview() && f(j)) {
            Some(pos) => self.jobs.remove(pos).is_some(),
            None => false,
        }
    }

    /// The next job: the oldest object snapshot, else the oldest motion snapshot, else the oldest preview.
    pub(super) fn next(&mut self) -> Option<Job> {
        let snapshot = self
            .jobs
            .iter()
            .position(Job::object)
            .or_else(|| self.jobs.iter().position(Job::motion));
        match snapshot {
            Some(pos) => self.jobs.remove(pos),
            None => self.jobs.pop_front(),
        }
    }

    /// Removes the newest motion snapshot job matching `f`, returning its camera and interval.
    fn displace_motion(&mut self, f: impl Fn(&Job) -> bool) -> Option<(usize, Uuid)> {
        let pos = self.jobs.iter().rposition(|j| j.motion() && f(j))?;
        let job = self.jobs.remove(pos)?;
        match job.kind {
            JobKind::Snapshot { incident, .. } => Some((job.camera_index, incident)),
            JobKind::Preview | JobKind::SharedSnapshots { .. } => None,
        }
    }

    /// Previews and snapshots waiting (for the tests).
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let previews = self.count(Job::preview);
        (previews, self.jobs.len().saturating_sub(previews))
    }
}

/// A preview job for the camera, if the bounds allow; otherwise counted as dropped.
pub(crate) fn offer_preview(inner: &Inner, index: usize, camera: &Arc<str>, picture: &HeldPicture) {
    let limits = inner.limits;
    let mut queue = inner.lock_images();
    let mine = |j: &Job| j.camera_index == index;
    if queue.count(mine) >= limits.camera_jobs {
        // The camera's oldest preview gives way (or, with none, this one).
        queue.evict_preview(mine);
        bump(&inner.counts.previews_dropped);
        if queue.count(mine) >= limits.camera_jobs {
            return;
        }
    }
    if queue.count(Job::preview) >= limits.preview_jobs {
        queue.evict_preview(|_| true);
        bump(&inner.counts.previews_dropped);
    }
    let Some(copy) = copy_picture(picture.picture()) else {
        drop(queue);
        bump(&inner.counts.previews_dropped);
        return;
    };
    queue.jobs.push_back(Job {
        camera_index: index,
        camera: Arc::clone(camera),
        at_us: picture.picture().at_us(),
        picture: copy,
        kind: JobKind::Preview,
    });
    drop(queue);
    inner.images_wake.notify_one();
}

/// A snapshot job for the incident the step asked for, if the bounds allow; otherwise counted as dropped. A motion
/// interval's job takes one of at most `motion_snapshot_jobs` of the snapshot slots, so objects always have the rest;
/// an object's job that finds no room displaces the newest motion job (the camera's own when the camera is at its
/// bound with no preview to give way), counted as dropped and told to that camera's step as lost. True when the job
/// was taken.
pub(crate) fn offer_snapshot(
    inner: &Inner,
    index: usize,
    camera: &Arc<str>,
    ask: &SnapshotAsk,
    picture: &HeldPicture,
) -> bool {
    let limits = inner.limits;
    let mut queue = inner.lock_images();
    let same = queue.jobs.iter().position(
        |j| matches!(j.kind, JobKind::Snapshot { incident, .. } if incident == ask.incident),
    );
    // A job replacing one of the same incident takes over its count of a motion interval's jobs; the ask it
    // replaces is lost to the step.
    let replaced = same.is_some();
    let motion = ask.motion.is_some();
    let hold_for_incident = motion || ask.region.is_some();
    let mut lost = Vec::new();
    if let Some(pos) = same {
        queue.jobs.remove(pos);
        bump(&inner.counts.snapshots_dropped);
        if motion {
            lost.push((index, ask.incident));
        }
    } else {
        let mine = |j: &Job| j.camera_index == index;
        let snapshots_full = queue.count(|j| !j.preview()) >= limits.snapshot_jobs;
        let camera_full = queue.count(mine) >= limits.camera_jobs;
        let own_preview = queue.jobs.iter().any(|j| mine(j) && j.preview());
        let room = if motion {
            !snapshots_full
                && queue.count(Job::motion) < limits.motion_snapshot_jobs
                && (!camera_full || own_preview)
        } else {
            let own_motion = queue.jobs.iter().any(|j| mine(j) && j.motion());
            (!snapshots_full || queue.jobs.iter().any(Job::motion))
                && (!camera_full || own_preview || own_motion)
        };
        if !room {
            drop(queue);
            bump(&inner.counts.snapshots_dropped);
            return false;
        }
        if camera_full {
            if queue.evict_preview(mine) {
                bump(&inner.counts.previews_dropped);
            } else if let Some(displaced) = queue.displace_motion(mine) {
                lost.push(displaced);
            }
        }
        if queue.count(|j| !j.preview()) >= limits.snapshot_jobs
            && let Some(displaced) = queue.displace_motion(|_| true)
        {
            lost.push(displaced);
        }
        for &(_, interval) in &lost {
            bump(&inner.counts.snapshots_dropped);
            inner.motion_job_resolved(interval);
        }
    }
    let Some(copy) = copy_picture(picture.picture()) else {
        drop(queue);
        bump(&inner.counts.snapshots_dropped);
        if replaced && hold_for_incident {
            inner.motion_job_resolved(ask.incident);
        }
        tell_lost(inner, &lost);
        return false;
    };
    // The members active at the run frame the crop; every measured member does when none is active. A motion
    // interval's snapshot is framed by its motion regions' bounding box; a left/removed object snapshot by its region.
    let active: Vec<_> = ask
        .boxes
        .iter()
        .filter(|b| b.active)
        .map(|b| b.rect)
        .collect();
    let boxes = if let Some(motion) = ask.motion {
        vec![motion]
    } else if let Some(region) = ask.region {
        vec![region]
    } else if active.is_empty() {
        ask.boxes.iter().map(|b| b.rect).collect()
    } else {
        active
    };
    let subject = subject::subject_crop(&boxes, copy.width(), copy.height(), copy.aspect());
    queue.jobs.push_back(Job {
        camera_index: index,
        camera: Arc::clone(camera),
        at_us: ask.at_us,
        picture: copy,
        kind: JobKind::Snapshot {
            incident: ask.incident,
            snapshot: Uuid::new_v4(),
            boxes_json: convert::boxes_json(&ask.boxes),
            subject,
            motion,
            hold_for_incident,
        },
    });
    if hold_for_incident && !replaced {
        inner.motion_job_accepted(ask.incident);
    }
    drop(queue);
    tell_lost(inner, &lost);
    inner.images_wake.notify_one();
    true
}

/// One shared snapshot job for one or more left-object / object-removed incidents firing on the same
/// picture (Item 8): encodes the picture once and cuts one subject crop per incident. Uses object
/// queue priority; if the queue is full or the copy fails, every incident in `asks` is counted as
/// dropped and stored without a snapshot.
pub(crate) fn offer_shared_snapshots(
    inner: &Inner,
    index: usize,
    camera: &Arc<str>,
    asks: &[SnapshotAsk],
    picture: &HeldPicture,
) -> bool {
    if asks.is_empty() {
        return true;
    }
    let count = u64::try_from(asks.len()).unwrap_or(u64::MAX);
    let limits = inner.limits;
    let mut queue = inner.lock_images();
    let mine = |j: &Job| j.camera_index == index;
    let snapshots_full = queue.count(|j| !j.preview()) >= limits.snapshot_jobs;
    let camera_full = queue.count(mine) >= limits.camera_jobs;
    let own_preview = queue.jobs.iter().any(|j| mine(j) && j.preview());
    let own_motion = queue.jobs.iter().any(|j| mine(j) && j.motion());
    let room = (!snapshots_full || queue.jobs.iter().any(Job::motion))
        && (!camera_full || own_preview || own_motion);
    if !room {
        drop(queue);
        add(&inner.counts.snapshots_dropped, count);
        return false;
    }
    let mut lost = Vec::new();
    if camera_full {
        if queue.evict_preview(mine) {
            bump(&inner.counts.previews_dropped);
        } else if let Some(displaced) = queue.displace_motion(mine) {
            lost.push(displaced);
        }
    }
    if queue.count(|j| !j.preview()) >= limits.snapshot_jobs
        && let Some(displaced) = queue.displace_motion(|_| true)
    {
        lost.push(displaced);
    }
    for &(_, interval) in &lost {
        bump(&inner.counts.snapshots_dropped);
        inner.motion_job_resolved(interval);
    }
    let Some(copy) = copy_picture(picture.picture()) else {
        drop(queue);
        add(&inner.counts.snapshots_dropped, count);
        tell_lost(inner, &lost);
        return false;
    };
    let targets: Vec<SharedTarget> = asks
        .iter()
        .map(|ask| {
            let boxes: Vec<_> = ask.region.into_iter().collect();
            let subject = subject::subject_crop(&boxes, copy.width(), copy.height(), copy.aspect());
            SharedTarget {
                incident: ask.incident,
                snapshot: Uuid::new_v4(),
                subject,
            }
        })
        .collect();
    for target in &targets {
        inner.motion_job_accepted(target.incident);
    }
    queue.jobs.push_back(Job {
        camera_index: index,
        camera: Arc::clone(camera),
        at_us: asks[0].at_us,
        picture: copy,
        kind: JobKind::SharedSnapshots { targets },
    });
    drop(queue);
    tell_lost(inner, &lost);
    inner.images_wake.notify_one();
    true
}

/// Tells each camera's step of its motion asks that came to nothing (after the queue's lock is let go: the outputs'
/// camera lock is never taken under it).
fn tell_lost(inner: &Inner, lost: &[(usize, Uuid)]) {
    for &(camera_index, interval) in lost {
        inner.motion_snapshot_lost(camera_index, interval);
    }
}

/// Drops the removed camera's waiting jobs (counted), so nothing of it is stored after its removal but what was
/// already encoded.
pub(crate) fn forget_camera(inner: &Inner, index: usize) {
    let mut queue = inner.lock_images();
    let before = queue.jobs.len();
    let previews = queue
        .jobs
        .iter()
        .filter(|j| j.camera_index == index && j.preview())
        .count();
    let mut dropped_snapshots = 0usize;
    for job in queue.jobs.iter().filter(|j| j.camera_index == index) {
        match &job.kind {
            JobKind::Snapshot {
                incident,
                hold_for_incident: true,
                ..
            } => {
                inner.motion_job_resolved(*incident);
                dropped_snapshots += 1;
            }
            JobKind::Snapshot { .. } => {
                dropped_snapshots += 1;
            }
            JobKind::SharedSnapshots { targets } => {
                for target in targets {
                    inner.motion_job_resolved(target.incident);
                }
                dropped_snapshots += targets.len();
            }
            JobKind::Preview => {}
        }
    }
    queue.jobs.retain(|j| j.camera_index != index);
    let _ = before;
    drop(queue);
    let n = |c: usize| u64::try_from(c).unwrap_or(u64::MAX);
    add(&inner.counts.previews_dropped, n(previews));
    add(&inner.counts.snapshots_dropped, n(dropped_snapshots));
}

/// Until the outputs stop: takes a job, encodes it and hands the stills to the writer. Jobs left at the stop are
/// dropped.
pub(crate) fn run(inner: &Arc<Inner>, mut encoder: Box<dyn StillEncoder>) {
    loop {
        let job = {
            let mut queue = inner.lock_images();
            if queue.jobs.is_empty() && !inner.stopping() {
                queue = inner
                    .images_wake
                    .wait_timeout(queue, IDLE)
                    .map_or_else(|e| e.into_inner().0, |(g, _)| g);
            }
            if inner.stopping() {
                return;
            }
            queue.next()
        };
        if let Some(job) = job {
            encode(inner, encoder.as_mut(), job);
        }
    }
}

pub(super) fn encode(inner: &Inner, encoder: &mut dyn StillEncoder, job: Job) {
    let full = job.picture.width();
    let camera_index = job.camera_index;
    match job.kind {
        JobKind::Preview => {
            let dropped: &AtomicU64 = &inner.counts.previews_dropped;
            match encoder.encode(&job.picture, PREVIEW_WIDTH.min(full), PREVIEW_QUALITY) {
                Ok(still) => {
                    let msg = Msg::Preview {
                        camera: job.camera,
                        at_us: job.at_us,
                        still,
                    };
                    if !inner.send_image(camera_index, msg) {
                        bump(dropped);
                    }
                }
                Err(_) => bump(dropped),
            }
        }
        JobKind::Snapshot {
            incident,
            snapshot,
            boxes_json,
            subject,
            motion,
            hold_for_incident,
        } => {
            let mut widths: Vec<u16> = SNAPSHOT_WIDTHS.iter().map(|w| (*w).min(full)).collect();
            widths.dedup();
            let mut stills = Vec::with_capacity(widths.len());
            for width in widths {
                match encoder.encode(&job.picture, width, SNAPSHOT_QUALITY) {
                    Ok(still) => stills.push(still),
                    Err(_) => {
                        bump(&inner.counts.snapshots_dropped);
                        if hold_for_incident {
                            inner.motion_job_resolved(incident);
                        }
                        if motion {
                            inner.motion_snapshot_lost(camera_index, incident);
                        }
                        return;
                    }
                }
            }
            // A crop that cannot be cut or encoded leaves the snapshot without one; the snapshot itself is kept.
            let subject = subject.and_then(|crop| {
                let cut = subject::cut(&job.picture, crop)?;
                let still = encoder
                    .encode(&cut, crop.encode_width(), SNAPSHOT_QUALITY)
                    .ok()?;
                Some((crop.region(full, job.picture.height()), still))
            });
            let msg = Msg::Snapshot(SnapshotMsg {
                camera_index: job.camera_index,
                camera: job.camera,
                incident,
                snapshot,
                at_us: job.at_us,
                boxes_json,
                stills,
                subject,
                motion: hold_for_incident,
            });
            // A held snapshot handed over is resolved by the writer when it takes it.
            if !inner.send_image(camera_index, msg) {
                bump(&inner.counts.snapshots_dropped);
                if hold_for_incident {
                    inner.motion_job_resolved(incident);
                }
                if motion {
                    inner.motion_snapshot_lost(camera_index, incident);
                }
            }
        }
        JobKind::SharedSnapshots { targets } => {
            let mut widths: Vec<u16> = SNAPSHOT_WIDTHS.iter().map(|w| (*w).min(full)).collect();
            widths.dedup();
            let mut stills = Vec::with_capacity(widths.len());
            for width in widths {
                match encoder.encode(&job.picture, width, SNAPSHOT_QUALITY) {
                    Ok(still) => stills.push(still),
                    Err(_) => {
                        add(
                            &inner.counts.snapshots_dropped,
                            u64::try_from(targets.len()).unwrap_or(u64::MAX),
                        );
                        for target in targets {
                            inner.motion_job_resolved(target.incident);
                        }
                        return;
                    }
                }
            }
            for target in targets {
                let subject = target.subject.and_then(|crop| {
                    let cut = subject::cut(&job.picture, crop)?;
                    let still = encoder
                        .encode(&cut, crop.encode_width(), SNAPSHOT_QUALITY)
                        .ok()?;
                    Some((crop.region(full, job.picture.height()), still))
                });
                let msg = Msg::Snapshot(SnapshotMsg {
                    camera_index: job.camera_index,
                    camera: Arc::clone(&job.camera),
                    incident: target.incident,
                    snapshot: target.snapshot,
                    at_us: job.at_us,
                    boxes_json: "[]".to_string(),
                    stills: stills.clone(),
                    subject,
                    motion: true,
                });
                if !inner.send_image(camera_index, msg) {
                    bump(&inner.counts.snapshots_dropped);
                    inner.motion_job_resolved(target.incident);
                }
            }
        }
    }
}
