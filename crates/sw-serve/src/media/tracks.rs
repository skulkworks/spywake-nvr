//! Tracks on one live lane: the lane's subscription to its camera's track bus and where it stands in it.
//!
//! The lane keeps no queue. It holds one wait on the bus's broadcast ring (shared by every lane of the camera and
//! bounded at the bus's capacity, `TrackBus::CAPACITY` batches in the runtime), reads one batch at a time when it is
//! the socket's turn for one, and writes it out at once. A lane that falls behind by more than the ring loses
//! batches, sees the gap in their numbers, and re-seeds at its next key. So a lane's own memory for tracks is a
//! fixed few words plus the batch being written, however fast the bus and however slow the lane.
use crate::live_tracks::{AnalysedCamera, LiveTracks};
use std::{
    sync::Arc,
    task::{Context, Poll},
};
use sw_media::StreamKind;
use sw_track::report::Op;
use sw_track_bus::{Seed, TrackBatch, TrackBus, TrackItem, TrackSubscription};
use sw_wire::{BoxSample, MAX_TRACKS, Track, TrackOp};
use tokio_util::sync::ReusableBoxFuture;

/// One wait for the next bus item, owning the subscription and handing it back (as `live::Receive`).
type Receive = ReusableBoxFuture<'static, (Option<TrackItem>, TrackSubscription)>;
async fn receive(mut sub: TrackSubscription) -> (Option<TrackItem>, TrackSubscription) {
    (sub.next().await, sub)
}

struct Source {
    bus: TrackBus,
    receive: Receive,
    /// The `Timing` values for the next reset.
    timing: (u32, u32),
}

/// Where the lane stands in its bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// No bus and nothing pending: no tracks, zero Timing.
    Idle,
    /// The next key that is not a still must reset the lane into a fresh epoch, sending Timing and the seed; batches
    /// are dropped until then.
    Waiting,
    /// Seeded: batches of bus epoch `epoch` after `through` go out in the current lane epoch.
    Live { epoch: u64, through: u64 },
}

/// The tracks side of one live lane that asked for tracks.
pub(super) struct LaneTracks {
    camera: String,
    stream: StreamKind,
    source: Option<Source>,
    phase: Phase,
}

/// A ready batch for the lane to write, at its sample time.
pub(super) type Out = Arc<TrackBatch>;

impl LaneTracks {
    /// A lane on `camera`'s `stream`, subscribed at once to the bus `found` names (if it carries boxes for the
    /// stream), so no batch published after this is missed. Its first picture is a reset anyway.
    pub fn new(camera: &str, stream: StreamKind, found: Option<AnalysedCamera>) -> Self {
        let mut tracks = Self {
            camera: camera.to_owned(),
            stream,
            source: None,
            phase: Phase::Idle,
        };
        tracks.refresh(found);
        tracks
    }

    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Take the camera's current analysis. A change of bus (a new one, none any more, or one where there was none)
    /// subscribes to the new bus and makes the next key a reset, so the lane's Timing and seed come from it; the
    /// delay for the next Timing is updated either way. A closed bus (`TrackBus::close`, its camera removed) counts
    /// as none.
    ///
    /// A lane whose own bus has closed keeps reading it to its end, whatever the camera has now: the bus's last
    /// batches end every open track (operation 3), and they go out in the current lane epoch. The end then makes the
    /// next key a reset, which looks the camera up again (see [`LaneTracks::poll_next`]).
    pub fn refresh(&mut self, found: Option<AnalysedCamera>) {
        let found = found.filter(|c| c.carries(self.stream) && !c.bus.is_closed());
        match (&mut self.source, found) {
            (Some(s), Some(c)) if s.bus.same_bus(&c.bus) => s.timing = c.timing(),
            (Some(s), _) if s.bus.is_closed() => {}
            (None, None) => {}
            (source, found) => {
                *source = found.map(|c| Source {
                    timing: c.timing(),
                    receive: ReusableBoxFuture::new(receive(c.bus.subscribe())),
                    bus: c.bus,
                });
                self.phase = Phase::Waiting;
            }
        }
    }

    /// Look the camera up again through `lookup` (see [`LaneTracks::refresh`]).
    pub fn refresh_from(&mut self, lookup: Option<&dyn LiveTracks>) {
        let found = lookup.and_then(|l| l.camera(&self.camera));
        self.refresh(found);
    }

    /// Look the camera up again at a reset of the lane. The reset clears the client's overlays, so a closed bus's
    /// unread batches are not needed any more: the lane lets it go first, and its Timing and seed come from what the
    /// camera has now.
    pub fn refresh_at_reset(&mut self, lookup: Option<&dyn LiveTracks>) {
        if self.source.as_ref().is_some_and(|s| s.bus.is_closed()) {
            self.source = None;
        }
        self.refresh_from(lookup);
    }

    /// Whether the next key that is not a still must be made a reset.
    pub fn wants_reset(&self) -> bool {
        self.phase == Phase::Waiting
    }

    /// The Timing values for a reset now: the detector period and delay while a bus is subscribed, else zero.
    pub fn timing(&self) -> (u32, u32) {
        self.source.as_ref().map_or((0, 0), |s| s.timing)
    }

    /// The lane reset into a fresh epoch on a picture (`still` for a retained still key). For a picture that is not
    /// a still, returns the seed to send right after it, and from now on passes on the batches that follow the seed.
    /// After a still the next natural key resets again, so the lane seeds there instead.
    pub fn reset(&mut self, still: bool) -> Option<Seed> {
        let Some(source) = &self.source else {
            self.phase = Phase::Idle;
            return None;
        };
        if still {
            self.phase = Phase::Waiting;
            return None;
        }
        let seed = source.bus.seed();
        self.phase = Phase::Live {
            epoch: seed.epoch,
            through: seed.through_seq,
        };
        Some(seed)
    }

    /// The next bus item, as a batch to write now, or `Pending`. Items the lane must not send (before its seed,
    /// already in it, of an older bus epoch) are read and dropped here; a newer bus epoch, a lag or a closed bus
    /// makes the next key a reset.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Out> {
        loop {
            let Some(source) = self.source.as_mut() else {
                return Poll::Pending;
            };
            let (item, sub) = std::task::ready!(source.receive.poll(cx));
            match item {
                None => {
                    // The bus closed (its camera was removed) and the lane has read every batch it sent. No more
                    // tracks from it: reset at the next key, which looks the camera up again.
                    self.source = None;
                    self.phase = Phase::Waiting;
                    return Poll::Pending;
                }
                Some(item) => {
                    source.receive.set(receive(sub));
                    if let Some(batch) = self.accept(item) {
                        return Poll::Ready(batch);
                    }
                }
            }
        }
    }

    /// Whether `item` goes out on the lane now.
    ///
    /// Batch numbers run on without gaps across bus epochs, and a lane reads every batch published after its seed
    /// unless it lags, so a lost batch shows as a `seq` more than one past the last the lane passed on. That is the
    /// missed dependency, handled at the next key; a lag that lost only batches the seed already holds (a lane that
    /// re-seeded while behind) costs nothing, which `TrackItem::Lagged` alone could not tell.
    fn accept(&mut self, item: TrackItem) -> Option<Out> {
        let TrackItem::Batch(batch) = item else {
            return None;
        };
        let Phase::Live { epoch, through } = self.phase else {
            return None;
        };
        // In the seed already, or (of an older bus epoch) published before it.
        if batch.seq <= through || batch.epoch < epoch {
            return None;
        }
        if batch.seq > through.saturating_add(1) || batch.epoch > epoch {
            // Batches were lost, or the bus moved on: the batch ending the old epoch's tracks went out already (it
            // is of the old epoch), and the new epoch starts in a fresh lane epoch at the next key, from its seed.
            self.phase = Phase::Waiting;
            return None;
        }
        self.phase = Phase::Live {
            epoch,
            through: batch.seq,
        };
        Some(batch)
    }
}

/// The wire entry for one track op: every box through `Rect::quantised` and every confidence through `quantise`, so
/// no sample breaks `sw-wire`'s checks (positive extent, inside the picture).
fn entry(op: &Op) -> Track {
    match *op {
        Op::Measured {
            id,
            class,
            rect,
            confidence,
        } => {
            let [x, y, width, height] = rect.quantised();
            Track {
                id: id.into_bytes(),
                op: TrackOp::Measured(BoxSample {
                    class,
                    confidence: sw_geom::quantise(confidence),
                    x,
                    y,
                    width,
                    height,
                }),
            }
        }
        Op::End { id } => Track {
            id: id.into_bytes(),
            op: TrackOp::End,
        },
    }
}

/// The records of one batch: its ops in order at its time, at most `MAX_TRACKS` to a record.
pub(super) fn batch_records(batch: &TrackBatch) -> Vec<(i64, Vec<Track>)> {
    batch
        .ops
        .chunks(MAX_TRACKS)
        .map(|ops| (batch.sample_us, ops.iter().map(entry).collect()))
        .collect()
}

/// The records of a seed: every active track's samples, oldest first across all tracks (by id at one time), one
/// record per time, at most `MAX_TRACKS` to a record.
pub(super) fn seed_records(seed: &Seed) -> Vec<(i64, Vec<Track>)> {
    let mut samples: Vec<(i64, Track)> = seed
        .tracks
        .iter()
        .flat_map(|t| {
            t.samples.iter().map(|s| {
                (
                    s.at_us,
                    entry(&Op::Measured {
                        id: t.id,
                        class: t.class,
                        rect: s.rect,
                        confidence: s.confidence,
                    }),
                )
            })
        })
        .collect();
    samples.sort_by_key(|(at, track)| (*at, track.id));
    let mut records: Vec<(i64, Vec<Track>)> = Vec::new();
    for (at, track) in samples {
        match records.last_mut() {
            Some((t, entries)) if *t == at && entries.len() < MAX_TRACKS => entries.push(track),
            _ => records.push((at, vec![track])),
        }
    }
    records
}
