//! Where each camera's outputs go, and the pictures counted against its decoder's pool.

use std::fmt;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use sw_track::report::Lifecycle;
use sw_vision::Picture;

use crate::camera::{PictureOut, StepOut};

/// Most decoded pictures of one camera the runtime itself holds at once: the camera thread's current
/// picture, the newest ticket's picture (one slot per camera, which a newer ticket's picture replaces) and the picture
/// in detection, whatever the number of workers.
pub const RUNTIME_PICTURES: usize = 3;

/// Most decoded pictures of one camera a [`Sink`] may hold at once. [`crate::outputs::Outputs`] holds none:
/// its image jobs hold copies of the pictures, so the decoder's pictures are freed at once.
pub const SINK_PICTURES: usize = 3;

/// Live pictures a decoder can have (the VideoToolbox decoder's pool). The runtime and the sink together
/// stay at or under `RUNTIME_PICTURES + SINK_PICTURES` (6), leaving 2 to spare.
pub const DECODER_PICTURES: usize = 8;

/// One camera as the sink sees it: its queue slot and its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraRef<'a> {
    /// The camera's detector queue slot: its position in the list given to [`crate::runtime::start`], or the slot
    /// [`crate::runtime::Runtime::add_camera`] gave it. Never reused for another camera.
    pub index: usize,
    /// The camera's id, as given in [`crate::runtime::CameraSpec::id`].
    pub id: &'a str,
    /// The model of the step that produced the output: [`crate::runtime::FIRST_MODEL`] for the detector given to
    /// [`crate::runtime::start`], one more at each [`crate::runtime::Runtime::set_detector`]. It changes under the
    /// camera's lock as the step is rebuilt, so the old step's ends carry the old model and nothing of the old model's
    /// detections reaches a step of the new one.
    pub model: u64,
}

/// Receives every output of every camera's step. [`crate::outputs::Outputs`] implements it (writer, images, mirror,
/// cues).
///
/// Contract:
/// - Calls for one camera come in the order the step produced the values, from the camera thread or a detector
///   worker, while the runtime holds that camera's lock. A sink must never block, wait or call back into the
///   runtime: a value it cannot take now is dropped and counted by the sink.
/// - `picture` gets every [`PictureOut`] of `CameraStep::picture` (one per analysed picture) with that picture.
/// - `step` gets every non-empty [`StepOut`] of `CameraStep::detections` (with the detector run's picture, for a
///   snapshot), `CameraStep::stall`, and `CameraStep::end` (settings change, analysis disabled, detector failure,
///   shutdown; no picture). Empty outputs (no ops, lifecycle, samples, incident events or snapshot ask) are not
///   passed on.
/// - A sink keeps a picture only by cloning the [`HeldPicture`], never by cloning the [`Picture`] inside, and holds
///   at most [`SINK_PICTURES`] pictures of one camera at once, so the camera stays within its decoder's
///   [`DECODER_PICTURES`]. (A copy of the pixels made with `Picture::to_nv12` is not a decoder picture.)
/// - The provided methods are what a sink that never blocks and stores no snapshot needs; the sink of
///   [`crate::outputs`] overrides them. The runtime calls `blocked` after every `picture` and `step` call (under the camera's lock), `unblock`
///   and `take_stored` from the camera's thread, and `camera_removed` once, after the removed camera's terminal
///   records.
pub trait Sink: Send + Sync {
    /// The outputs of one analysed picture, and the picture.
    fn picture(&self, camera: CameraRef<'_>, out: PictureOut, picture: &HeldPicture);
    /// The outputs of a detector run (with its picture), a stall tick or an end (without).
    fn step(&self, camera: CameraRef<'_>, out: StepOut, picture: Option<&HeldPicture>);
    /// This camera's analysis writes lost before reaching the database since the server started (the outputs' count),
    /// read for health. Must not block.
    fn dropped_writes(&self, camera: CameraRef<'_>) -> u64;
    /// True when the sink could not take this camera's lifecycle records (its writer's channel is full).
    /// It keeps the records it refused, and the runtime stops the camera (`failed`) until [`Sink::unblock`].
    fn blocked(&self, _camera: CameraRef<'_>) -> bool {
        false
    }
    /// Asked about once a second while the camera is stopped by [`Sink::blocked`]: true once the sink has room and
    /// has passed on the records it kept; the runtime then ends the camera's kept tracks and incidents
    /// (`analysis_failed`) and restarts it.
    fn unblock(&self, _camera: CameraRef<'_>) -> bool {
        true
    }
    /// The motion intervals whose snapshot asks in this camera's outputs came to nothing since the last call, one
    /// entry per ask: refused (no room for its job, or its picture could not be copied), or taken and then lost (its
    /// job displaced by an object incident's, replaced by a newer ask of the interval, or failed to encode or to
    /// reach the writer). Asked after every [`Sink::picture`] call; the runtime passes each to
    /// `CameraStep::motion_snapshot_lost`, so the step asks again until the interval has a snapshot.
    fn take_lost_snapshots(&self, _camera: CameraRef<'_>) -> Vec<uuid::Uuid> {
        Vec::new()
    }
    /// Snapshots the sink stored for this camera since the last call, in order; the runtime passes each to
    /// `CameraStep::snapshot_stored`, whose events come back through [`Sink::step`].
    fn take_stored(&self, _camera: CameraRef<'_>) -> Vec<StoredSnapshot> {
        Vec::new()
    }
    /// The camera was removed from the runtime; its terminal records were the last values for it.
    fn camera_removed(&self, _camera: CameraRef<'_>) {}
}

/// A snapshot the sink stored, for `CameraStep::snapshot_stored`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredSnapshot {
    /// The incident it was asked for.
    pub incident: uuid::Uuid,
    /// The snapshot's id.
    pub snapshot: uuid::Uuid,
}

/// How many decoded pictures of one camera are alive in the runtime and its sink, and the most at once.
///
/// One per camera, made by the runtime and handed to the camera's decoder factory, so a decoder (or a test double
/// of one) can see how many of its pictures are still held. Cloning shares the count.
#[derive(Clone, Default)]
pub struct LivePictures(Arc<LiveCount>);

#[derive(Default)]
struct LiveCount {
    now: AtomicUsize,
    max: AtomicUsize,
}

impl LivePictures {
    /// A count at zero.
    pub fn new() -> LivePictures {
        LivePictures::default()
    }

    /// Pictures alive now.
    pub fn now(&self) -> usize {
        self.0.now.load(Ordering::Acquire)
    }

    /// The most pictures that were alive at once.
    pub fn max(&self) -> usize {
        self.0.max.load(Ordering::Acquire)
    }

    fn add(&self) {
        let now = self.0.now.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        self.0.max.fetch_max(now, Ordering::AcqRel);
    }

    fn remove(&self) {
        // Every remove follows its own add (one per `Held`), so this never goes below zero.
        self.0.now.fetch_sub(1, Ordering::AcqRel);
    }
}

impl fmt::Debug for LivePictures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LivePictures")
            .field("now", &self.now())
            .field("max", &self.max())
            .finish()
    }
}

/// A decoded picture, counted in its camera's [`LivePictures`] from decoding until its last clone is dropped.
///
/// Cloning is cheap and shares the picture and the count (one decoded picture counts once however many clones
/// there are). Dereferences to the [`Picture`].
#[derive(Clone)]
pub struct HeldPicture(Arc<Held>);

struct Held {
    picture: Picture,
    live: LivePictures,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.live.remove();
    }
}

impl HeldPicture {
    /// Counts `picture` in `live` until the last clone of the result is dropped.
    pub fn new(picture: Picture, live: &LivePictures) -> HeldPicture {
        live.add();
        HeldPicture(Arc::new(Held {
            picture,
            live: live.clone(),
        }))
    }

    /// The picture.
    pub fn picture(&self) -> &Picture {
        &self.0.picture
    }
}

impl Deref for HeldPicture {
    type Target = Picture;

    fn deref(&self) -> &Picture {
        &self.0.picture
    }
}

impl fmt::Debug for HeldPicture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("HeldPicture").field(&self.0.picture).finish()
    }
}

/// What a [`CountingSink`] counted for one camera.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SinkCounts {
    /// [`PictureOut`] values received.
    pub pictures: u64,
    /// Of those, pictures with `preview_due`.
    pub previews_due: u64,
    /// Non-empty [`StepOut`] values received through [`Sink::step`].
    pub steps: u64,
    /// Track ops (lanes) received, from both kinds of output.
    pub track_ops: u64,
    /// Tracks started: `Lifecycle::Started` records received, and `Lifecycle::Confirmed` records of tracks confirmed at
    /// their first sample (see [`starts_track`]).
    pub tracks_started: u64,
    /// `Lifecycle::Ended` records received.
    pub tracks_ended: u64,
    /// Every lifecycle record received.
    pub lifecycle: u64,
    /// Stored samples received.
    pub samples: u64,
    /// Incident events (including cues) received.
    pub incident_events: u64,
    /// Snapshot asks received.
    pub snapshot_asks: u64,
}

impl SinkCounts {
    fn add_step(&mut self, out: &StepOut) {
        self.track_ops = self.track_ops.saturating_add(len64(out.report.ops.len()));
        self.lifecycle = self
            .lifecycle
            .saturating_add(len64(out.report.lifecycle.len()));
        for record in &out.report.lifecycle {
            if starts_track(record) {
                self.tracks_started = self.tracks_started.saturating_add(1);
            }
            if matches!(record, Lifecycle::Ended(_)) {
                self.tracks_ended = self.tracks_ended.saturating_add(1);
            }
        }
        self.samples = self.samples.saturating_add(len64(out.report.stored.len()));
        self.incident_events = self
            .incident_events
            .saturating_add(len64(out.incidents.len()));
        if out.snapshot.is_some() {
            self.snapshot_asks = self.snapshot_asks.saturating_add(1);
        }
    }
}

/// Whether `record` is a track's first lifecycle event: `Started`, or `Confirmed` of a track confirmed at its first
/// sample. A tracker track that parts from a sent track after its third hit starts a track already confirmed, and a run
/// gives a track one event, so that track has no `Started`.
pub(crate) fn starts_track(record: &Lifecycle) -> bool {
    match record {
        Lifecycle::Started(_) => true,
        Lifecycle::Confirmed(s) => s.confirmed_us == Some(s.start_us),
        Lifecycle::Changed(_) | Lifecycle::Ended(_) => false,
    }
}

fn len64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// A sink that counts what it receives per camera and keeps nothing: for tests.
/// Its `dropped_writes` is always 0.
#[derive(Debug, Default)]
pub struct CountingSink {
    counts: Mutex<Vec<SinkCounts>>,
    calls: AtomicU64,
}

impl CountingSink {
    /// An empty counting sink.
    pub fn new() -> CountingSink {
        CountingSink::default()
    }

    /// What was counted for the camera at `index` (all zero for a camera never seen).
    pub fn counts(&self, index: usize) -> SinkCounts {
        self.lock().get(index).copied().unwrap_or_default()
    }

    /// Calls of `picture` and `step` received, over every camera.
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SinkCounts>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with(&self, index: usize, f: impl FnOnce(&mut SinkCounts)) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let mut counts = self.lock();
        if counts.len() <= index {
            counts.resize(index.saturating_add(1), SinkCounts::default());
        }
        if let Some(entry) = counts.get_mut(index) {
            f(entry);
        }
    }
}

impl Sink for CountingSink {
    fn picture(&self, camera: CameraRef<'_>, out: PictureOut, _picture: &HeldPicture) {
        self.with(camera.index, |c| {
            c.pictures = c.pictures.saturating_add(1);
            if out.preview_due {
                c.previews_due = c.previews_due.saturating_add(1);
            }
            c.add_step(&out.step);
        });
    }

    fn step(&self, camera: CameraRef<'_>, out: StepOut, _picture: Option<&HeldPicture>) {
        self.with(camera.index, |c| {
            c.steps = c.steps.saturating_add(1);
            c.add_step(&out);
        });
    }

    fn dropped_writes(&self, _camera: CameraRef<'_>) -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use sw_geom::{Rect, VEHICLE};
    use sw_track::report::{ReportOut, TrackState};
    use uuid::Uuid;

    use super::*;

    fn state(id: u128, start_us: i64, confirmed_us: Option<i64>) -> TrackState {
        TrackState {
            id: Uuid::from_u128(id),
            class: VEHICLE,
            start_us,
            last_us: start_us,
            last_rect: Rect::new(0.1, 0.1, 0.1, 0.1).unwrap(),
            max_confidence: 0.8,
            confirmed_us,
            moved_us: None,
            counted_us: None,
            stationary_since_us: None,
            zones: Vec::new(),
            samples: 1,
            end: None,
        }
    }

    /// A track first seen at `Confirmed` (a tracker track that parts after its third hit) counts
    /// as started, so `tracks_ended` never exceeds `tracks_started`; a `Confirmed` after a `Started` does not count again.
    #[test]
    fn a_track_first_seen_confirmed_counts_as_started() {
        let mut counts = SinkCounts::default();
        let lifecycle = vec![
            Lifecycle::Started(state(1, 100, None)),
            Lifecycle::Confirmed(state(2, 100, Some(200))),
            Lifecycle::Confirmed(state(3, 300, Some(300))),
        ];
        counts.add_step(&StepOut {
            report: ReportOut {
                sample_us: 300,
                lifecycle,
                ..ReportOut::default()
            },
            ..StepOut::default()
        });
        assert_eq!(counts.tracks_started, 2);
        assert_eq!(counts.lifecycle, 3);
    }
}
