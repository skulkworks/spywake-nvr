//! Bounded, keyframe-aligned pre-roll and in-process live fan-out.
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
};
pub use sw_media::MAX_STREAM_BYTES;
use sw_media::{AccessUnit, UnitSource};
use tokio::sync::broadcast;

const INITIAL_GOP_CAPACITY: usize = 16;

struct Gop {
    frames: Vec<AccessUnit>,
    payload_bytes: usize,
    bytes: usize,
}
impl Gop {
    fn new() -> Self {
        Self {
            frames: Vec::new(),
            payload_bytes: 0,
            bytes: 0,
        }
    }
    fn single(key: AccessUnit) -> Self {
        let payload_bytes = key.data.len();
        let frames = vec![key];
        let bytes = Self::charge(frames.capacity(), payload_bytes);
        Self {
            frames,
            payload_bytes,
            bytes,
        }
    }
    /// Bytes charged for a group: every allocated [`AccessUnit`] slot in its array plus its retained payloads, so
    /// vector doubling cannot reserve memory past [`MAX_STREAM_BYTES`].
    fn charge(slot_capacity: usize, payload_bytes: usize) -> usize {
        slot_capacity
            .saturating_mul(std::mem::size_of::<AccessUnit>())
            .saturating_add(payload_bytes)
    }
    fn current_charge(&self) -> usize {
        Self::charge(self.frames.capacity(), self.payload_bytes)
    }
    /// Capacity needed for one more picture. The caller checks the charge before reserving it.
    fn next_capacity(&self) -> usize {
        let capacity = self.frames.capacity();
        if self.frames.len() == capacity {
            capacity.saturating_mul(2)
        } else {
            capacity
        }
    }
    /// Appends a picture after the caller has made room for its charge.
    fn push(&mut self, u: AccessUnit, capacity: usize) -> usize {
        let before = self.bytes;
        if capacity > self.frames.capacity() {
            self.frames.reserve_exact(capacity - self.frames.len());
        }
        self.payload_bytes = self.payload_bytes.saturating_add(u.data.len());
        self.frames.push(u);
        self.bytes = self.current_charge();
        self.bytes - before
    }
}
#[derive(Default)]
struct Ring {
    groups: VecDeque<Gop>,
    bytes: usize,
    #[cfg(test)]
    peak_bytes: usize,
    truncated: bool,
    newest_key: Option<std::time::Instant>,
    /// When the newest picture published arrived (`arrival_us`), kept or not.
    newest_arrival_us: Option<i64>,
}
impl Ring {
    fn pop_oldest_group(&mut self) {
        if let Some(old) = self.groups.pop_front() {
            self.bytes -= old.bytes;
        }
    }
    fn clear_groups(&mut self) {
        self.groups.clear();
        self.bytes = 0;
        self.truncated = false;
    }
    /// Retains a picture after the caller has made room for it.
    fn push(&mut self, u: &AccessUnit, capacity: usize) {
        if u.key {
            self.groups.push_back(Gop::new());
        }
        // A key starts a group above, and the caller only passes a delta when a group exists.
        let group = self.groups.back_mut().expect("picture has a group");
        self.bytes += group.push(u.clone(), capacity);
        #[cfg(test)]
        {
            self.peak_bytes = self.peak_bytes.max(self.bytes);
        }
    }
    /// Drops the old picture array before allocating the one-slot replacement. The retained key already fits.
    fn truncate_newest_to_key(&mut self) {
        if let Some(mut newest) = self.groups.pop_back() {
            self.clear_groups();
            self.truncated = true;
            let key = newest.frames.swap_remove(0);
            drop(newest);
            let kept = Gop::single(key);
            self.bytes = kept.bytes;
            self.groups.push_back(kept);
        }
    }
}

/// One stream's recent GOPs. Publishers never wait for subscribers.
#[derive(Clone)]
pub struct PacketBus {
    /// This bus's identity, shared by its clones and never given to another bus ([`PacketBus::id`]).
    id: u64,
    ring: Arc<Mutex<Ring>>,
    tx: broadcast::Sender<LiveItem>,
    /// How far back, from the newest picture, whole groups are kept; shared by every clone and changed in place by
    /// [`PacketBus::set_pre_us`].
    pre_us: Arc<AtomicI64>,
    max_bytes: usize,
}
/// A complete keyframe-aligned prefix. A truncated snapshot contains one still.
pub struct Snapshot {
    /// Ordered access units from the selected keyframe onward.
    pub frames: Vec<AccessUnit>,
    /// Deltas after the retained keyframe were discarded.
    pub truncated: bool,
}
/// An atomic snapshot followed by bounded live delivery.
pub struct Subscription {
    /// Take this whole prefix before consuming the live continuation.
    pub snapshot: Snapshot,
    rx: broadcast::Receiver<LiveItem>,
    waiting: bool,
    ring: Arc<Mutex<Ring>>,
}
/// One live delivery or a reason to reset the subscriber's decoder.
#[derive(Clone)]
pub enum LiveItem {
    /// Encoded picture.
    Frame(AccessUnit),
    /// A dependency was lost at ingest.
    Discontinuity,
    /// The subscriber fell behind by this many broadcast items.
    Lagged(u64),
    /// The source reconnected or its parameters changed.
    SourceReset,
}
impl Subscription {
    /// Age of the source's newest key, including while waiting for a fresh key.
    pub fn newest_key_age(&self) -> Option<std::time::Duration> {
        self.ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .newest_key
            .map(|t| t.elapsed())
    }
    /// Receive one control item or decodable picture. After a reset deltas wait for a key.
    pub async fn next_item(&mut self) -> Option<LiveItem> {
        loop {
            let item = match self.rx.recv().await {
                Ok(item) => item,
                Err(broadcast::error::RecvError::Lagged(n)) => LiveItem::Lagged(n),
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            match &item {
                LiveItem::Frame(u) if self.waiting && !u.key => continue,
                LiveItem::Frame(_) => self.waiting = false,
                _ => self.waiting = true,
            }
            return Some(item);
        }
    }
    /// Receive the next decodable picture. After lag or loss, resume on a keyframe.
    pub async fn next(&mut self) -> Option<AccessUnit> {
        loop {
            if let LiveItem::Frame(unit) = self.next_item().await? {
                return Some(unit);
            }
        }
    }
}
impl PacketBus {
    /// Retain enough whole GOPs for the requested pre-roll within [`MAX_STREAM_BYTES`].
    pub fn new(pre_us: i64) -> Self {
        /// The next bus's identity.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            ring: Arc::default(),
            tx: broadcast::channel(128).0,
            pre_us: Arc::new(AtomicI64::new(pre_us.max(0))),
            max_bytes: MAX_STREAM_BYTES,
        }
    }
    /// This bus's identity: the same for every clone, and different for every other bus in this process, so what was
    /// taken from a bus (a picture made from its key, say) can be told apart from what a bus replacing it holds, whose
    /// sequence numbers may start again from zero.
    pub fn id(&self) -> u64 {
        self.id
    }
    /// Start a new decodable interval after a disconnect or codec change.
    pub fn reset(&self) {
        self.boundary(LiveItem::SourceReset);
    }
    /// Mark an interrupted decode chain while the RTSP session remains connected.
    pub fn discontinuity(&self) {
        self.boundary(LiveItem::Discontinuity);
    }
    fn boundary(&self, event: LiveItem) {
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.truncate_newest_to_key();
        let _ = self.tx.send(event);
    }
    /// Remember a picture and publish it to active subscribers.
    pub fn publish(&self, u: AccessUnit) {
        let mut r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if u.key {
            r.newest_key = Some(std::time::Instant::now());
            let key_charge = Gop::charge(1, u.data.len());
            if key_charge > self.max_bytes {
                r.clear_groups();
                r.truncated = true;
            } else {
                if r.truncated {
                    r.clear_groups();
                }
                let initial_charge = Gop::charge(INITIAL_GOP_CAPACITY, u.data.len());
                let (capacity, charge) = if initial_charge <= self.max_bytes {
                    (INITIAL_GOP_CAPACITY, initial_charge)
                } else {
                    (1, key_charge)
                };
                self.evict(&mut r, u.wall_us, charge, true);
                r.push(&u, capacity);
            }
        } else if !r.truncated
            && let Some(group) = r.groups.back()
        {
            let capacity = group.next_capacity();
            let charge = Gop::charge(capacity, group.payload_bytes.saturating_add(u.data.len()));
            let growth = charge - group.bytes;
            self.evict(&mut r, u.wall_us, growth, false);
            if r.bytes.saturating_add(growth) <= self.max_bytes {
                r.push(&u, capacity);
            } else {
                r.truncate_newest_to_key();
            }
        }
        r.newest_arrival_us = Some(u.arrival_us);
        let _ = self.tx.send(LiveItem::Frame(u));
    }
    /// Drops oldest groups past the pre-roll window or to make room for `growth`. An incoming key starts a new
    /// group, so all existing groups may be evicted. Otherwise, the newest group stays.
    fn evict(&self, r: &mut Ring, newest_us: i64, growth: usize, starts_group: bool) {
        let from = newest_us.saturating_sub(self.pre_us.load(Ordering::Relaxed));
        let keep = usize::from(!starts_group);
        while r.groups.len() > keep {
            let next_start = r.groups.get(1).map_or(newest_us, |g| g.frames[0].wall_us);
            if next_start > from && r.bytes.saturating_add(growth) <= self.max_bytes {
                break;
            }
            r.pop_oldest_group();
        }
    }
    /// When the oldest picture kept was taken. None with none.
    pub fn oldest_us(&self) -> Option<i64> {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.groups.front().map(|g| g.frames[0].wall_us)
    }
    /// Whether the ring still contains the uninterrupted continuation of a saved sequence.
    pub fn can_continue(&self, sequence: u64) -> bool {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        !ring.truncated
            && ring
                .groups
                .front()
                .is_some_and(|g| g.frames[0].sequence <= sequence.saturating_add(1))
    }
    /// Age of the newest retained keyframe, measured with the monotonic clock.
    pub fn newest_key_age(&self) -> Option<std::time::Duration> {
        self.ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .newest_key
            .map(|t| t.elapsed())
    }
    /// When the newest picture published on the bus arrived (its `arrival_us`), whether or not the ring kept it: a
    /// group that outgrows the ring's frame or byte limits keeps only its key picture while the deltas after it go on
    /// arriving, so the newest picture kept can be much older than the stream's newest. `None` before any picture.
    pub fn newest_arrival_us(&self) -> Option<i64> {
        self.ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .newest_arrival_us
    }
    /// How far back the ring keeps whole groups, as [`PacketBus::new`] or [`PacketBus::set_pre_us`] last set it.
    pub fn pre_us(&self) -> i64 {
        self.pre_us.load(Ordering::Relaxed)
    }
    /// Changes how far back the ring keeps whole groups, for every clone of the bus, keeping its subscribers. A
    /// shorter reach drops the groups beyond it at once, back from the newest picture held; a longer one keeps
    /// groups from now on and cannot bring back those already dropped, so the full reach is there only once it has had
    /// time to fill.
    pub fn set_pre_us(&self, pre_us: i64) {
        let mut r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        self.pre_us.store(pre_us.max(0), Ordering::Relaxed);
        let newest = r
            .groups
            .back()
            .and_then(|g| g.frames.last())
            .map(|u| u.wall_us);
        if let Some(newest) = newest {
            self.evict(&mut r, newest, 0, false);
        }
    }
    /// Snapshot pre-roll from the last key at or before the requested time, or the oldest retained key.
    pub fn since(&self, wall: i64) -> Snapshot {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        Self::snapshot(&ring, wall)
    }
    /// The newest retained key picture and the newest picture's arrival time (`arrival_us`, kept or not), read under
    /// one lock without cloning the rest of the group.
    pub fn newest_key(&self) -> (Option<AccessUnit>, Option<i64>) {
        let r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let key = r
            .groups
            .back()
            .and_then(|g| g.frames.first())
            .filter(|u| u.key)
            .cloned();
        (key, r.newest_arrival_us)
    }
    /// Inspects the retained groups from the last key at or before `wall` (or the oldest retained group) under one
    /// lock without cloning pictures. `f` receives `(truncated, groups)`, each slice being one group in decode order.
    pub fn inspect_since<R>(&self, wall: i64, f: impl FnOnce(bool, &[&[AccessUnit]]) -> R) -> R {
        let r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let i = r
            .groups
            .iter()
            .rposition(|g| g.frames[0].wall_us <= wall)
            .unwrap_or(0);
        let slices: Vec<&[AccessUnit]> = r
            .groups
            .iter()
            .skip(i)
            .map(|g| g.frames.as_slice())
            .collect();
        f(r.truncated, &slices)
    }
    fn snapshot(r: &Ring, wall: i64) -> Snapshot {
        let i = r
            .groups
            .iter()
            .rposition(|g| g.frames[0].wall_us <= wall)
            .unwrap_or(0);
        Snapshot {
            frames: r
                .groups
                .iter()
                .skip(i)
                .flat_map(|g| g.frames.iter().cloned())
                .collect(),
            truncated: r.truncated,
        }
    }
}
/// Every item published on a bus from the moment of subscribing, unfiltered and with no prefix: for a reader that
/// only needs to know that something was published.
pub struct Announcements {
    rx: broadcast::Receiver<LiveItem>,
}
impl Announcements {
    /// The next item; falling behind is reported as `Lagged`. None once the bus is gone.
    pub async fn next(&mut self) -> Option<LiveItem> {
        match self.rx.recv().await {
            Ok(item) => Some(item),
            Err(broadcast::error::RecvError::Lagged(n)) => Some(LiveItem::Lagged(n)),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}
impl PacketBus {
    /// Subscribe to every later item, pictures included, with no snapshot and no wait for a key.
    pub fn announcements(&self) -> Announcements {
        Announcements {
            rx: self.tx.subscribe(),
        }
    }
    /// Join the latest GOP within a subscriber's available byte budget and frame limit. If the complete
    /// prefix does not fit, retain only its key, or wait for a future key when that is too large (or `max_frames == 0`).
    pub fn subscribe_bounded(&self, budget: usize, max_frames: usize) -> Subscription {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = Snapshot {
            frames: Vec::new(),
            truncated: ring.truncated,
        };
        if let Some(group) = ring.groups.back() {
            let retained = |u: &AccessUnit| {
                u.data
                    .len()
                    .saturating_add(u.parameters.sample_entry.len())
                    .saturating_add(std::mem::size_of::<AccessUnit>())
            };
            if group.frames.len() <= max_frames
                && group
                    .frames
                    .iter()
                    .try_fold(0usize, |n, u| n.checked_add(retained(u)))
                    .is_some_and(|n| n <= budget)
            {
                snapshot.frames = group.frames.clone();
            } else {
                snapshot.truncated = true;
                if max_frames > 0
                    && let Some(key) = group.frames.first().filter(|key| retained(key) <= budget)
                {
                    snapshot.frames.push(key.clone());
                }
            }
        }
        Subscription {
            ring: self.ring.clone(),
            waiting: snapshot.truncated || snapshot.frames.is_empty(),
            rx: self.tx.subscribe(),
            snapshot,
        }
    }
}

impl UnitSource for PacketBus {
    type Subscription = Subscription;
    fn subscribe(&self) -> Subscription {
        self.subscribe_bounded(usize::MAX, usize::MAX)
    }
}

#[cfg(test)]
fn frame_bytes(u: &AccessUnit) -> usize {
    sw_media::access_unit_bytes(u.data.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use sw_media::{Codec, Parameters};
    #[test]
    fn a_bus_keeps_its_identity_across_clones_and_another_bus_has_its_own() {
        let bus = PacketBus::new(0);
        let clone = bus.clone();
        bus.reset();
        assert_eq!(clone.id(), bus.id());
        assert_ne!(PacketBus::new(0).id(), bus.id());
    }
    #[test]
    fn the_newest_arrival_counts_pictures_the_ring_did_not_keep() {
        let mut bus = PacketBus::new(0);
        bus.max_bytes = 20 * frame_bytes(&frame(1, true));
        assert_eq!(bus.newest_arrival_us(), None);
        bus.publish(frame(1, true));
        assert_eq!(bus.newest_arrival_us(), Some(frame(1, true).arrival_us));
        // A group larger than the ring's byte limit: only its key picture stays, and the deltas keep arriving.
        for sequence in 2..=600 {
            bus.publish(frame(sequence, false));
        }
        let kept = bus.since(i64::MAX);
        assert!(kept.truncated);
        assert_eq!(kept.frames.len(), 1);
        assert_eq!(bus.newest_arrival_us(), Some(frame(600, false).arrival_us));
        // A disconnect keeps the newest arrival: nothing new has arrived since.
        bus.reset();
        assert_eq!(bus.newest_arrival_us(), Some(frame(600, false).arrival_us));
        bus.publish(frame(601, true));
        assert_eq!(bus.newest_arrival_us(), Some(frame(601, true).arrival_us));
    }
    pub(super) fn frame(sequence: u64, key: bool) -> AccessUnit {
        AccessUnit {
            data: bytes::Bytes::from_static(b"picture"),
            parameters: Arc::new(Parameters {
                codec: Codec::H264,
                sample_entry: Default::default(),
                width: 640,
                height: 360,
            }),
            key,
            wall_us: sequence as i64 * 50_000,
            arrival_us: sequence as i64 * 50_000 + 7,
            camera_tick: sequence as i64 * 4500,
            sequence,
            nominal_ticks: 4500,
        }
    }
    #[tokio::test]
    async fn complete_snapshot_bypasses_live_queue_capacity() {
        let bus = PacketBus::new(0);
        for i in 0..420 {
            bus.publish(frame(i, i == 0));
        }
        let mut sub = bus.subscribe();
        assert_eq!(sub.snapshot.frames.len(), 420);
        bus.publish(frame(420, false));
        assert_eq!(sub.next().await.unwrap().sequence, 420);
    }
    #[tokio::test]
    async fn oversize_gop_keeps_key_and_resumes_after_truncation() {
        let mut bus = PacketBus::new(3_000_000);
        bus.max_bytes = 20 * frame_bytes(&frame(0, true));
        for i in 0..600 {
            bus.publish(frame(i, i == 0));
        }
        let mut sub = bus.subscribe();
        assert!(sub.snapshot.truncated);
        assert_eq!(sub.snapshot.frames.len(), 1);
        assert_eq!(sub.snapshot.frames[0].sequence, 0);
        bus.publish(frame(600, false));
        bus.publish(frame(601, true));
        assert_eq!(sub.next().await.unwrap().sequence, 601);
        assert!(!bus.subscribe().snapshot.truncated);
    }
    #[tokio::test]
    async fn arrival_time_reaches_snapshots_live_subscribers_and_pre_roll_unchanged() {
        let bus = PacketBus::new(0);
        bus.publish(frame(1, true));
        let mut sub = bus.subscribe();
        bus.publish(frame(2, false));
        let joined = &sub.snapshot.frames[0];
        assert_eq!((joined.wall_us, joined.arrival_us), (50_000, 50_007));
        let live = sub.next().await.unwrap();
        assert_eq!((live.wall_us, live.arrival_us), (100_000, 100_007));
        let pre_roll = bus.since(0).frames;
        assert!(pre_roll.iter().all(|u| u.arrival_us == u.wall_us + 7));
    }
    #[test]
    fn pre_roll_starts_on_preceding_key_and_oversize_key_is_dropped() {
        let mut bus = PacketBus::new(1_000_000);
        for i in 0..55 {
            bus.publish(frame(i, i % 20 == 0));
        }
        assert_eq!(bus.since(1_700_000).frames[0].sequence, 20);
        bus.max_bytes = 1;
        bus.publish(frame(55, true));

        assert!(bus.subscribe().snapshot.frames.is_empty());
        assert!(bus.subscribe().snapshot.truncated);
    }
    /// The reach changes in place, for every clone. Grown, groups older than the old reach are kept from then
    /// on (none already dropped comes back); shrunk, the older groups are dropped at once, back from the newest
    /// picture held.
    #[test]
    fn the_reach_grows_and_shrinks_in_place_for_every_clone() {
        // Pictures every 50 ms, a key every second (sequences 0, 20, 40, ...).
        let bus = PacketBus::new(1_000_000);
        let clone = bus.clone();
        for i in 0..100 {
            bus.publish(frame(i, i % 20 == 0));
        }
        // 1 s back from 4.95 s: the key at 3 s is the oldest kept.
        assert_eq!(bus.since(0).frames[0].sequence, 60);
        clone.set_pre_us(3_000_000);
        assert_eq!(bus.pre_us(), 3_000_000);
        // Nothing dropped comes back.
        assert_eq!(bus.since(0).frames[0].sequence, 60);
        for i in 100..200 {
            bus.publish(frame(i, i % 20 == 0));
        }
        // 3 s back from 9.95 s: the key at 6 s, older than the old reach would have kept (the key at 8 s).
        assert_eq!(bus.since(0).frames[0].sequence, 120);
        bus.set_pre_us(500_000);
        // 0.5 s back from 9.95 s, at once: the key at 9 s.
        assert_eq!(bus.since(0).frames[0].sequence, 180, "trimmed at once");
        bus.publish(frame(200, true));
        // 0.5 s back from 10 s: the key at 10 s is not older than the reach, so the key at 9 s stays.
        assert_eq!(bus.since(0).frames[0].sequence, 180);
    }
}

#[cfg(test)]
mod discontinuity_tests {
    use super::*;
    use std::sync::Arc;
    #[tokio::test]
    async fn disconnect_preserves_a_still_and_lagged_subscriber_rejoins_on_key() {
        let bus = PacketBus::new(0);
        let p = Arc::new(sw_media::Parameters {
            codec: sw_media::Codec::H264,
            sample_entry: Default::default(),
            width: 640,
            height: 360,
        });
        let frame = |sequence: u64, key| AccessUnit {
            parameters: p.clone(),
            data: Default::default(),
            key,
            wall_us: sequence as i64,
            arrival_us: sequence as i64,
            camera_tick: sequence as i64,
            sequence,
            nominal_ticks: 1,
        };
        bus.publish(frame(1, true));
        bus.publish(frame(2, false));
        let mut blocked = bus.subscribe();
        bus.reset();
        assert!(bus.subscribe().snapshot.truncated);
        assert!(bus.newest_key_age().is_some());
        for i in 3..250 {
            bus.publish(frame(i, i == 3));
        }
        bus.publish(frame(250, true));
        assert_eq!(blocked.next().await.unwrap().sequence, 250);
    }
}

#[cfg(test)]
mod live_events {
    use super::*;
    #[tokio::test]
    async fn subscriber_receives_lag_loss_and_source_reset() {
        let bus = PacketBus::new(0);
        let mut sub = bus.subscribe();
        for i in 0..200 {
            bus.publish(super::tests::frame(i, i == 0));
        }
        assert!(matches!(sub.next_item().await, Some(LiveItem::Lagged(_))));
        assert!(sub.newest_key_age().is_some());
        bus.discontinuity();
        assert!(matches!(
            sub.next_item().await,
            Some(LiveItem::Lagged(_) | LiveItem::Discontinuity)
        ));
        bus.reset();
        bus.publish(super::tests::frame(201, true));
        loop {
            if matches!(sub.next_item().await, Some(LiveItem::SourceReset)) {
                break;
            }
        }
        assert!(matches!(sub.next_item().await,Some(LiveItem::Frame(u)) if u.key));
    }
}

#[cfg(test)]
mod subscription_budget {
    use super::*;
    #[test]
    fn limited_join_keeps_only_a_fitting_key_then_waits_for_a_new_key() {
        let bus = PacketBus::new(0);
        bus.publish(tests::frame(1, true));
        bus.publish(tests::frame(2, false));
        let one = std::mem::size_of::<AccessUnit>() + 7;
        let still = bus.subscribe_bounded(one, usize::MAX).snapshot;
        assert!(still.truncated);
        assert_eq!(still.frames.len(), 1);
        assert!(
            bus.subscribe_bounded(one - 1, usize::MAX)
                .snapshot
                .frames
                .is_empty()
        );
        assert_eq!(
            bus.subscribe_bounded(2 * one, usize::MAX)
                .snapshot
                .frames
                .len(),
            2
        );
    }

    #[test]
    fn frame_limit_truncates_large_gop_to_key_and_keeps_smaller_gop_whole() {
        let big = PacketBus::new(0);
        for seq in 1..=300 {
            big.publish(tests::frame(seq, seq == 1));
        }
        let joined_big = big
            .subscribe_bounded(usize::MAX, sw_media::MAX_LIVE_PREFIX_FRAMES)
            .snapshot;
        assert!(joined_big.truncated);
        assert_eq!(joined_big.frames.len(), 1);
        assert!(joined_big.frames[0].key);

        let small = PacketBus::new(0);
        for seq in 1..=200 {
            small.publish(tests::frame(seq, seq == 1));
        }
        let joined_small = small
            .subscribe_bounded(usize::MAX, sw_media::MAX_LIVE_PREFIX_FRAMES)
            .snapshot;
        assert!(!joined_small.truncated);
        assert_eq!(joined_small.frames.len(), 200);
    }
}

#[cfg(test)]
mod long_gap_tests {
    use super::*;
    use bytes::Bytes;
    use std::sync::Arc;
    use sw_media::{Codec, Parameters};

    const KEY_BYTES: usize = 2_000_000;
    const DELTA_BYTES: usize = 12_000;
    const STEP_US: i64 = 50_000; // 20 fps

    fn sized_frame(
        sequence: u64,
        key: bool,
        params: &Arc<Parameters>,
        key_data: &Bytes,
        delta_data: &Bytes,
    ) -> AccessUnit {
        let wall_us = sequence as i64 * STEP_US;
        AccessUnit {
            data: if key {
                key_data.clone()
            } else {
                delta_data.clone()
            },
            parameters: params.clone(),
            key,
            wall_us,
            arrival_us: wall_us,
            camera_tick: sequence as i64 * 4500,
            sequence,
            nominal_ticks: 4500,
        }
    }

    fn hevc_params() -> Arc<Parameters> {
        Arc::new(Parameters {
            codec: Codec::H265,
            sample_entry: Default::default(),
            width: 3840,
            height: 2160,
        })
    }

    #[test]
    fn three_minute_gap_with_4k_hevc_sizes_stays_complete() {
        let bus = PacketBus::new(15_000_000);
        let params = hevc_params();
        let key_data = Bytes::from(vec![0u8; KEY_BYTES]);
        let delta_data = Bytes::from(vec![0u8; DELTA_BYTES]);
        // Keyframes at 0 s (seq 0), 4 s (80), 12 s (240), 28 s (560), 56 s (1120), then a 3-minute gap to 236 s (4720).
        let keys = [0u64, 80, 240, 560, 1120];
        let last_seq = 1120 + 3600;
        for seq in 0..=last_seq {
            let is_key = keys.contains(&seq);
            bus.publish(sized_frame(seq, is_key, &params, &key_data, &delta_data));
        }
        let pre_roll_start = last_seq as i64 * STEP_US - 5_000_000;
        let snap = bus.since(pre_roll_start);
        assert!(!snap.truncated, "3-minute HEVC group must not truncate");
        assert_eq!(snap.frames.first().unwrap().sequence, 1120);
        assert_eq!(snap.frames.last().unwrap().sequence, last_seq);
        assert_eq!(snap.frames.len(), 3601);
        let kept_bytes: usize = snap.frames.iter().map(frame_bytes).sum();
        assert!(kept_bytes <= MAX_STREAM_BYTES);
    }

    #[test]
    fn older_groups_evict_before_newest_group_truncates() {
        // Large pre-roll so time alone does not evict older groups.
        let bus = PacketBus::new(600_000_000);
        let params = hevc_params();
        let key_data = Bytes::from(vec![0u8; KEY_BYTES]);
        let delta_data = Bytes::from(vec![0u8; DELTA_BYTES]);
        // Publish 4 groups of 4 s (~2.95 MB each = ~11.8 MB), then grow the newest group to 4,500 deltas (~56.4 MB < 56 MiB).
        let newest_key = 320u64;
        let end_seq = newest_key + 4500;
        for seq in 0..=end_seq {
            let is_key = seq <= newest_key && seq % 80 == 0;
            bus.publish(sized_frame(seq, is_key, &params, &key_data, &delta_data));
            assert!(
                bus.ring.lock().unwrap().bytes <= MAX_STREAM_BYTES,
                "ring bytes exceeded bound at seq {seq}"
            );
        }
        let snap = bus.since(0);
        assert!(
            !snap.truncated,
            "newest group fits in 56 MiB once older groups are evicted"
        );
        assert_eq!(snap.frames.first().unwrap().sequence, newest_key);
        assert_eq!(snap.frames.last().unwrap().sequence, end_seq);
        assert_eq!(snap.frames.len(), 4501);
        assert!(
            bus.ring.lock().unwrap().bytes <= MAX_STREAM_BYTES,
            "ring bytes must stay within 56 MiB"
        );
    }

    #[test]
    fn single_group_past_byte_bound_truncates_and_resumes_on_next_key() {
        let bus = PacketBus::new(15_000_000);
        let params = hevc_params();
        let key_data = Bytes::from(vec![0u8; KEY_BYTES]);
        let delta_data = Bytes::from(vec![0u8; DELTA_BYTES]);
        // 2 MB key + 5,000 * 12 KB = ~62.4 MB > 56 MiB.
        for seq in 0..=5000u64 {
            bus.publish(sized_frame(seq, seq == 0, &params, &key_data, &delta_data));
        }
        let snap = bus.since(0);
        assert!(snap.truncated);
        assert_eq!(snap.frames.len(), 1);
        assert_eq!(snap.frames[0].sequence, 0);
        assert!(bus.ring.lock().unwrap().bytes <= MAX_STREAM_BYTES);

        // Next keyframe clears truncation and resumes normal retention.
        bus.publish(sized_frame(5001, true, &params, &key_data, &delta_data));
        bus.publish(sized_frame(5002, false, &params, &key_data, &delta_data));
        let resumed = bus.since(0);
        assert!(!resumed.truncated);
        assert_eq!(resumed.frames.len(), 2);
        assert_eq!(resumed.frames[0].sequence, 5001);
    }

    #[test]
    fn oversize_key_exceeding_56_mib_is_not_kept() {
        let bus = PacketBus::new(15_000_000);
        let params = hevc_params();
        let big_key = Bytes::from(vec![0u8; 57 * 1024 * 1024]);
        let small_key = Bytes::from(vec![0u8; KEY_BYTES]);
        let delta_data = Bytes::from(vec![0u8; DELTA_BYTES]);
        // First publish a normal group so we also verify the oversize key clears older groups.
        bus.publish(sized_frame(0, true, &params, &small_key, &delta_data));
        bus.publish(sized_frame(1, false, &params, &small_key, &delta_data));
        // Now publish a 57 MiB key (> 56 MiB per-stream bound): nothing may be kept until the next key,
        // and the oversize key must never enter the ring (zero clones and peak_bytes stays within bound).
        let clones_before = sw_media::access_unit_clones();
        bus.publish(sized_frame(2, true, &params, &big_key, &delta_data));
        let clones_during = sw_media::access_unit_clones() - clones_before;
        assert_eq!(
            clones_during, 0,
            "oversize key must be rejected before cloning into the ring"
        );
        {
            let r = bus.ring.lock().unwrap();
            assert_eq!(r.bytes, 0);
            assert!(
                r.peak_bytes <= MAX_STREAM_BYTES,
                "peak ring charge {} exceeded MAX_STREAM_BYTES {}",
                r.peak_bytes,
                MAX_STREAM_BYTES
            );
        }
        let snap = bus.since(0);
        assert!(snap.truncated);
        assert!(
            snap.frames.is_empty(),
            "oversize key must not be kept in ring"
        );
        let sub = bus.subscribe();
        assert!(sub.snapshot.truncated);
        assert!(sub.snapshot.frames.is_empty());
        // Following deltas stay ignored until a fitting key arrives.
        bus.publish(sized_frame(3, false, &params, &small_key, &delta_data));
        assert!(bus.since(0).frames.is_empty());
        bus.publish(sized_frame(4, true, &params, &small_key, &delta_data));
        let resumed = bus.since(0);
        assert!(!resumed.truncated);
        assert_eq!(resumed.frames.len(), 1);
        assert_eq!(resumed.frames[0].sequence, 4);
    }

    #[test]
    fn truncation_releases_old_group_allocation_and_delta_buffers() {
        let bus = PacketBus::new(15_000_000);
        let key_params = hevc_params();
        let delta_params = hevc_params();
        let key_data = Bytes::from(vec![0u8; KEY_BYTES]);
        let delta_data = Bytes::from(vec![0u8; DELTA_BYTES]);
        bus.publish(sized_frame(0, true, &key_params, &key_data, &delta_data));
        // Push enough deltas to exceed the 56 MiB bound and trigger truncation.
        for seq in 1..=5600u64 {
            bus.publish(sized_frame(
                seq,
                false,
                &delta_params,
                &key_data,
                &delta_data,
            ));
        }
        let ring = bus.ring.lock().unwrap();
        assert!(ring.truncated);
        assert_eq!(ring.groups.len(), 1);
        assert_eq!(ring.groups[0].frames.len(), 1);
        assert_eq!(
            ring.groups[0].frames.capacity(),
            1,
            "truncation must release the old Vec allocation"
        );
        assert_eq!(
            Arc::strong_count(&delta_params),
            1,
            "truncation must drop all delta AccessUnits"
        );
    }

    #[test]
    fn newest_key_clones_only_the_key_of_a_3600_picture_group() {
        let bus = PacketBus::new(15_000_000);
        let key_params = hevc_params();
        let delta_params = hevc_params();
        let key_data = Bytes::from(vec![0u8; KEY_BYTES]);
        let delta_data = Bytes::from(vec![0u8; DELTA_BYTES]);
        bus.publish(sized_frame(0, true, &key_params, &key_data, &delta_data));
        for seq in 1..=3600u64 {
            bus.publish(sized_frame(
                seq,
                false,
                &delta_params,
                &key_data,
                &delta_data,
            ));
        }
        let key_before = Arc::strong_count(&key_params);
        let delta_before = Arc::strong_count(&delta_params);
        let clones_before = sw_media::access_unit_clones();
        let (key, arrival) = bus.newest_key();
        let clones_during = sw_media::access_unit_clones() - clones_before;
        let key = key.expect("newest key must be returned");
        assert_eq!(key.sequence, 0);
        assert_eq!(arrival, Some(3600 * STEP_US));
        assert_eq!(
            clones_during, 1,
            "newest_key must clone only the key picture (no temporary whole-group clone)"
        );
        assert_eq!(Arc::strong_count(&key_params), key_before + 1);
        assert_eq!(
            Arc::strong_count(&delta_params),
            delta_before,
            "newest_key must not clone any delta pictures"
        );
    }

    #[test]
    fn capacity_doubling_past_bound_evicts_then_truncates_and_keeps_charge_exact() {
        let unit_size = std::mem::size_of::<AccessUnit>();
        let payload = Bytes::from_static(b"x");
        let params = hevc_params();
        let make = |seq: u64, key: bool| AccessUnit {
            data: payload.clone(),
            parameters: params.clone(),
            key,
            wall_us: seq as i64 * STEP_US,
            arrival_us: seq as i64 * STEP_US,
            camera_tick: seq as i64 * 4_500,
            sequence: seq,
            nominal_ticks: 4_500,
        };
        let actual_ring_charge = |r: &Ring| -> usize {
            let expected: usize = r
                .groups
                .iter()
                .map(|g| {
                    g.frames
                        .capacity()
                        .saturating_mul(unit_size)
                        .saturating_add(g.frames.iter().map(|u| u.data.len()).sum::<usize>())
                })
                .sum();
            let helper: usize = r.groups.iter().map(Gop::current_charge).sum();
            assert_eq!(helper, expected);
            helper
        };

        // Case 1: older group is evicted first when the newest group's Vec capacity doubles.
        let mut bus_evict = PacketBus::new(100_000_000);
        // Two 16-slot groups fit. Doubling the newest group to 32 slots requires evicting the older group.
        bus_evict.max_bytes = 36 * unit_size + 40;
        for seq in 0..8u64 {
            bus_evict.publish(make(seq, seq == 0));
        }
        // New group: push 17 pictures so capacity doubles from 16 to 32.
        for seq in 8..25u64 {
            bus_evict.publish(make(seq, seq == 8));
        }
        {
            let r = bus_evict.ring.lock().unwrap();
            assert!(!r.truncated, "evicting older group should avoid truncation");
            assert_eq!(r.groups.len(), 1, "older group must be evicted first");
            assert_eq!(r.groups[0].frames[0].sequence, 8);
            assert_eq!(r.groups[0].frames.capacity(), 32);
            assert_eq!(r.groups[0].frames.len(), 17);
            assert!(r.bytes <= bus_evict.max_bytes);
            assert!(
                r.peak_bytes <= bus_evict.max_bytes,
                "peak ring charge {} exceeded max_bytes {} during eviction growth",
                r.peak_bytes,
                bus_evict.max_bytes
            );
            assert_eq!(r.bytes, actual_ring_charge(&r));
        }

        // Case 2: single group at the default MAX_STREAM_BYTES whose occupied bytes still fit,
        // but whose next push doubles Vec capacity past MAX_STREAM_BYTES.
        let bus = PacketBus::new(100_000_000);
        // Find the largest power-of-two capacity whose slots + 1-byte payloads fit in MAX_STREAM_BYTES,
        // so pushing one more picture doubles capacity past MAX_STREAM_BYTES while occupied bytes still fit.
        let mut cap = 1usize;
        while (cap * 2).saturating_mul(unit_size) + (cap + 1) <= MAX_STREAM_BYTES {
            cap *= 2;
        }
        assert!(
            (cap + 1) * sw_media::access_unit_bytes(1) <= MAX_STREAM_BYTES,
            "occupied bytes at cap+1 must still fit in MAX_STREAM_BYTES"
        );
        assert!(
            (cap * 2) * unit_size + (cap + 1) > MAX_STREAM_BYTES,
            "doubled capacity at cap+1 must exceed MAX_STREAM_BYTES"
        );

        bus.publish(make(0, true));
        for seq in 1..=(cap as u64) {
            bus.publish(make(seq, false));
        }
        {
            let r = bus.ring.lock().unwrap();
            assert!(
                r.truncated,
                "doubling Vec capacity past MAX_STREAM_BYTES must truncate the group"
            );
            assert_eq!(r.groups.len(), 1);
            assert_eq!(r.groups[0].frames.len(), 1);
            assert_eq!(r.groups[0].frames.capacity(), 1);
            assert!(r.bytes <= MAX_STREAM_BYTES);
            assert!(
                r.peak_bytes <= MAX_STREAM_BYTES,
                "peak ring charge {} exceeded MAX_STREAM_BYTES {} during doubling growth",
                r.peak_bytes,
                MAX_STREAM_BYTES
            );
            assert_eq!(r.bytes, actual_ring_charge(&r));
        }

        // Next key clears the truncated ring (via clear_groups) and resumes with exact charge.
        bus.publish(make(cap as u64 + 1, true));
        {
            let r = bus.ring.lock().unwrap();
            assert!(!r.truncated);
            assert_eq!(r.groups.len(), 1);
            assert!(r.bytes <= MAX_STREAM_BYTES);
            assert_eq!(r.bytes, actual_ring_charge(&r));
        }
        // Direct clear_groups check: total charge drops to zero and matches the sum helper.
        {
            let mut r = bus.ring.lock().unwrap();
            r.clear_groups();
            assert_eq!(r.bytes, 0);
            assert_eq!(r.bytes, actual_ring_charge(&r));
        }
    }
}
