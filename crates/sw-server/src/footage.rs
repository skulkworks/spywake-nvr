//! When to publish the `footage` mirror kind. An edge (a run started or ended, a stream appeared or went) is published
//! at once, then at most once a second per camera while a stream flaps. A change of only `earliest_us` waits until the
//! published value is `EARLIEST_LAG_US` behind, so it is never later than the truth and at most 15 minutes earlier.
//! `rewrites` is this server's own counter per stream: it moves when the store's rewrite count for the stream or the set
//! of readable locations changes, and it continues from the published value after a restart.
use anyhow::Result;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use sw_api::{Footage, Id, StreamFootage};

/// Minimum spacing of edge publications per camera.
const FLAP: Duration = Duration::from_secs(1);
/// Lag at which an earliest-only change is published: 14 minutes, so a one-minute segment pruned just before the next
/// sample still leaves the published value within 15 minutes of the truth.
pub const EARLIEST_LAG_US: i64 = 14 * 60 * 1_000_000;

/// What the archives hold for one camera now: per stream (main, sub) the combined footage and the store's rewrite
/// count summed over locations, and the locations that could be read.
#[derive(Default)]
pub struct Observed {
    pub streams: [Option<sw_store::Footage>; 2],
    pub rewrites: [u64; 2],
    pub locations: Vec<Id>,
}
impl Observed {
    /// Add one location's footage of stream `i`.
    pub fn add(&mut self, i: usize, f: sw_store::Footage) {
        self.rewrites[i] += f.rewrites;
        self.streams[i] = Some(match self.streams[i] {
            None => f,
            Some(c) => sw_store::Footage {
                recording_since_us: c.recording_since_us.or(f.recording_since_us),
                last_end_us: c.last_end_us.max(f.last_end_us),
                earliest_us: c.earliest_us.min(f.earliest_us),
                rewrites: 0,
            },
        });
    }
}

#[derive(Default)]
struct State {
    published: Option<Footage>,
    rewrites: [u64; 2],
    signature: Option<([u64; 2], Vec<Id>)>,
    at: Option<Instant>,
    pending: bool,
}

#[derive(Default)]
pub struct FootageMirror {
    cameras: BTreeMap<Id, State>,
    seeded: bool,
    generation: Option<u64>,
}
impl FootageMirror {
    /// Whether a read is worth doing: the archives' recording sets moved, or an edge waits for its second.
    pub fn due(&self, generation: u64) -> bool {
        self.generation != Some(generation) || self.cameras.values().any(|s| s.pending)
    }
    pub fn seeded(&self) -> bool {
        self.seeded
    }
    /// Start from the entries already published, so counters continue and nothing is republished unchanged.
    pub fn seed(&mut self, published: BTreeMap<Id, Footage>) {
        for (id, footage) in published {
            let state = self.cameras.entry(id).or_default();
            state.rewrites = [&footage.main, &footage.sub]
                .map(|s| s.as_ref().map_or(0, |s| u64::from(s.rewrites)));
            state.published = Some(footage);
        }
        self.seeded = true;
    }
    /// Forget cameras no longer listed; their entries were erased with their catalog.
    pub fn retain(&mut self, cameras: &BTreeSet<Id>, generation: u64) {
        self.cameras.retain(|id, _| cameras.contains(id));
        self.generation = Some(generation);
    }
    /// Decide for one camera at instant `at`. Returns the value to publish now (None erases the entry), if any.
    /// `complete` is false while a location cannot be read, which may hide footage: nothing is erased then.
    pub fn observe(
        &mut self,
        id: &Id,
        seen: Observed,
        complete: bool,
        at: Instant,
    ) -> Result<Option<Option<Footage>>> {
        let state = self.cameras.entry(id.clone()).or_default();
        if let Some((rewrites, locations)) = &state.signature {
            for i in 0..2 {
                if rewrites[i] != seen.rewrites[i] || *locations != seen.locations {
                    state.rewrites[i] += 1;
                }
            }
        }
        state.signature = Some((seen.rewrites, seen.locations));
        let mut streams = [None, None];
        for (i, f) in seen.streams.into_iter().enumerate() {
            streams[i] = f
                .map(|f| -> Result<StreamFootage> {
                    Ok(StreamFootage {
                        recording_since_us: f
                            .recording_since_us
                            .map(TryInto::try_into)
                            .transpose()?,
                        last_end_us: f.last_end_us.map(TryInto::try_into).transpose()?,
                        earliest_us: f.earliest_us.try_into()?,
                        rewrites: state.rewrites[i].try_into()?,
                    })
                })
                .transpose()?;
        }
        let [main, sub] = streams;
        let value = (main.is_some() || sub.is_some()).then_some(Footage { main, sub });
        let edge = match (&state.published, &value) {
            (None, None) => false,
            (Some(_), None) if !complete => false,
            (Some(old), Some(new)) if old == new => false,
            (Some(old), Some(new)) if earliest_only(old, new) => {
                state.pending = false;
                return Ok(earliest_due(old, new).then_some(value));
            }
            _ => true,
        };
        state.pending = false;
        if !edge {
            return Ok(None);
        }
        if state
            .at
            .is_some_and(|t| at.saturating_duration_since(t) < FLAP)
        {
            state.pending = true;
            return Ok(None);
        }
        Ok(Some(value))
    }
    /// Whether each profile is recording, from the same observation published as footage.
    pub fn recording(&self, id: &Id) -> (bool, bool) {
        let Some(value) = self
            .cameras
            .get(id)
            .and_then(|state| state.published.as_ref())
        else {
            return (false, false);
        };
        let recording = |profile: &Option<StreamFootage>| {
            profile
                .as_ref()
                .is_some_and(|f| f.recording_since_us.is_some())
        };
        (recording(&value.main), recording(&value.sub))
    }
    /// Record a committed publication.
    pub fn published(&mut self, id: &Id, value: Option<Footage>, at: Instant) {
        let state = self.cameras.entry(id.clone()).or_default();
        state.published = value;
        state.at = Some(at);
        state.pending = false;
    }
}

fn streams(f: &Footage) -> [&Option<StreamFootage>; 2] {
    [&f.main, &f.sub]
}
fn earliest_only(old: &Footage, new: &Footage) -> bool {
    streams(old)
        .into_iter()
        .zip(streams(new))
        .all(|(o, n)| match (o, n) {
            (None, None) => true,
            (Some(o), Some(n)) => {
                StreamFootage {
                    earliest_us: n.earliest_us,
                    ..*o
                } == *n
            }
            _ => false,
        })
}
fn earliest_due(old: &Footage, new: &Footage) -> bool {
    streams(old)
        .into_iter()
        .zip(streams(new))
        .any(|(o, n)| match (o, n) {
            (Some(o), Some(n)) => {
                let (o, n) = (i64::from(o.earliest_us), i64::from(n.earliest_us));
                n < o || n - o >= EARLIEST_LAG_US
            }
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use sw_media::{AccessUnit, Parameters, StreamKey, StreamKind, UnitSink};

    const FRAME: i64 = 50_000;
    fn id() -> Id {
        "00000000-0000-4000-8000-000000000002"
            .to_owned()
            .try_into()
            .unwrap()
    }
    fn parameters() -> Arc<Parameters> {
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        Arc::new(Parameters {
            codec: sw_media::Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + len].to_vec().into(),
        })
    }

    /// A real archive and writer on the main stream, pictures every 50 ms from `base`, keys every half second.
    struct Camera {
        _dir: tempfile::TempDir,
        archive: sw_store::Archive,
        writer: Option<sw_store::Writer>,
        key: StreamKey,
        params: Arc<Parameters>,
        next: i64,
        sequence: u64,
    }
    impl Camera {
        fn new(base: i64) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut archive = sw_store::Archive::open(sw_store::Config {
                volume: Some(sw_store::initialize(dir.path()).unwrap()),
                root: dir.path().to_owned(),
                index: dir.path().join("index.db"),
                segment_seconds: 2,
                quota_bytes: None,
                retention: Default::default(),
                removing: Default::default(),
            })
            .unwrap();
            let key = StreamKey::new("gate", StreamKind::Main).unwrap();
            let writer = Some(archive.writer(&key, false).unwrap());
            Self {
                _dir: dir,
                archive,
                writer,
                key,
                params: parameters(),
                next: base,
                sequence: 0,
            }
        }
        /// Record `pictures` more, starting with a key, and wait until the archive holds them.
        fn record(&mut self, pictures: usize) {
            let w = self.writer.as_ref().unwrap();
            for i in 0..pictures {
                w.push(AccessUnit {
                    parameters: self.params.clone(),
                    key: i % 10 == 0,
                    wall_us: self.next,
                    arrival_us: self.next,
                    sequence: self.sequence,
                    camera_tick: (self.next / 1000) * 90,
                    nominal_ticks: 4500,
                    data: vec![0, 0, 0, 2, if i % 10 == 0 { 0x65 } else { 0x41 }, 1].into(),
                })
                .unwrap();
                self.next += FRAME;
                self.sequence += 1;
            }
            let reader = self.archive.reader();
            let end = self.next;
            let deadline = Instant::now() + Duration::from_secs(10);
            while reader
                .footage(&self.key, i64::MAX)
                .unwrap()
                .and_then(|f| f.last_end_us)
                != Some(end)
            {
                assert!(
                    Instant::now() < deadline,
                    "pictures never reached the archive"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        /// Stop recording, wait until the archive has seen it, and leave a gap before the next picture.
        fn stop(&mut self, gap: i64) {
            let reader = self.archive.reader();
            let generation = reader.footage_generation().unwrap();
            self.writer.as_ref().unwrap().discontinuity().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while reader.footage_generation().unwrap() == generation {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            self.next += gap;
        }
        fn observed(&self) -> Observed {
            let mut seen = Observed {
                locations: vec![id()],
                ..Default::default()
            };
            if let Some(f) = self.archive.reader().footage(&self.key, self.next).unwrap() {
                seen.add(0, f);
            }
            seen
        }
    }
    impl Drop for Camera {
        fn drop(&mut self) {
            drop(self.writer.take());
            let _ = self.archive.shutdown();
        }
    }

    #[test]
    fn a_minute_of_steady_recording_publishes_nothing_after_its_first_edge() {
        let mut camera = Camera::new(1_800_000_000_000_000);
        let mut mirror = FootageMirror::default();
        let start = Instant::now();
        camera.record(20);
        let first = mirror
            .observe(&id(), camera.observed(), true, start)
            .unwrap()
            .unwrap()
            .unwrap();
        mirror.published(&id(), Some(first.clone()), start);
        let main = first.main.unwrap();
        assert_eq!(
            (main.recording_since_us, main.last_end_us, main.earliest_us),
            (
                Some(1_800_000_000_000_000.try_into().unwrap()),
                None,
                1_800_000_000_000_000.try_into().unwrap()
            )
        );
        // Sixty more seconds of pictures, read every second: thirty segment rotations and their commits change nothing.
        for second in 1..=60 {
            camera.record(20);
            let at = start + Duration::from_secs(second);
            assert_eq!(
                mirror.observe(&id(), camera.observed(), true, at).unwrap(),
                None,
                "second {second}"
            );
        }
    }

    #[test]
    fn ten_flaps_in_a_second_publish_the_first_edge_and_then_one_coalesced_value() {
        let mut camera = Camera::new(1_800_000_000_000_000);
        let mut mirror = FootageMirror::default();
        let start = Instant::now();
        camera.record(20);
        let first = mirror
            .observe(&id(), camera.observed(), true, start)
            .unwrap()
            .unwrap();
        mirror.published(&id(), first, start);
        let mut published = vec![];
        for flap in 0..10u32 {
            camera.stop(100_000);
            camera.record(1);
            let at = start + Duration::from_secs(2) + Duration::from_millis(u64::from(flap) * 90);
            if let Some(value) = mirror.observe(&id(), camera.observed(), true, at).unwrap() {
                mirror.published(&id(), value.clone(), at);
                published.push(value);
            }
        }
        assert_eq!(published.len(), 1, "only the first edge goes out at once");
        assert!(
            mirror.due(u64::MAX),
            "the latest state waits for its second"
        );
        let at = start + Duration::from_secs(3);
        let value = mirror
            .observe(&id(), camera.observed(), true, at)
            .unwrap()
            .unwrap();
        mirror.published(&id(), value.clone(), at);
        let main = value.unwrap().main.unwrap();
        assert_eq!(
            main.recording_since_us.map(i64::from),
            Some(camera.next - FRAME)
        );
        assert_eq!(
            main.last_end_us.map(i64::from),
            Some(camera.next - FRAME - 100_000)
        );
        assert_eq!(
            mirror.observe(&id(), camera.observed(), true, at).unwrap(),
            None
        );
    }

    fn stream(earliest: i64, rewrites: u64) -> sw_store::Footage {
        sw_store::Footage {
            recording_since_us: Some(36_000_000_000),
            last_end_us: None,
            earliest_us: earliest,
            rewrites,
        }
    }
    fn seen(earliest: i64, rewrites: u64, locations: &[Id]) -> Observed {
        let mut seen = Observed {
            locations: locations.to_vec(),
            ..Default::default()
        };
        seen.add(0, stream(earliest, rewrites));
        seen
    }

    #[test]
    fn earliest_moves_in_steps_never_after_the_truth_and_at_most_fifteen_minutes_behind() {
        let mut mirror = FootageMirror::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let first = mirror
            .observe(&id(), seen(0, 0, &[id()]), true, at(0))
            .unwrap()
            .unwrap();
        mirror.published(&id(), first, at(0));
        // Retention prunes a one-minute segment each minute: published only once it is 14 minutes behind.
        let mut published = vec![0];
        for minute in 1..=60i64 {
            let truth = minute * 60_000_000;
            if let Some(value) = mirror
                .observe(&id(), seen(truth, 0, &[id()]), true, at(minute as u64 * 60))
                .unwrap()
            {
                let earliest = i64::from(value.as_ref().unwrap().main.unwrap().earliest_us);
                assert_eq!(earliest, truth);
                mirror.published(&id(), value, at(minute as u64 * 60));
                published.push(earliest);
            }
            let shown = *published.last().unwrap();
            assert!(
                shown <= truth && truth - shown < 15 * 60_000_000,
                "minute {minute}"
            );
        }
        assert_eq!(published.len(), 5, "{published:?}");
        // Earlier footage found again is published at once, so the value is never later than the truth.
        let back = mirror
            .observe(&id(), seen(0, 0, &[id()]), true, at(4000))
            .unwrap()
            .unwrap();
        assert_eq!(i64::from(back.unwrap().main.unwrap().earliest_us), 0);
    }

    #[test]
    fn rewrites_count_store_rewrites_and_location_changes_and_continue_after_a_restart() {
        let other: Id = "00000000-0000-4000-8000-000000000003"
            .to_owned()
            .try_into()
            .unwrap();
        let mut mirror = FootageMirror::default();
        let at = Instant::now();
        let rewrites = |mirror: &mut FootageMirror, seen: Observed, s: u64| {
            let at = at + Duration::from_secs(s);
            let value = mirror.observe(&id(), seen, true, at).unwrap();
            if let Some(value) = &value {
                mirror.published(&id(), value.clone(), at);
            }
            value.map(|v| u64::from(v.unwrap().main.unwrap().rewrites))
        };
        assert_eq!(rewrites(&mut mirror, seen(0, 5, &[id()]), 0), Some(0));
        assert_eq!(rewrites(&mut mirror, seen(0, 5, &[id()]), 2), None);
        assert_eq!(rewrites(&mut mirror, seen(0, 6, &[id()]), 4), Some(1));
        assert_eq!(
            rewrites(&mut mirror, seen(0, 6, &[id(), other.clone()]), 6),
            Some(2)
        );
        assert_eq!(rewrites(&mut mirror, seen(0, 6, &[id()]), 8), Some(3));
        // After a restart the counter continues from the published entry; the first read only sets the signature.
        let mut restarted = FootageMirror::default();
        restarted.seed(BTreeMap::from([(
            id(),
            mirror.cameras[&id()].published.clone().unwrap(),
        )]));
        assert_eq!(rewrites(&mut restarted, seen(0, 0, &[id()]), 10), None);
        assert_eq!(rewrites(&mut restarted, seen(0, 1, &[id()]), 12), Some(4));
        // A camera with nothing left is erased, but not while a location cannot be read.
        assert_eq!(
            restarted
                .observe(
                    &id(),
                    Observed::default(),
                    false,
                    at + Duration::from_secs(14)
                )
                .unwrap(),
            None
        );
        assert_eq!(
            restarted
                .observe(
                    &id(),
                    Observed::default(),
                    true,
                    at + Duration::from_secs(16)
                )
                .unwrap(),
            Some(None)
        );
    }
}
