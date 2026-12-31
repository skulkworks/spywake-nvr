//! Per-camera fan-out of track ops to live lanes, modelled on `sw_ingest::PacketBus`.
//!
//! Every batch carries its picture's true time. Within a bus epoch the times never decrease; a batch whose time is
//! earlier than the previous batch's (a new cadence epoch after the clock went back, or the first ordinary time
//! after one bad far-future time) starts the next bus epoch. Before the epoch moves, the old epoch's tracks are
//! ended in it: the batch's `End` ops, and an `End` for every other track the seed still holds, go out first as a
//! batch of the old epoch at its last time; the batch's remaining ops then go out in the new epoch. The live boxes on
//! media lanes map a change of bus epoch to a fresh lane epoch.
//!
//! A bus is closed when its camera is removed from the runtime ([`TrackBus::close`]): its subscribers read what was
//! already published and then see the end of the bus, whoever still holds a clone of it.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sw_geom::{ClassCode, Rect, Us};
use sw_track::report::Op;
use tokio::sync::broadcast;
use uuid::Uuid;

/// One batch of track ops from one step output, as the step emitted them (every `Measured` op, then every `End`
/// op, each ordered by id).
#[derive(Clone, Debug, PartialEq)]
pub struct TrackBatch {
    /// Position of this batch on its bus, from 1, with no gaps.
    pub seq: u64,
    /// The bus epoch, from 0. It moves by one when a batch's time is earlier than the previous batch's; media lanes
    /// start a fresh lane epoch when it moves.
    pub epoch: u64,
    /// The analysed picture's time, µs; never earlier than the previous batch's of the same epoch. The batch that
    /// ends the old epoch's tracks before the epoch moves carries the old epoch's last time.
    pub sample_us: Us,
    /// The ops.
    pub ops: Vec<Op>,
}

/// One measured sample of a track kept for the seed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeedSample {
    /// Sample time, µs (the batch's `sample_us`).
    pub at_us: Us,
    /// Measured box.
    pub rect: Rect,
    /// Detector confidence.
    pub confidence: f32,
}

/// The last two distinct-time samples of one active track.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackSeed {
    /// Track id.
    pub id: Uuid,
    /// Track class.
    pub class: ClassCode,
    /// One or two samples, oldest first, at distinct times.
    pub samples: Vec<SeedSample>,
}

/// Every active track's last two samples, as of batch `through_seq`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seed {
    /// The last batch the seed includes (0 before any batch); later batches carry what follows it.
    pub through_seq: u64,
    /// The bus epoch of `through_seq` (see [`TrackBatch::epoch`]); the seed holds only this epoch's tracks.
    pub epoch: u64,
    /// Active tracks of the current epoch, ordered by id.
    pub tracks: Vec<TrackSeed>,
}

/// What a [`TrackSubscription`] receives.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackItem {
    /// The next batch.
    Batch(Arc<TrackBatch>),
    /// The subscriber fell behind and this many batches were lost to it; read [`TrackSubscription::seed`] and skip
    /// batches whose `seq` is at or before its `through_seq`.
    Lagged(u64),
}

struct BusState {
    seq: u64,
    epoch: u64,
    last_us: Option<Us>,
    tracks: BTreeMap<Uuid, TrackSeed>,
    /// `None` once the bus is closed: nothing more is published and subscribers see the end.
    tx: Option<broadcast::Sender<Arc<TrackBatch>>>,
}

/// One camera's track bus: keeps each active track's last two distinct-time samples and broadcasts every batch to
/// any number of subscribers without ever waiting for them. Cloning shares the bus.
#[derive(Clone)]
pub struct TrackBus {
    state: Arc<Mutex<BusState>>,
}

impl std::fmt::Debug for TrackBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.lock();
        f.debug_struct("TrackBus")
            .field("seq", &state.seq)
            .field("active", &state.tracks.len())
            .finish()
    }
}

impl Default for TrackBus {
    fn default() -> Self {
        TrackBus::new(TrackBus::CAPACITY)
    }
}

impl TrackBus {
    /// Batches a subscriber may fall behind by before it lags, for the runtime's buses (as `PacketBus`'s 128).
    pub const CAPACITY: usize = 128;

    /// A bus whose subscribers lag after `capacity` unread batches (clamped to 1..=65,536).
    pub fn new(capacity: usize) -> TrackBus {
        let (tx, _) = broadcast::channel(capacity.clamp(1, 65_536));
        TrackBus {
            state: Arc::new(Mutex::new(BusState {
                seq: 0,
                epoch: 0,
                last_us: None,
                tracks: BTreeMap::new(),
                tx: Some(tx),
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BusState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Publishes one batch of ops at `sample_us` and updates the seed: a `Measured` op adds a sample to its track
    /// (replacing the newest when it has the same time, and keeping two), an `End` op removes the track. A time
    /// earlier than the previous batch's starts a new epoch (see the module's text), which publishes up to two batches.
    /// Returns the last batch's `seq`, or `None` for an empty `ops` (nothing is published). Never waits for a
    /// subscriber. A closed bus publishes nothing and returns `None`.
    pub fn publish(&self, sample_us: Us, mut ops: Vec<Op>) -> Option<u64> {
        if ops.is_empty() {
            return None;
        }
        let mut state = self.lock();
        state.tx.as_ref()?;
        if let Some(last) = state.last_us
            && sample_us < last
        {
            ops = self.close_epoch(&mut state, last, ops);
            if ops.is_empty() {
                return Some(state.seq);
            }
        }
        state.last_us = Some(sample_us);
        for op in &ops {
            match *op {
                Op::Measured {
                    id,
                    class,
                    rect,
                    confidence,
                } => {
                    let track = state.tracks.entry(id).or_insert_with(|| TrackSeed {
                        id,
                        class,
                        samples: Vec::with_capacity(2),
                    });
                    // A person found to be riding becomes a cyclist or a motorcyclist, an animal gets or loses its name.
                    track.class = class;
                    let sample = SeedSample {
                        at_us: sample_us,
                        rect,
                        confidence,
                    };
                    match track.samples.last_mut() {
                        Some(last) if last.at_us == sample_us => *last = sample,
                        _ => track.samples.push(sample),
                    }
                    if track.samples.len() > 2 {
                        track.samples.remove(0);
                    }
                }
                Op::End { id } => {
                    state.tracks.remove(&id);
                }
            }
        }
        Some(self.send(&mut state, sample_us, ops))
    }

    /// Ends the current epoch at `last_us` and moves to the next one. Publishes, in the old epoch, the `End` ops of
    /// `ops` for tracks the batch does not also measure, with an `End` for every other track the seed holds; returns
    /// the rest of `ops`, for the new epoch, which starts with no time.
    fn close_epoch(&self, state: &mut BusState, last_us: Us, ops: Vec<Op>) -> Vec<Op> {
        let measured: Vec<Uuid> = ops
            .iter()
            .filter_map(|op| match op {
                Op::Measured { id, .. } => Some(*id),
                Op::End { .. } => None,
            })
            .collect();
        let (mut ends, rest): (Vec<Op>, Vec<Op>) = ops
            .into_iter()
            .partition(|op| matches!(op, Op::End { id } if !measured.contains(id)));
        for id in state.tracks.keys() {
            if !ends
                .iter()
                .any(|op| matches!(op, Op::End { id: e } if e == id))
            {
                ends.push(Op::End { id: *id });
            }
        }
        ends.sort_by_key(|op| match op {
            Op::End { id } | Op::Measured { id, .. } => *id,
        });
        state.tracks.clear();
        if !ends.is_empty() {
            self.send(state, last_us, ends);
        }
        state.epoch = state.epoch.saturating_add(1);
        // The new epoch has published nothing yet, so any time may follow.
        state.last_us = None;
        rest
    }

    /// Sends one batch of the current epoch. Sent under the lock so batches enter the channel in seq order; `send`
    /// never waits, and an error only means nobody is subscribed.
    fn send(&self, state: &mut BusState, sample_us: Us, ops: Vec<Op>) -> u64 {
        state.seq = state.seq.saturating_add(1);
        let seq = state.seq;
        let batch = Arc::new(TrackBatch {
            seq,
            epoch: state.epoch,
            sample_us,
            ops,
        });
        if let Some(tx) = &state.tx {
            let _ = tx.send(batch);
        }
        seq
    }

    /// The current seed.
    pub fn seed(&self) -> Seed {
        let state = self.lock();
        Seed {
            through_seq: state.seq,
            epoch: state.epoch,
            tracks: state.tracks.values().cloned().collect(),
        }
    }

    /// Subscribes to every batch published from now on. A subscription to a closed bus ends at once.
    pub fn subscribe(&self) -> TrackSubscription {
        let state = self.lock();
        let rx = match &state.tx {
            Some(tx) => tx.subscribe(),
            None => broadcast::channel(1).1,
        };
        drop(state);
        TrackSubscription {
            rx,
            bus: self.clone(),
        }
    }

    /// Closes the bus (its camera was removed): the seed is cleared, nothing more is published, and every
    /// subscriber reads the batches already sent and then sees the end (`None` from [`TrackSubscription::next`]).
    pub fn close(&self) {
        let mut state = self.lock();
        state.tx = None;
        state.tracks.clear();
    }

    /// Whether [`TrackBus::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.lock().tx.is_none()
    }

    /// Active tracks in the seed.
    pub fn active(&self) -> usize {
        self.lock().tracks.len()
    }

    /// Whether `other` is this bus or a clone of it, so a live lane can tell when its camera was given a new bus.
    pub fn same_bus(&self, other: &TrackBus) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }
}

/// A subscriber of a [`TrackBus`].
pub struct TrackSubscription {
    rx: broadcast::Receiver<Arc<TrackBatch>>,
    bus: TrackBus,
}

impl TrackSubscription {
    /// The next item; `None` once the bus is gone.
    pub async fn next(&mut self) -> Option<TrackItem> {
        match self.rx.recv().await {
            Ok(batch) => Some(TrackItem::Batch(batch)),
            Err(broadcast::error::RecvError::Lagged(n)) => Some(TrackItem::Lagged(n)),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }

    /// The next item if one is ready, without waiting; `None` when none is ready or the bus is gone.
    pub fn try_next(&mut self) -> Option<TrackItem> {
        match self.rx.try_recv() {
            Ok(batch) => Some(TrackItem::Batch(batch)),
            Err(broadcast::error::TryRecvError::Lagged(n)) => Some(TrackItem::Lagged(n)),
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                None
            }
        }
    }

    /// The bus's current seed (see [`TrackItem::Lagged`]).
    pub fn seed(&self) -> Seed {
        self.bus.seed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_geom::{CYCLIST, PERSON};

    #[test]
    fn a_closed_bus_publishes_nothing_and_its_subscribers_see_the_end() {
        let bus = TrackBus::new(16);
        let mut sub = bus.subscribe();
        let rect = Rect::new(0.1, 0.1, 0.2, 0.2).unwrap();
        let id = Uuid::from_u128(1);
        let measured = Op::Measured {
            id,
            class: PERSON,
            rect,
            confidence: 0.9,
        };
        assert!(bus.publish(1_000, vec![measured]).is_some());
        assert!(bus.publish(2_000, vec![Op::End { id }]).is_some());
        assert!(!bus.is_closed());
        bus.close();
        assert!(bus.is_closed());
        assert_eq!(bus.active(), 0);
        assert!(bus.publish(3_000, vec![measured]).is_none());
        let tokio = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        // The batches sent before the close, then the end.
        let mut batches = 0;
        tokio.block_on(async {
            while let Some(item) = sub.next().await {
                assert!(matches!(item, TrackItem::Batch(_)));
                batches += 1;
            }
        });
        assert_eq!(batches, 2);
        // A subscription after the close ends at once.
        let mut late = bus.subscribe();
        assert!(tokio.block_on(late.next()).is_none());
    }

    fn measured(id: u128, x: f32) -> Op {
        Op::Measured {
            id: Uuid::from_u128(id),
            class: PERSON,
            rect: Rect::new(x, 0.4, 0.05, 0.2).unwrap(),
            confidence: 0.8,
        }
    }

    #[test]
    fn fast_subscriber_gets_every_batch_and_slow_one_lags_then_reads_the_seed() {
        let bus = TrackBus::new(8);
        let mut fast = bus.subscribe();
        let mut slow = bus.subscribe();
        let mut fast_seen = Vec::new();
        for n in 0..40_i64 {
            let x = 0.1 + 0.01 * n as f32;
            let mut ops = vec![measured(1, x), measured(2, x)];
            if n == 39 {
                ops.push(Op::End {
                    id: Uuid::from_u128(1),
                });
            }
            let seq = bus.publish(n * 100_000, ops).unwrap();
            assert_eq!(seq, u64::try_from(n).unwrap() + 1);
            while let Some(item) = fast.try_next() {
                match item {
                    TrackItem::Batch(b) => fast_seen.push((b.seq, b.sample_us)),
                    TrackItem::Lagged(_) => panic!("fast subscriber lagged"),
                }
            }
        }
        assert_eq!(fast_seen.len(), 40);
        assert!(
            fast_seen
                .windows(2)
                .all(|w| w[0].0 + 1 == w[1].0 && w[0].1 <= w[1].1)
        );

        // The slow one never read: it learns it lagged, then gets the newest 8.
        let Some(TrackItem::Lagged(lost)) = slow.try_next() else {
            panic!("slow subscriber did not lag");
        };
        assert_eq!(lost, 32);
        let seed = slow.seed();
        assert_eq!(seed.through_seq, 40);
        assert_eq!(seed.tracks.len(), 1, "track 1 ended");
        let t2 = &seed.tracks[0];
        assert_eq!(t2.id, Uuid::from_u128(2));
        let times: Vec<Us> = t2.samples.iter().map(|s| s.at_us).collect();
        assert_eq!(times, vec![3_800_000, 3_900_000]);
        let mut rest = Vec::new();
        while let Some(TrackItem::Batch(b)) = slow.try_next() {
            rest.push(b.seq);
        }
        assert_eq!(rest, (33..=40).collect::<Vec<_>>());
    }

    fn end(id: u128) -> Op {
        Op::End {
            id: Uuid::from_u128(id),
        }
    }

    fn batches(sub: &mut TrackSubscription) -> Vec<Arc<TrackBatch>> {
        let mut out = Vec::new();
        while let Some(TrackItem::Batch(b)) = sub.try_next() {
            out.push(b);
        }
        out
    }

    #[test]
    fn a_far_future_time_does_not_pin_later_batches() {
        const SEC: Us = 1_000_000;
        let bus = TrackBus::new(16);
        let mut sub = bus.subscribe();
        bus.publish(3_600 * SEC, vec![measured(1, 0.1)]);
        bus.publish(3_600 * SEC, vec![end(1)]);
        bus.publish(SEC, vec![measured(2, 0.2)]);
        bus.publish(2 * SEC, vec![measured(2, 0.3)]);
        let times: Vec<Us> = batches(&mut sub).iter().map(|b| b.sample_us).collect();
        assert_eq!(times, vec![3_600 * SEC, 3_600 * SEC, SEC, 2 * SEC]);
        let seed = bus.seed();
        assert_eq!(seed.tracks.len(), 1);
        let samples: Vec<Us> = seed.tracks[0].samples.iter().map(|s| s.at_us).collect();
        assert_eq!(samples, vec![SEC, 2 * SEC]);
        assert_eq!(seed.epoch, 1);
    }

    #[test]
    fn a_backward_time_starts_a_new_epoch_once_and_ends_the_old_tracks_in_it() {
        let bus = TrackBus::new(16);
        bus.publish(1_000, vec![measured(1, 0.1), measured(2, 0.1)]);
        bus.publish(2_000, vec![measured(1, 0.2), measured(2, 0.2)]);
        let mut sub = bus.subscribe();
        // The step ends track 1 with the new epoch's first picture; track 2 was left live (it is ended for it).
        bus.publish(500, vec![measured(8, 0.5), end(1)]);
        bus.publish(600, vec![measured(8, 0.6)]);
        let seed = bus.seed();
        let ids: Vec<Uuid> = seed.tracks.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![Uuid::from_u128(8)]);
        assert_eq!(seed.tracks[0].samples.len(), 2);
        let got = batches(&mut sub);
        let times: Vec<Us> = got.iter().map(|b| b.sample_us).collect();
        assert_eq!(times, vec![2_000, 500, 600]);
        assert_eq!(got[0].ops, vec![end(1), end(2)]);
        assert_eq!(got[1].ops, vec![measured(8, 0.5)]);
        let epochs: Vec<u64> = got.iter().map(|b| b.epoch).collect();
        assert_eq!(epochs, vec![0, 1, 1], "the epoch moved once");
        assert_eq!(seed.epoch, 1);
    }

    #[test]
    fn an_end_only_backward_batch_starts_the_new_epoch_with_no_time_yet() {
        let bus = TrackBus::new(16);
        let mut sub = bus.subscribe();
        bus.publish(2_000, vec![measured(1, 0.1)]);
        bus.publish(500, vec![end(1)]);
        bus.publish(600, vec![measured(2, 0.6)]);
        let got = batches(&mut sub);
        let epochs: Vec<u64> = got.iter().map(|b| b.epoch).collect();
        let times: Vec<Us> = got.iter().map(|b| b.sample_us).collect();
        assert_eq!(epochs, vec![0, 0, 1], "no empty epoch is skipped");
        assert_eq!(times, vec![2_000, 2_000, 600]);
        assert_eq!(bus.seed().epoch, 1);
    }

    #[test]
    fn a_second_end_only_batch_after_a_backward_time_keeps_the_epoch_and_its_own_time() {
        let bus = TrackBus::new(16);
        let mut sub = bus.subscribe();
        bus.publish(2_000, vec![measured(1, 0.1)]);
        bus.publish(500, vec![end(1)]);
        bus.publish(600, vec![end(99)]);
        let got = batches(&mut sub);
        let stamped: Vec<(u64, Us)> = got.iter().map(|b| (b.epoch, b.sample_us)).collect();
        assert!(
            !stamped.contains(&(1, 2_000)),
            "no batch of the new epoch carries the old epoch's time: {stamped:?}"
        );
        assert_eq!(bus.seed().epoch, 1);
    }

    /// A person found to be riding is a cyclist to whoever joins from then on, too.
    #[test]
    fn the_seed_has_a_tracks_class_as_last_published() {
        let bus = TrackBus::new(4);
        bus.publish(1_000, vec![measured(1, 0.1)]);
        let mut rides = measured(1, 0.2);
        if let Op::Measured { class, .. } = &mut rides {
            *class = CYCLIST;
        }
        bus.publish(2_000, vec![rides]);
        let seed = bus.seed();
        assert_eq!((seed.tracks.len(), seed.tracks[0].class), (1, CYCLIST));
    }

    #[test]
    fn same_bus_holds_for_clones_only() {
        let bus = TrackBus::new(4);
        assert!(bus.same_bus(&bus.clone()));
        assert!(!bus.same_bus(&TrackBus::new(4)));
    }

    #[test]
    fn seed_keeps_distinct_times_and_an_empty_batch_publishes_nothing() {
        let bus = TrackBus::new(4);
        bus.publish(1_000, vec![measured(7, 0.1)]);
        bus.publish(1_000, vec![measured(7, 0.2)]);
        let seed = bus.seed();
        assert_eq!(seed.tracks[0].samples.len(), 1);
        assert!((seed.tracks[0].samples[0].rect.x - 0.2).abs() < 1e-6);
        bus.publish(2_000, vec![measured(7, 0.3)]);
        assert_eq!(bus.seed().tracks[0].samples.len(), 2);
        assert_eq!(bus.publish(3_000, Vec::new()), None);
        assert_eq!(bus.seed().through_seq, 3);
        assert_eq!(bus.active(), 1);
    }
}
