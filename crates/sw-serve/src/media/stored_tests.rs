//! Recorded lanes with tracks, against a real archive and a real analysis store with known samples. Each test
//! positions the lane and reads pictures as the session does (`Archive::position`, `Archive::read`, then
//! `recorded_messages` for each picture), and takes the records a lane sends while it waits with `stored_messages`.
use super::playback::{after_delivery, paused, positioned, recorded_messages};
use super::*;
use crate::live_tracks::{AnalysedCamera, LiveTracks};
use std::collections::BTreeSet;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use sw_analysis_store::{AnalysisStore, NewRun, RunId, RunKind, SampleRow, TrackRow, WriteOp};
use sw_media::{StreamKind, UnitSink};
use sw_wire::{LaneOptions, Payload, Record, Track, TrackOp};
use uuid::Uuid;

mod sound;

const CAMERA: &str = "11111111-0000-4000-8000-000000000001";
const S: i64 = 1_000_000;
const MS: i64 = 1_000;
/// The lane's settle rule (`stored::SETTLE_US`).
const SETTLE: i64 = 3 * S;
/// Tracks in the fixture store.
const PARKED: u128 = 1;
const WALKER: u128 = 2;
const RUNNER: u128 = 3;
const REPLAYED: u128 = 4;

/// A record as the tests compare it; times are from the fixture's base.
#[derive(Clone, Debug, PartialEq)]
enum W {
    /// Epoch, detector period.
    Timing(u32, u32),
    /// Epoch, time, reset.
    Picture(u32, i64, bool),
    /// Epoch, sample time, then each entry's track number and `m` measured or `e` end.
    Tracks(u32, i64, Vec<(u128, char)>),
    /// A Gap notice: start, end.
    Gap(i64, i64),
    /// A block of sound: epoch, time, reset, rate.
    Sound(u32, i64, bool, u32),
    /// No sound from this time on: epoch, time.
    Silence(u32, i64),
    /// The lane closed as ended.
    Closed,
}

struct Fixture {
    _dirs: Vec<tempfile::TempDir>,
    archive: sw_store::Archive,
    store: Arc<Mutex<AnalysisStore>>,
    base: i64,
}

fn now() -> i64 {
    sw_ingest::wall_clock_us()
}

fn parameters() -> Arc<sw_media::Parameters> {
    super::live_tests::avc()
}

/// Record pictures at `base + at` (sequence numbers counting on), a key every second, a new run after any jump.
fn record(dir: &std::path::Path, base: i64, times: &[i64]) -> sw_store::Archive {
    record_with(dir, base, times, None)
}

/// As `record`, the pictures from `wide` on (a key) twice as wide: a format change.
fn record_with(
    dir: &std::path::Path,
    base: i64,
    times: &[i64],
    wide: Option<i64>,
) -> sw_store::Archive {
    record_heard(dir, base, times, wide, &[])
}

/// As `record_with`, with blocks of sound at these times.
fn record_heard(
    dir: &std::path::Path,
    base: i64,
    times: &[i64],
    wide: Option<i64>,
    heard: &[(i64, Arc<sw_media::SoundFormat>)],
) -> sw_store::Archive {
    // The width is in the avc1 sample entry (after its 8-byte header and 24 bytes of fixed fields), as in the record.
    let mut entry = parameters().sample_entry.to_vec();
    entry[32..34].copy_from_slice(&1280u16.to_be_bytes());
    let wider = Arc::new(sw_media::Parameters {
        width: 1280,
        sample_entry: entry.into(),
        ..(*parameters()).clone()
    });
    let root = dir.join("footage");
    std::fs::create_dir(&root).unwrap();
    let mut archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: dir.join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    for (at, format) in heard {
        w.sound(sound::block(base + at, format));
    }
    for (i, &at) in times.iter().enumerate() {
        let gap = i > 0 && times[i - 1] + S < at;
        if gap {
            w.discontinuity().unwrap();
        }
        let key = at % S == 0;
        let mut data = 3u32.to_be_bytes().to_vec();
        data.extend([if key { 0x65 } else { 0x41 }, 1, 1]);
        w.push(sw_media::AccessUnit {
            parameters: if wide.is_some_and(|w| at >= w) {
                wider.clone()
            } else {
                parameters()
            },
            key,
            wall_us: base + at,
            arrival_us: base + at,
            sequence: i as u64,
            camera_tick: at * 9 / 100,
            nominal_ticks: 9000,
            data: data.into(),
        })
        .unwrap();
    }
    drop(w);
    archive.close_writer(&key).unwrap();
    archive.shutdown().unwrap();
    archive
}

fn sample(at: i64, tag: u16) -> SampleRow {
    SampleRow {
        at_us: at,
        x: 1000 + tag,
        y: 2000,
        w: 3000,
        h: 4000,
        confidence: 50_000,
        measured: true,
        still: false,
    }
}

/// Store a track: its samples at `times` (from the base), and its end if it has one.
fn track(id: u128, run: RunId, base: i64, times: &[i64], end: Option<i64>) -> Vec<WriteOp> {
    let row = |end_us: Option<i64>| TrackRow {
        uuid: Uuid::from_u128(id),
        run,
        camera: CAMERA.into(),
        class: sw_geom::PERSON,
        start_us: base + times[0],
        last_us: base + end.unwrap_or(*times.last().unwrap()),
        end_us,
        end_reason: end_us.map(|_| "lost".into()),
        confirmed_us: None,
        moved_us: None,
        counted_us: None,
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
    };
    let mut ops = vec![WriteOp::Track(row(None))];
    for chunk in times.chunks(200) {
        ops.push(WriteOp::Samples {
            track: Uuid::from_u128(id),
            samples: chunk.iter().map(|&t| sample(base + t, id as u16)).collect(),
        });
    }
    if let Some(end) = end {
        ops.push(WriteOp::Track(row(Some(base + end))));
    }
    ops
}

/// Every 100 ms from `from` to `to` inclusive.
fn every(from: i64, to: i64) -> Vec<i64> {
    (from / (100 * MS)..=to / (100 * MS))
        .map(|n| n * 100 * MS)
        .collect()
}

fn open_store(dir: &std::path::Path) -> (AnalysisStore, RunId, RunId) {
    let mut store =
        AnalysisStore::open(&dir.join("analysis.sqlite"), &dir.join("analysis")).unwrap();
    let run = |kind| NewRun {
        kind,
        model: "fake@1".into(),
        model_sha256: "1".repeat(64),
        compute: "ane".into(),
        label: None,
        started_us: 0,
    };
    let live = store.live_run(run(RunKind::Live)).unwrap().id;
    let replay = store.start_replay(run(RunKind::Replay)).unwrap().id;
    (store, live, replay)
}

/// An hour ago: pictures every 100 ms over [0, 30 s) and [40 s, 60 s), a key every second. In the store:
/// - PARKED, stored every 5 s from −100 s on and never ended (a parked car: stationary tracks store a sample every
///   5 s);
/// - WALKER, every 100 ms from 2 s to 8 s, ended at 8 s;
/// - RUNNER, every 100 ms from 5 s to 12 s, ended at 12.3 s (its last sent sample was not stored);
/// - REPLAYED, a replay run's track every 100 ms from 0 to 30 s, which no lane may ever send.
fn fixture() -> Fixture {
    let base = (now() - 3600 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut times = every(0, 29_900 * MS);
    times.extend(every(40 * S, 59_900 * MS));
    let archive = record(one.path(), base, &times);
    let (mut store, live, replay) = open_store(two.path());
    let parked: Vec<i64> = (-20..=12).map(|n| n * 5 * S).collect();
    let mut ops = track(PARKED, live, base, &parked, None);
    // The parked car is still from its first sample: every stored sample from 30 s after it says so.
    for op in &mut ops {
        if let WriteOp::Samples { samples, .. } = op {
            for s in samples.iter_mut().filter(|s| s.at_us >= base - 70 * S) {
                s.still = true;
            }
        }
    }
    ops.extend(track(WALKER, live, base, &every(2 * S, 8 * S), Some(8 * S)));
    ops.extend(track(
        RUNNER,
        live,
        base,
        &every(5 * S, 12 * S),
        Some(12_300 * MS),
    ));
    ops.extend(track(
        REPLAYED,
        replay,
        base,
        &every(0, 30 * S),
        Some(30 * S),
    ));
    store.apply(ops).unwrap();
    Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    }
}

impl Fixture {
    fn reads(&self) -> Option<stored::Reads> {
        let store = self.store.clone();
        Some(stored::Reads {
            pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
            reader: Arc::new(move || store.lock().unwrap().reader()),
        })
    }

    /// A recorded lane on the main stream over `[start, end)` from the base.
    async fn lane(&self, start: i64, end: i64, tracks: bool) -> Binding {
        self.lane_with(start, end, tracks, false, None).await
    }

    /// A recorded lane as `lane` with tracks that asks for operation 6, still.
    async fn still_lane(&self, start: i64, end: i64) -> Binding {
        let mut b = self.lane(start, end, true).await;
        b.spec.still = true;
        b.stored = Some(stored_tracks(&b.spec, &b.key, self.base + end, None));
        b
    }

    async fn lane_with(
        &self,
        start: i64,
        end: i64,
        tracks: bool,
        follow: bool,
        lookup: Option<&dyn LiveTracks>,
    ) -> Binding {
        let (start, end) = (self.base + start, self.base + end);
        let spec: Lane = serde_json::from_value(serde_json::json!({
            "lane": 1, "camera_id": CAMERA, "stream": "main",
            "source": {"kind": "recorded", "range": {"start_us": start, "end_us": end}, "follow": follow},
            "codecs": ["avc"], "tracks": tracks
        }))
        .unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let archive = archive::Archive::bind(
            crate::footage::Footage::new(2, 8).unwrap(),
            crate::footage::BindingBudget::default()
                .charge(1024)
                .unwrap(),
            vec![self.archive.reader()],
            key.clone(),
            start..end,
            follow,
        )
        .await
        .unwrap();
        let stored = tracks.then(|| stored_tracks(&spec, &key, end, lookup));
        Binding {
            spec,
            key,
            live: None,
            archive: Some(archive),
            tracks: None,
            stored,
            sound: None,
            ending: None,
            epoch: 0,
            closed: false,
            generation: 0,
        }
    }

    fn read(&self, bytes: axum::body::Bytes) -> W {
        let options = LaneOptions {
            avc: true,
            tracks: true,
            still: true,
            sound: true,
            ..Default::default()
        };
        let record = Record::decode_for(bytes, options).unwrap();
        match record.payload {
            Payload::Timing {
                detector_period_us,
                analysis_delay_us,
            } => {
                assert_eq!(analysis_delay_us, 0, "recorded Timing has no delay");
                W::Timing(record.epoch, detector_period_us)
            }
            Payload::Sound(sw_wire::Sound::Block(s)) => {
                assert_eq!(
                    s.reset,
                    !s.config.is_empty(),
                    "the format goes with a reset"
                );
                W::Sound(record.epoch, s.pts_us - self.base, s.reset, s.rate)
            }
            Payload::Sound(sw_wire::Sound::End { pts_us, .. }) => {
                W::Silence(record.epoch, pts_us - self.base)
            }
            Payload::Picture(p) => W::Picture(record.epoch, p.pts_us - self.base, p.reset),
            Payload::Tracks { sample_us, entries } => W::Tracks(
                record.epoch,
                sample_us - self.base,
                entries
                    .into_iter()
                    .map(|t| {
                        let kind = match t.op {
                            TrackOp::Measured(_) => 'm',
                            TrackOp::End => 'e',
                            TrackOp::Still => 's',
                            _ => panic!("a v1 server sends only operations 1, 3 and 6"),
                        };
                        (u128::from_be_bytes(t.id), kind)
                    })
                    .collect(),
            ),
        }
    }

    /// A positioning command, as the session runs it: the position, then `positioned` (the barrier for the lane's
    /// tracks and the new epoch's first read, with `reads`).
    async fn command(
        &self,
        b: &mut Binding,
        reads: &Option<stored::Reads>,
        credit: u16,
        action: serde_json::Value,
    ) {
        let a = b.archive.as_mut().unwrap();
        let mut action = action;
        for field in ["at_us", "from_us"] {
            if let Some(v) = action.get_mut(field) {
                *v = (self.base + v.as_i64().unwrap()).into();
            }
        }
        let plan = a
            .position(
                b.spec.clone(),
                sw_api::Uint::try_from(1u64).unwrap(),
                serde_json::from_value(action).unwrap(),
            )
            .await
            .unwrap();
        if credit > 0 {
            a.credit = credit;
        }
        positioned(b, &plan, reads.clone());
    }

    /// One delivery, as the session makes it: a read of the lane's credit, then each picture's messages; at the
    /// binding's end, the lane's end as the session runs it (`end`).
    async fn deliver(&self, b: &mut Binding, reads: &Option<stored::Reads>) -> Vec<W> {
        let a = b.archive.as_mut().unwrap();
        let key_only = a.key_only;
        let batch = a.read().await;
        let ended =
            batch.items.last().is_some_and(|i| i.ended) || matches!(batch.end, archive::End::Ended);
        let mut out = vec![];
        for mut item in batch.items {
            for (start, end) in std::mem::take(&mut item.gaps) {
                out.push(W::Gap(start - self.base, end - self.base));
            }
            for m in recorded_messages(b, 1, item, key_only, reads)
                .unwrap()
                .unwrap()
            {
                out.push(self.read(m.record));
            }
        }
        if ended {
            out.extend(self.end(b).await);
        } else {
            after_delivery(b);
        }
        out
    }

    /// The lane reached its binding's end, as the session runs it (`Session::end_lane`): `Binding::finish`, then while
    /// it drains the records `next_ready` finds with `Binding::poll_stored`, then Closed (as `close_lane`).
    async fn end(&self, b: &mut Binding) -> Vec<W> {
        let mut out = vec![];
        if b.finish() {
            loop {
                let stored = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    std::future::poll_fn(|cx| b.poll_stored(cx)),
                )
                .await
                .expect("a drain ends within its cap");
                match stored {
                    Stored::Due => out.extend(stored_messages(b).into_iter().map(|m| self.read(m))),
                    Stored::Ended => break,
                }
            }
        }
        b.stored = None;
        b.ending = None;
        b.archive = None;
        b.closed = true;
        out.push(W::Closed);
        out
    }

    /// Let the lane's store reads finish, then take every record now due, as the session does while it waits.
    async fn settle(&self, b: &mut Binding) -> Vec<W> {
        let mut out = vec![];
        loop {
            let Some(s) = b.stored.as_mut() else {
                return out;
            };
            // Polling starts any read now due, then waits for it.
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                std::future::poll_fn(|cx| {
                    let _ = s.poll_ready(cx);
                    if s.busy() {
                        Poll::Pending
                    } else {
                        Poll::Ready(())
                    }
                }),
            )
            .await
            .expect("the lane's store reads finish");
            let mut taken = false;
            loop {
                let m = stored_messages(b);
                if m.is_empty() {
                    break;
                }
                taken = true;
                out.extend(m.into_iter().map(|m| self.read(m)));
            }
            if !taken {
                return out;
            }
        }
    }

    /// Deliver one picture at a time, letting the reads finish after each, until `pictures` were sent.
    async fn one_by_one(
        &self,
        b: &mut Binding,
        reads: &Option<stored::Reads>,
        pictures: usize,
    ) -> Vec<W> {
        let mut out = vec![];
        for _ in 0..pictures {
            b.archive.as_mut().unwrap().credit = 1;
            out.extend(self.deliver(b, reads).await);
            out.extend(self.settle(b).await);
        }
        out
    }
}

/// The Tracks records of `out`.
fn tracks(out: &[W]) -> Vec<&W> {
    out.iter().filter(|w| matches!(w, W::Tracks(..))).collect()
}

/// The contract's order: Timing opens each epoch before its pictures; in an epoch, Tracks times never go back, and
/// each Tracks record follows a picture of its epoch at or after its time.
fn assert_ordered(out: &[W]) {
    let (mut epoch, mut newest, mut last) = (0, None::<i64>, None::<i64>);
    for w in out {
        match *w {
            W::Timing(e, _) => {
                assert!(e > epoch, "{out:?}");
                (epoch, newest, last) = (e, None, None);
            }
            W::Picture(e, at, _) => {
                assert_eq!(e, epoch, "{out:?}");
                newest = Some(newest.map_or(at, |n| n.max(at)));
            }
            W::Tracks(e, at, _) => {
                assert_eq!(e, epoch, "a record of an old epoch: {w:?}");
                assert!(
                    newest.is_some_and(|n| n >= at),
                    "a record before its picture: {w:?}"
                );
                assert!(last.is_none_or(|l| l <= at), "times went back at {w:?}");
                last = Some(at);
            }
            W::Gap(..) | W::Sound(..) | W::Silence(..) => {}
            W::Closed => assert_eq!(Some(w), out.last(), "nothing follows Closed: {out:?}"),
        }
    }
}

/// The contract's order for an epoch whose picture is held: as [`assert_ordered`], except that a later record may
/// carry an earlier time (a sample the store took in late), and no sample is sent twice.
fn assert_ordered_held(out: &[W]) {
    assert_held_order(out);
    let mut sent = measured(out);
    let all = sent.len();
    sent.sort();
    sent.dedup();
    assert_eq!(sent.len(), all, "a sample sent twice: {out:?}");
}

/// [`assert_ordered_held`] without the once-only check: past `HELD_SENT` a held read may send a sample again.
fn assert_held_order(out: &[W]) {
    let (mut epoch, mut newest) = (0, None::<i64>);
    for w in out {
        match *w {
            W::Timing(e, _) => {
                assert!(e > epoch, "{out:?}");
                (epoch, newest) = (e, None);
            }
            W::Picture(e, at, _) => {
                assert_eq!(e, epoch, "{out:?}");
                newest = Some(newest.map_or(at, |n| n.max(at)));
            }
            W::Tracks(e, at, _) => {
                assert_eq!(e, epoch, "a record of an old epoch: {w:?}");
                assert!(
                    newest.is_some_and(|n| n >= at),
                    "a record before its picture: {w:?}"
                );
            }
            W::Gap(..) | W::Sound(..) | W::Silence(..) => {}
            W::Closed => assert_eq!(Some(w), out.last(), "nothing follows Closed: {out:?}"),
        }
    }
}

/// Measured entries as (time, track).
fn measured(out: &[W]) -> Vec<(i64, u128)> {
    out.iter()
        .flat_map(|w| match w {
            W::Tracks(_, at, entries) => entries
                .iter()
                .filter(|(_, k)| *k == 'm')
                .map(|(id, _)| (*at, *id))
                .collect(),
            _ => vec![],
        })
        .collect()
}

fn ends(out: &[W]) -> Vec<(i64, u128)> {
    out.iter()
        .flat_map(|w| match w {
            W::Tracks(_, at, entries) => entries
                .iter()
                .filter(|(_, k)| *k == 'e')
                .map(|(id, _)| (*at, *id))
                .collect(),
            _ => vec![],
        })
        .collect()
}

/// Play at 1× from a key at 4 s, one picture at a time to 13 s: Timing with the detector period, the reset key, then
/// the seed (the parked car's last stored sample at 0 s and the walker's at 3.9 s, oldest first), then every stored
/// sample right after the first picture at or after its time, the ends one period after each track's stored end,
/// and never the replay's track.
#[tokio::test(flavor = "multi_thread")]
async fn records_follow_pictures_in_time_order_after_the_seed() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4}),
    )
    .await;
    let out = f.one_by_one(&mut b, &reads, 91).await;
    assert_ordered(&out);
    assert_eq!(out[0], W::Timing(1, 100_000));
    assert_eq!(out[1], W::Picture(1, 4 * S, true));
    assert_eq!(out[2], W::Tracks(1, 0, vec![(PARKED, 'm')]));
    assert_eq!(out[3], W::Tracks(1, 3_900 * MS, vec![(WALKER, 'm')]));
    assert_eq!(out[4], W::Tracks(1, 4 * S, vec![(WALKER, 'm')]));
    // Each record right after the first picture at or after its time: the picture before it is its own.
    for (i, w) in out.iter().enumerate().skip(4) {
        if let W::Tracks(_, at, _) = w {
            let picture = out[..i].iter().rev().find_map(|w| match w {
                W::Picture(_, p, _) => Some(*p),
                _ => None,
            });
            assert!(
                picture.is_some_and(|p| p >= *at && p < at + 100 * MS),
                "{w:?} late"
            );
        }
    }
    let mut expected: Vec<(i64, u128)> = vec![(0, PARKED), (3_900 * MS, WALKER)];
    for t in every(4 * S, 13 * S) {
        if t <= 8 * S {
            expected.push((t, WALKER));
        }
        if (5 * S..=12 * S).contains(&t) {
            expected.push((t, RUNNER));
        }
        if t % (5 * S) == 0 {
            expected.push((t, PARKED));
        }
    }
    expected.sort();
    let mut got = measured(&out);
    got.sort();
    assert_eq!(got, expected);
    assert_eq!(
        ends(&out),
        vec![(8_100 * MS, WALKER), (12_400 * MS, RUNNER)]
    );
    assert!(!measured(&out).iter().any(|(_, id)| *id == REPLAYED));
}

/// Range edges: a binding from 6 s to 10 s. The walker and runner started before it and come in the seed at their
/// samples before 6 s; nothing at or after the binding's end is sent, so the runner (ending after it) gets no end.
#[tokio::test(flavor = "multi_thread")]
async fn a_binding_sends_nothing_outside_its_range_but_the_seed_at_its_start() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(6 * S, 10 * S, true).await;
    f.command(
        &mut b,
        &reads,
        64,
        serde_json::json!({"op": "play", "at_us": 6 * S, "rate_quarters": 4}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    out.extend(f.settle(&mut b).await);
    assert_ordered(&out);
    assert_eq!(
        tracks(&out)[..2],
        [
            &W::Tracks(1, 5 * S, vec![(PARKED, 'm')]),
            &W::Tracks(1, 5_900 * MS, vec![(WALKER, 'm'), (RUNNER, 'm')]),
        ]
    );
    let got = measured(&out);
    assert!(got.iter().all(|(at, _)| *at < 10 * S), "{got:?}");
    assert_eq!(got.last(), Some(&(9_900 * MS, RUNNER)));
    assert_eq!(ends(&out), vec![(8_100 * MS, WALKER)]);
}

/// A lane that reaches its binding's end drains its tracks before it closes: a 4 s binding played with credit 64 sends
/// its 40 pictures in one batch, before any store read is back, and still every stored sample in range (and the seed)
/// arrives before Closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_lane_that_ends_sends_every_record_before_it_closes() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(6 * S, 10 * S, true).await;
    f.command(
        &mut b,
        &reads,
        64,
        serde_json::json!({"op": "play", "at_us": 6 * S, "rate_quarters": 4}),
    )
    .await;
    let out = f.deliver(&mut b, &reads).await;
    assert_ordered(&out);
    assert_eq!(out.last(), Some(&W::Closed));
    assert_eq!(
        out.iter().filter(|w| matches!(w, W::Picture(..))).count(),
        40
    );
    let mut expected = vec![(5 * S, PARKED), (5_900 * MS, WALKER), (5_900 * MS, RUNNER)];
    for t in every(6 * S, 9_900 * MS) {
        if t <= 8 * S {
            expected.push((t, WALKER));
        }
        expected.push((t, RUNNER));
    }
    expected.sort();
    let mut got = measured(&out);
    got.sort();
    assert_eq!(got, expected);
    assert_eq!(ends(&out), vec![(8_100 * MS, WALKER)]);
    assert!(b.closed && b.stored.is_none());
}

/// A stuck store holds a lane's close at most `DRAIN`: the lane then closes without the records it could not read.
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_store_holds_the_close_of_an_ending_lane_at_most_its_cap() {
    let f = fixture();
    let stuck = Arc::new(AtomicBool::new(true));
    let store = f.store.clone();
    let hold = stuck.clone();
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || {
            while hold.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            store.lock().unwrap().reader()
        }),
    });
    let mut b = f.lane(6 * S, 10 * S, true).await;
    f.command(
        &mut b,
        &reads,
        64,
        serde_json::json!({"op": "play", "at_us": 6 * S, "rate_quarters": 4}),
    )
    .await;
    let started = std::time::Instant::now();
    let out = f.deliver(&mut b, &reads).await;
    let took = started.elapsed();
    stuck.store(false, Ordering::Relaxed);
    assert!(
        took >= stored::DRAIN && took < stored::DRAIN + std::time::Duration::from_secs(2),
        "{took:?}"
    );
    assert_eq!(out.last(), Some(&W::Closed));
    assert!(tracks(&out).is_empty());
}

/// A seek starts its epoch's first read when it lands, before Positioned: nothing of it is due before the key is sent,
/// and once the read is back (here during the client's round trip) the seed and samples go right behind the seek's
/// own pictures, in the same delivery.
#[tokio::test(flavor = "multi_thread")]
async fn a_seek_reads_its_tracks_during_the_round_trip() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 6_200 * MS}),
    )
    .await;
    assert!(
        b.stored.as_ref().unwrap().busy(),
        "the read started at the seek"
    );
    // The round trip: the read finishes, and nothing is due before the key.
    assert!(f.settle(&mut b).await.is_empty());
    b.archive.as_mut().unwrap().credit = 3;
    let out = f.deliver(&mut b, &reads).await;
    assert_ordered(&out);
    assert_eq!(
        out,
        vec![
            W::Timing(1, 100_000),
            W::Picture(1, 6 * S, true),
            W::Tracks(1, 5 * S, vec![(PARKED, 'm')]),
            W::Tracks(1, 5_900 * MS, vec![(WALKER, 'm'), (RUNNER, 'm')]),
            W::Tracks(1, 6 * S, vec![(WALKER, 'm'), (RUNNER, 'm')]),
            W::Picture(1, 6_100 * MS, false),
            W::Tracks(1, 6_100 * MS, vec![(WALKER, 'm'), (RUNNER, 'm')]),
            W::Picture(1, 6_200 * MS, false),
            W::Tracks(1, 6_200 * MS, vec![(WALKER, 'm'), (RUNNER, 'm')]),
        ]
    );
}

/// Parked replay: a lane that asks for still gets operation 6 right after each sample stored still, in the seed and
/// in the window, on the first records after a seek; the same lane without it gets none, and the record is the same
/// otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn a_lane_that_asks_for_still_gets_operation_6_after_still_samples_and_in_the_seed() {
    let f = fixture();
    let reads = f.reads();
    for asks in [true, false] {
        let mut b = if asks {
            f.still_lane(0, 60 * S).await
        } else {
            f.lane(0, 60 * S, true).await
        };
        f.command(
            &mut b,
            &reads,
            0,
            serde_json::json!({"op": "seek", "at_us": 6_200 * MS}),
        )
        .await;
        assert!(f.settle(&mut b).await.is_empty());
        b.archive.as_mut().unwrap().credit = 3;
        let mut out = f.deliver(&mut b, &reads).await;
        f.command(
            &mut b,
            &reads,
            0,
            serde_json::json!({"op": "play", "at_us": 10 * S, "rate_quarters": 4}),
        )
        .await;
        out.extend(f.one_by_one(&mut b, &reads, 3).await);
        assert_ordered(&out);
        let parked: Vec<&W> = tracks(&out)
            .into_iter()
            .filter(|w| matches!(w, W::Tracks(_, _, e) if e.iter().any(|(id, _)| *id == PARKED)))
            .collect();
        let (seed, window) = if asks {
            (
                vec![(PARKED, 'm'), (PARKED, 's')],
                vec![(PARKED, 'm'), (PARKED, 's'), (RUNNER, 'm')],
            )
        } else {
            (vec![(PARKED, 'm')], vec![(PARKED, 'm'), (RUNNER, 'm')])
        };
        assert_eq!(
            parked,
            [
                &W::Tracks(1, 5 * S, seed.clone()),
                &W::Tracks(2, 5 * S, seed),
                &W::Tracks(2, 10 * S, window),
            ],
            "asks for still: {asks}"
        );
        let stills = out
            .iter()
            .filter(|w| matches!(w, W::Tracks(_, _, e) if e.iter().any(|(_, k)| *k == 's')))
            .count();
        assert_eq!(stills, if asks { 3 } else { 0 });
    }
}

/// Seeks forward, back and into a gap each start a fresh epoch from the picture landed on: a seed of the tracks alive
/// there, then the samples up to it; never a record of the epoch before the seek.
#[tokio::test(flavor = "multi_thread")]
async fn seeks_start_afresh_from_the_picture_landed_on() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        30,
        serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    // A seek before the reads of the old epoch arrive: they are dropped at the barrier.
    f.command(
        &mut b,
        &reads,
        10,
        serde_json::json!({"op": "seek", "at_us": 20 * S}),
    )
    .await;
    assert_eq!(b.stored.as_ref().unwrap().queued(), 0);
    out.extend(f.deliver(&mut b, &reads).await);
    out.extend(f.settle(&mut b).await);
    assert_ordered(&out);
    let forward: Vec<&W> = out
        .iter()
        .skip_while(|w| **w != W::Timing(2, 100_000))
        .collect();
    assert_eq!(forward[1], &W::Picture(2, 20 * S, true));
    // At 20 s only the parked car is alive: its last stored sample before, then its sample at 20 s itself.
    let landed: Vec<&W> = tracks(&out)
        .into_iter()
        .filter(|w| matches!(w, W::Tracks(2, ..)))
        .collect();
    assert_eq!(
        landed,
        [
            &W::Tracks(2, 15 * S, vec![(PARKED, 'm')]),
            &W::Tracks(2, 20 * S, vec![(PARKED, 'm')])
        ]
    );

    // Back to 3.5 s: decoding starts at the key at 3 s, which starts the epoch and its seed.
    f.command(
        &mut b,
        &reads,
        10,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    let mut back = f.deliver(&mut b, &reads).await;
    back.extend(f.settle(&mut b).await);
    assert_ordered(&back);
    assert_eq!(back[0], W::Timing(3, 100_000));
    assert_eq!(back[1], W::Picture(3, 3 * S, true));
    let seeded: Vec<&W> = tracks(&back);
    assert_eq!(seeded[0], &W::Tracks(3, 0, vec![(PARKED, 'm')]));
    assert_eq!(seeded[1], &W::Tracks(3, 2_900 * MS, vec![(WALKER, 'm')]));
    assert_eq!(
        measured(&back).last(),
        Some(&(3_500 * MS, WALKER)),
        "the samples run to the picture landed on"
    );

    // Into the gap at 35 s: the nearest picture is the key at 40 s, after a Gap notice; the seed is the parked car's
    // sample at 35 s.
    f.command(
        &mut b,
        &reads,
        10,
        serde_json::json!({"op": "seek", "at_us": 35 * S}),
    )
    .await;
    let mut gap = f.deliver(&mut b, &reads).await;
    gap.extend(f.settle(&mut b).await);
    assert_ordered(&gap);
    assert_eq!(
        gap[..2],
        [W::Timing(4, 100_000), W::Picture(4, 40 * S, true)]
    );
    assert_eq!(
        tracks(&gap),
        [
            &W::Tracks(4, 35 * S, vec![(PARKED, 'm')]),
            &W::Tracks(4, 40 * S, vec![(PARKED, 'm')])
        ]
    );
}

/// Scrub and step: each lands on one picture in a fresh epoch, with the boxes for it.
#[tokio::test(flavor = "multi_thread")]
async fn scrub_and_step_carry_the_boxes_of_their_picture() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "scrub", "at_us": 6_300 * MS}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    out.extend(f.settle(&mut b).await);
    assert_ordered(&out);
    assert_eq!(
        out,
        vec![
            W::Timing(1, 100_000),
            W::Picture(1, 6 * S, true),
            W::Tracks(1, 5 * S, vec![(PARKED, 'm')]),
            W::Tracks(1, 5_900 * MS, vec![(WALKER, 'm'), (RUNNER, 'm')]),
            W::Tracks(1, 6 * S, vec![(WALKER, 'm'), (RUNNER, 'm')]),
        ]
    );
    // A step forward from 6 s decodes from that key through 6.1 s.
    f.command(
        &mut b,
        &reads,
        10,
        serde_json::json!({"op": "step", "from_us": 6 * S, "sequence": 60, "direction": "forward"}),
    )
    .await;
    let mut step = f.deliver(&mut b, &reads).await;
    step.extend(f.settle(&mut b).await);
    assert_ordered(&step);
    assert_eq!(
        step[..2],
        [W::Timing(2, 100_000), W::Picture(2, 6 * S, true)]
    );
    assert_eq!(
        step.last(),
        Some(&W::Tracks(
            2,
            6_100 * MS,
            vec![(WALKER, 'm'), (RUNNER, 'm')]
        ))
    );
}

/// Above 4× only keys are sent, each in a fresh epoch: Timing says no detector period and no Tracks follow, as the
/// web client draws no boxes at 8×.
#[tokio::test(flavor = "multi_thread")]
async fn key_only_play_sends_no_tracks() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        5,
        serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 32}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    out.extend(f.settle(&mut b).await);
    assert_eq!(out.len(), 10, "{out:?}");
    assert!(
        out.iter()
            .all(|w| matches!(w, W::Timing(_, 0) | W::Picture(_, _, true))),
        "{out:?}"
    );
}

/// Play across the gap: the old epoch's records stop at its last picture; after the Gap, the new epoch at 40 s starts
/// with its own seed.
#[tokio::test(flavor = "multi_thread")]
async fn play_across_a_gap_seeds_the_next_run_afresh() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "play", "at_us": 29 * S, "rate_quarters": 4}),
    )
    .await;
    let out = f.one_by_one(&mut b, &reads, 15).await;
    assert_ordered(&out);
    let at = out.iter().position(|w| matches!(w, W::Gap(..))).unwrap();
    assert_eq!(out[at], W::Gap(29_900 * MS + 100 * MS, 40 * S));
    assert_eq!(
        out[at + 1..at + 4],
        [
            W::Timing(2, 100_000),
            W::Picture(2, 40 * S, true),
            W::Tracks(2, 35 * S, vec![(PARKED, 'm')])
        ]
    );
}

/// A lane that did not ask gets no Tracks and zero Timing; a server with no store sends none and zero Timing; a
/// camera with no analysis data sends none; and a stream the camera's analysis says shows another view gets none.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_for_a_lane_that_did_not_ask_a_server_without_a_store_or_another_view() {
    let f = fixture();
    let reads = f.reads();
    let play = serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4});
    let run = |b: Binding, reads: Option<stored::Reads>| {
        let (f, play) = (&f, play.clone());
        async move {
            let mut b = b;
            f.command(&mut b, &reads, 20, play).await;
            let mut out = f.deliver(&mut b, &reads).await;
            out.extend(f.settle(&mut b).await);
            out
        }
    };
    let out = run(f.lane(0, 60 * S, false).await, reads.clone()).await;
    assert!(b_is_plain(&out, 0), "{out:?}");
    let out = run(f.lane(0, 60 * S, true).await, None).await;
    assert!(b_is_plain(&out, 0), "{out:?}");
    // Another camera, with nothing in the store.
    let mut other = f.lane(0, 60 * S, true).await;
    other.stored = Some(stored::StoredTracks::new(
        "22222222-0000-4000-8000-000000000002",
        true,
        f.base + 60 * S,
        false,
    ));
    let out = run(other, reads.clone()).await;
    assert!(b_is_plain(&out, 100_000), "{out:?}");
    // Analysis reads the sub stream and the main stream shows another view.
    struct Separate(sw_track_bus::TrackBus);
    impl LiveTracks for Separate {
        fn camera(&self, _: &str) -> Option<AnalysedCamera> {
            Some(AnalysedCamera {
                bus: self.0.clone(),
                analysed: StreamKind::Sub,
                same_view: false,
                delay_p95_us: None,
            })
        }
    }
    let separate = Separate(sw_track_bus::TrackBus::default());
    let out = run(
        f.lane_with(0, 60 * S, true, false, Some(&separate)).await,
        reads.clone(),
    )
    .await;
    assert!(b_is_plain(&out, 0), "{out:?}");
}

/// Pictures with Timing of `period` and no Tracks.
fn b_is_plain(out: &[W], period: u32) -> bool {
    !out.is_empty()
        && tracks(out).is_empty()
        && out
            .iter()
            .all(|w| matches!(w, W::Picture(..)) || *w == W::Timing(1, period))
}

/// A pause keeps the paused epoch but sends nothing past its last picture: the samples read beyond it are dropped
/// at the pause, and a draining lane's pause drops its epoch, as a positioning command does.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_sends_nothing_past_the_paused_picture() {
    let f = fixture();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        20,
        serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    // Its reads back: samples are queued beyond the newest picture when the pause comes.
    let s = b.stored.as_mut().unwrap();
    reads_done(s).await;
    assert!(s.queued() > 0);
    b.archive.as_mut().unwrap().pause();
    paused(&mut b);
    out.extend(f.settle(&mut b).await);
    assert_ordered(&out);
    assert!(measured(&out).iter().all(|(at, _)| *at <= 5_900 * MS));
    assert!(measured(&out).contains(&(5_900 * MS, RUNNER)));
    assert_eq!(b.stored.as_ref().unwrap().queued(), 0);
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 20 * S}),
    )
    .await;
    assert_eq!(b.stored.as_ref().unwrap().queued(), 0);
    // A lane draining at its end drops its epoch on a pause.
    let mut b = f.lane(6 * S, 10 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "play", "at_us": 6 * S, "rate_quarters": 4}),
    )
    .await;
    b.ending = Some(Box::pin(tokio::time::sleep(stored::DRAIN)));
    paused(&mut b);
    assert!(f.settle(&mut b).await.is_empty());
    assert_eq!(b.stored.as_ref().map(|s| s.queued()), Some(0));
    assert!(b.stored.as_ref().unwrap().drained());
}

/// A store that does not answer never holds up pictures: they are all sent while its read is stuck, and the records
/// follow, late and in order, once it answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_store_never_delays_pictures() {
    let f = fixture();
    let stuck = Arc::new(AtomicBool::new(true));
    let store = f.store.clone();
    let hold = stuck.clone();
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || {
            while hold.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            store.lock().unwrap().reader()
        }),
    });
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        30,
        serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4}),
    )
    .await;
    let started = std::time::Instant::now();
    let mut out = f.deliver(&mut b, &reads).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert_eq!(
        out.iter().filter(|w| matches!(w, W::Picture(..))).count(),
        30
    );
    assert!(tracks(&out).is_empty());
    stuck.store(false, Ordering::Relaxed);
    out.extend(f.settle(&mut b).await);
    assert_ordered(&out);
    assert_eq!(
        measured(&out).last(),
        Some(&(6_900 * MS, RUNNER)),
        "every sample up to the last picture sent"
    );
}

/// A fast reader over a dense store (300 tracks at 10 Hz for 30 s, 90,000 samples): the lane's queue never holds more
/// than `QUEUED_MAX` entries (within `CHARGE`, which the binding's memory charge includes), and every sample up to the
/// last picture still arrives exactly once, in order, records split at 256 entries.
#[tokio::test(flavor = "multi_thread")]
async fn the_queue_stays_bounded_under_a_fast_reader_and_a_dense_store() {
    let base = (now() - 3600 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let archive = record(one.path(), base, &every(0, 29_900 * MS));
    let (mut store, live, _) = open_store(two.path());
    let mut ops = vec![];
    for id in 100..400u128 {
        ops.extend(track(
            id,
            live,
            base,
            &every(0, 29_900 * MS),
            Some(29_900 * MS),
        ));
    }
    store.apply(ops).unwrap();
    let f = Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    };
    let reads = f.reads();
    let mut b = f.lane(0, 30 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "play", "at_us": 0, "rate_quarters": 16}),
    )
    .await;
    let mut out = vec![];
    let mut most = 0;
    // 256 of the binding's 300 pictures, so the lane plays on.
    for _ in 0..4 {
        b.archive.as_mut().unwrap().credit = 64;
        out.extend(f.deliver(&mut b, &reads).await);
        most = most.max(b.stored.as_ref().unwrap().queued());
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            b.stored.as_mut().unwrap().pump();
            most = most.max(b.stored.as_ref().unwrap().queued());
            out.extend(stored_messages(&mut b).into_iter().map(|m| f.read(m)));
        }
    }
    out.extend(f.settle(&mut b).await);
    most = most.max(b.stored.as_ref().unwrap().queued());
    assert!(most <= stored::QUEUED_MAX, "{most} entries queued");
    assert!(most > 0);
    assert_ordered(&out);
    let pictures = out.iter().filter(|w| matches!(w, W::Picture(..))).count() as i64;
    let last = (pictures - 1) * 100 * MS;
    let got = measured(&out);
    assert_eq!(got.len() as i64, 300 * pictures, "every sample once");
    let mut sorted = got.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), got.len());
    assert!(got.iter().all(|(at, _)| *at <= last));
    assert!(
        tracks(&out)
            .iter()
            .all(|w| matches!(w, W::Tracks(_, _, e) if e.len() <= 256))
    );
}

/// Near the newest picture, samples may not be stored yet: a following lane reads only up to 3 s before the server's
/// time and looks again each second, so the newest boxes come late but none is lost or sent twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_following_lane_near_the_newest_picture_gets_every_box_late() {
    // The last sample (base + 4.9 s) is at most 1.1 s old here, so the first read finds some of them unsettled even
    // when building the archive and store below takes nearly 2 s on a loaded machine.
    let base = (now() - 5 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let archive = record(one.path(), base, &every(0, 4_900 * MS));
    let (mut store, live, _) = open_store(two.path());
    store
        .apply(track(WALKER, live, base, &every(0, 4_900 * MS), None))
        .unwrap();
    let f = Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    };
    let reads = f.reads();
    let mut b = f.lane_with(0, 60 * S, true, true, None).await;
    f.command(
        &mut b,
        &reads,
        64,
        serde_json::json!({"op": "play", "at_us": 0, "rate_quarters": 4}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    assert_eq!(
        out.iter().filter(|w| matches!(w, W::Picture(..))).count(),
        50
    );
    // The first read stops at the settle horizon.
    let s = b.stored.as_mut().unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        std::future::poll_fn(|cx| {
            let _ = s.poll_ready(cx);
            if s.queued() > 0 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }),
    )
    .await
    .unwrap();
    out.extend(stored_messages(&mut b).into_iter().map(|m| f.read(m)));
    let early = measured(&out).len();
    assert!(early < 50, "{early} boxes read before they settled");
    // Then the rest, as they settle: each wait ends only when the lane's own waker is woken.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    while measured(&out).len() < 50 {
        let s = b.stored.as_mut().unwrap();
        tokio::time::timeout_at(deadline, std::future::poll_fn(|cx| s.poll_ready(cx)))
            .await
            .unwrap_or_else(|_| panic!("woken with {} boxes", measured(&out).len()));
        out.extend(stored_messages(&mut b).into_iter().map(|m| f.read(m)));
    }
    assert_ordered(&out);
    let got = measured(&out);
    assert_eq!(
        got,
        every(0, 4_900 * MS)
            .into_iter()
            .map(|t| (t, WALKER))
            .collect::<Vec<_>>()
    );
}

/// A lane whose read stops at the settle horizon registers its waker on the retry: started 2 s before now with a sample
/// at its start, it is woken (with nothing else polling it) once the sample settles, a little over a second later.
#[tokio::test(flavor = "multi_thread")]
async fn a_lane_waiting_at_the_settle_horizon_is_woken_by_its_retry() {
    let at = now() - 2 * S;
    let dir = tempfile::tempdir().unwrap();
    let (mut store, live, _) = open_store(dir.path());
    store
        .apply(track(WALKER, live, at, &[0, 100 * MS], None))
        .unwrap();
    let store = Arc::new(Mutex::new(store));
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || store.lock().unwrap().reader()),
    });
    let mut s = stored::StoredTracks::new(CAMERA, true, i64::MAX, false);
    s.reset(at, false, reads);
    s.sent(at, false);
    tokio::time::timeout(
        std::time::Duration::from_millis(3500),
        std::future::poll_fn(|cx| s.poll_ready(cx)),
    )
    .await
    .expect("woken once the sample settles");
    assert_eq!(s.take(16).first().map(|(t, _)| *t), Some(at));
}

/// A lane starting within 3 s of now waits for its start to settle before it reads its seed: a sample from just before
/// the start, stored a moment after the lane starts (as the store's writer does), is in the seed.
#[tokio::test(flavor = "multi_thread")]
async fn a_seed_near_now_waits_for_its_samples_to_settle() {
    let at = now() - S;
    let dir = tempfile::tempdir().unwrap();
    let (store, live, _) = open_store(dir.path());
    let store = Arc::new(Mutex::new(store));
    let reader = store.clone();
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || reader.lock().unwrap().reader()),
    });
    let mut s = stored::StoredTracks::new(CAMERA, true, i64::MAX, false);
    s.reset(at, false, reads);
    s.sent(at, false);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    store
        .lock()
        .unwrap()
        .apply(track(WALKER, live, at, &[-500 * MS, 0], None))
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(4),
        std::future::poll_fn(|cx| s.poll_ready(cx)),
    )
    .await
    .expect("the seed once its start settles");
    let first = s.take(1);
    assert_eq!(first.first().map(|(t, _)| *t), Some(at - 500 * MS));
}

/// A binding that is not following and ends within 3 s of now: its last pictures go out before their samples settle,
/// and its drain sends them as soon as the settle horizon passes its last picture, with no read in between (a read below
/// the horizon covers at least `STEP_US` or reaches the end). The play starts 250 ms before that moment.
#[tokio::test(flavor = "multi_thread")]
async fn a_binding_ending_near_now_drains_its_last_samples_once_they_settle() {
    // The last picture, at 4.9 s, settles 3 s later, about a second from now.
    let base = now() - 7 * S;
    let settles = base + 4_900 * MS + 3 * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let archive = record(one.path(), base, &every(0, 4_900 * MS));
    let (mut store, live, _) = open_store(two.path());
    store
        .apply(track(WALKER, live, base, &every(0, 4_900 * MS), None))
        .unwrap();
    let f = Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    };
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (store, counted) = (f.store.clone(), count.clone());
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            store.lock().unwrap().reader()
        }),
    });
    let mut b = f.lane(0, 5 * S, true).await;
    let early = settles - 250 * MS - now();
    assert!(
        early > 0,
        "the setup took too long for the test to mean anything"
    );
    tokio::time::sleep(std::time::Duration::from_micros(early as u64)).await;
    let started = std::time::Instant::now();
    f.command(
        &mut b,
        &reads,
        64,
        serde_json::json!({"op": "play", "at_us": 0, "rate_quarters": 4}),
    )
    .await;
    let out = f.deliver(&mut b, &reads).await;
    let took = started.elapsed();
    assert_ordered(&out);
    assert_eq!(out.last(), Some(&W::Closed));
    assert_eq!(
        measured(&out),
        every(0, 4_900 * MS)
            .into_iter()
            .map(|t| (t, WALKER))
            .collect::<Vec<_>>()
    );
    assert!(took < std::time::Duration::from_millis(700), "{took:?}");
    // Two reads: one up to the horizon when the play starts, one when the last picture settles; none in between.
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

/// Two recorded lanes waiting for credit with records due take turns at the socket, a turn each, as pictures and live
/// track batches do: the lower lane never sends its whole backlog first.
#[tokio::test(flavor = "multi_thread")]
async fn lanes_with_records_due_take_turns() {
    use futures_util::FutureExt;
    let f = fixture();
    let reads = f.reads();
    let mut lanes = Bindings::new();
    for lane in [1u16, 2] {
        let mut b = f.lane(0, 60 * S, true).await;
        f.command(
            &mut b,
            &reads,
            30,
            serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4}),
        )
        .await;
        // Its key at 4 s and pictures to 7 s sent, and its reads back, with nothing taken.
        b.epoch = 1;
        let s = b.stored.as_mut().unwrap();
        s.reset(f.base + 4 * S, false, reads.clone());
        s.sent(f.base + 7 * S, false);
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            std::future::poll_fn(|cx| {
                let _ = s.poll_ready(cx);
                if s.busy() {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        )
        .await
        .unwrap();
        b.archive.as_mut().unwrap().credit = 0;
        lanes.insert(lane, b);
    }
    let mut turn = Turn::default();
    let mut order = vec![];
    // Each lane has 33 records due (from the seed's 0 s to 7 s): two full turns of 16 and one of 1.
    for _ in 0..4 {
        let ready = next_ready(&mut lanes, turn).now_or_never().unwrap();
        turn.note(&ready);
        let Ready::Stored(lane) = ready else {
            panic!("records are due");
        };
        order.push((lane, stored_messages(lanes.get_mut(&lane).unwrap()).len()));
    }
    assert_eq!(order, vec![(1, 16), (2, 16), (1, 16), (2, 16)]);
}

/// Wait until `s` has no read in flight and none to try again, taking nothing.
async fn reads_done(s: &mut stored::StoredTracks) {
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        std::future::poll_fn(|cx| {
            let _ = s.poll_ready(cx);
            if s.busy() {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        }),
    )
    .await
    .expect("the reads finish");
}

/// Reads of `store` on `pool` that block while `gate` is set and fail the first `failures` times, counted in `count`.
fn gated_reads(
    store: Arc<Mutex<AnalysisStore>>,
    pool: crate::footage::Footage,
    gate: Arc<AtomicBool>,
    failures: usize,
    count: Arc<std::sync::atomic::AtomicUsize>,
) -> Option<stored::Reads> {
    Some(stored::Reads {
        pool,
        reader: Arc::new(move || {
            while gate.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if count.fetch_add(1, Ordering::Relaxed) < failures {
                return Err(sw_analysis_store::StoreError::BadChunk);
            }
            store.lock().unwrap().reader()
        }),
    })
}

/// The times of every record `s` has due.
fn due_times(s: &mut stored::StoredTracks) -> Vec<i64> {
    s.take(usize::MAX).into_iter().map(|(t, _)| t).collect()
}

/// A full read queue refuses a lane's read: that lane tries again a second later and gets the same records as the
/// lanes whose reads were taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_lane_refused_by_a_full_read_queue_tries_again() {
    let f = fixture();
    let gate = Arc::new(AtomicBool::new(true));
    // One thread and a queue of one: the first read holds the thread, the second waits, the third is refused.
    let reads = gated_reads(
        f.store.clone(),
        crate::footage::Footage::named(1, 1, "test-tracks").unwrap(),
        gate.clone(),
        0,
        Arc::default(),
    );
    let at = f.base + 4 * S;
    let mut lanes: Vec<_> = (0..3)
        .map(|_| stored::StoredTracks::new(CAMERA, true, f.base + 60 * S, false))
        .collect();
    for s in &mut lanes {
        s.reset(at, false, reads.clone());
        s.sent(at, false);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!lanes[0].retrying() && !lanes[1].retrying());
    assert!(lanes[2].retrying(), "the third read was refused");
    gate.store(false, Ordering::Relaxed);
    let started = std::time::Instant::now();
    for s in &mut lanes {
        reads_done(s).await;
    }
    assert!(started.elapsed() >= std::time::Duration::from_millis(700));
    let expected = due_times(&mut lanes[0]);
    assert_eq!(
        expected,
        vec![0, f.base + 3_900 * MS, at]
            .into_iter()
            .map(|t| if t == 0 { f.base } else { t })
            .collect::<Vec<_>>()
    );
    assert_eq!(due_times(&mut lanes[1]), expected);
    assert_eq!(due_times(&mut lanes[2]), expected);
}

/// A store read that fails is tried again a second later, and the lane then gets its records.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_store_read_is_tried_again() {
    let f = fixture();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reads = gated_reads(
        f.store.clone(),
        crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        Arc::new(AtomicBool::new(false)),
        1,
        count.clone(),
    );
    let at = f.base + 4 * S;
    let mut s = stored::StoredTracks::new(CAMERA, true, f.base + 60 * S, false);
    s.reset(at, false, reads);
    s.sent(at, false);
    let started = std::time::Instant::now();
    reads_done(&mut s).await;
    assert!(started.elapsed() >= std::time::Duration::from_millis(900));
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_eq!(due_times(&mut s), vec![f.base, f.base + 3_900 * MS, at]);
}

/// A seed holds at most `SEED_TRACKS` tracks, the ones with the newest samples, oldest first.
#[tokio::test(flavor = "multi_thread")]
async fn a_seed_holds_the_tracks_with_the_newest_samples_up_to_its_cap() {
    let at = (now() - 3600 * S) / S * S;
    let dir = tempfile::tempdir().unwrap();
    let (mut store, live, _) = open_store(dir.path());
    let mut ops = vec![];
    for i in 0..300i64 {
        ops.extend(track(1000 + i as u128, live, at, &[-(i + 1) * MS], None));
    }
    store.apply(ops).unwrap();
    let store = Arc::new(Mutex::new(store));
    let reads = gated_reads(
        store,
        crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        Arc::new(AtomicBool::new(false)),
        0,
        Arc::default(),
    );
    let mut s = stored::StoredTracks::new(CAMERA, true, at + 60 * S, false);
    s.reset(at, false, reads);
    s.sent(at, false);
    reads_done(&mut s).await;
    let records = s.take(usize::MAX);
    assert_eq!(records.len(), stored::SEED_TRACKS);
    let times: Vec<i64> = records.iter().map(|(t, _)| *t).collect();
    let expected: Vec<i64> = (1..=stored::SEED_TRACKS as i64)
        .rev()
        .map(|i| at - i * MS)
        .collect();
    assert_eq!(times, expected);
    assert!(records.iter().all(|(_, e)| e.len() == 1));
}

/// A lane remembers at most `KNOWN_TRACKS` tracks to end: of 1,100 tracks that start and end in one read, all are sent
/// and the first 1,024 get their operation 3.
#[tokio::test(flavor = "multi_thread")]
async fn a_lane_ends_at_most_its_cap_of_remembered_tracks() {
    let at = (now() - 3600 * S) / S * S;
    let dir = tempfile::tempdir().unwrap();
    let (mut store, live, _) = open_store(dir.path());
    let mut ops = vec![];
    for i in 0..1100i64 {
        ops.extend(track(1000 + i as u128, live, at, &[i * MS], Some(i * MS)));
    }
    store.apply(ops).unwrap();
    let reads = gated_reads(
        Arc::new(Mutex::new(store)),
        crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        Arc::new(AtomicBool::new(false)),
        0,
        Arc::default(),
    );
    let mut s = stored::StoredTracks::new(CAMERA, true, at + 60 * S, false);
    s.reset(at, false, reads);
    s.sent(at + 10 * S, false);
    reads_done(&mut s).await;
    let entries: Vec<Track> = s
        .take(usize::MAX)
        .into_iter()
        .flat_map(|(_, e)| e)
        .collect();
    let measured: BTreeSet<[u8; 16]> = entries
        .iter()
        .filter(|t| matches!(t.op, TrackOp::Measured(_)))
        .map(|t| t.id)
        .collect();
    let ended: Vec<u128> = entries
        .iter()
        .filter(|t| t.op == TrackOp::End)
        .map(|t| u128::from_be_bytes(t.id))
        .collect();
    assert_eq!(measured.len(), 1100);
    assert_eq!(ended.len(), stored::KNOWN_TRACKS);
    assert_eq!(
        ended.iter().copied().collect::<BTreeSet<_>>(),
        (1000..1000 + stored::KNOWN_TRACKS as u128).collect()
    );
}

/// The same samples marked still, as the store keeps a parked track's.
fn still(mut ops: Vec<WriteOp>) -> Vec<WriteOp> {
    for op in &mut ops {
        if let WriteOp::Samples { samples, .. } = op {
            for s in samples {
                s.still = true;
            }
        }
    }
    ops
}

/// A lane that asked for operation 6 sends it only for a track it remembers, so can end: of
/// 1,100 still tracks that start and end in one read, all are sent, and the first 1,024 get operation 6 and
/// operation 3; the rest are plain samples, which a client expires as any bright box.
#[tokio::test(flavor = "multi_thread")]
async fn operation_6_goes_only_to_tracks_the_lane_can_end() {
    let at = (now() - 3600 * S) / S * S;
    let dir = tempfile::tempdir().unwrap();
    let (mut store, live, _) = open_store(dir.path());
    let mut ops = vec![];
    for i in 0..1100i64 {
        ops.extend(still(track(
            1000 + i as u128,
            live,
            at,
            &[i * MS],
            Some(i * MS),
        )));
    }
    store.apply(ops).unwrap();
    let reads = gated_reads(
        Arc::new(Mutex::new(store)),
        crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        Arc::new(AtomicBool::new(false)),
        0,
        Arc::default(),
    );
    let mut s = stored::StoredTracks::new(CAMERA, true, at + 60 * S, true);
    s.reset(at, false, reads);
    s.sent(at + 10 * S, false);
    reads_done(&mut s).await;
    let entries: Vec<Track> = s
        .take(usize::MAX)
        .into_iter()
        .flat_map(|(_, e)| e)
        .collect();
    let ids = |op: fn(&TrackOp) -> bool| -> BTreeSet<u128> {
        entries
            .iter()
            .filter(|t| op(&t.op))
            .map(|t| u128::from_be_bytes(t.id))
            .collect()
    };
    let remembered: BTreeSet<u128> = (1000..1000 + stored::KNOWN_TRACKS as u128).collect();
    assert_eq!(ids(|op| matches!(op, TrackOp::Measured(_))).len(), 1100);
    assert_eq!(ids(|op| *op == TrackOp::End), remembered);
    assert_eq!(ids(|op| *op == TrackOp::Still), remembered);
}

/// A sample and its operation 6 are never split between records: with 255 moving samples
/// before a still one at one time, the 256th sample starts a new record with its operation 6, in the seed and in the
/// window.
#[tokio::test(flavor = "multi_thread")]
async fn a_sample_and_its_operation_6_share_a_record() {
    let at = (now() - 3600 * S) / S * S;
    let dir = tempfile::tempdir().unwrap();
    let (mut store, live, _) = open_store(dir.path());
    let mut ops = vec![];
    // The seed's 256 tracks, each with its newest sample a millisecond before the key; the window's 256, at 1 s.
    for (first, t) in [(1000u128, -MS), (2000u128, S)] {
        for i in 0..256u128 {
            let samples = track(first + i, live, at, &[t], None);
            ops.extend(if i == 255 { still(samples) } else { samples });
        }
    }
    store.apply(ops).unwrap();
    let reads = gated_reads(
        Arc::new(Mutex::new(store)),
        crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        Arc::new(AtomicBool::new(false)),
        0,
        Arc::default(),
    );
    let mut s = stored::StoredTracks::new(CAMERA, true, at + 60 * S, true);
    s.reset(at, false, reads);
    s.sent(at + 2 * S, false);
    reads_done(&mut s).await;
    let records = s.take(usize::MAX);
    let sizes: Vec<(i64, usize)> = records.iter().map(|(t, e)| (*t, e.len())).collect();
    assert_eq!(
        sizes,
        [(at - MS, 255), (at - MS, 2), (at + S, 255), (at + S, 2)]
    );
    for (_, entries) in &records {
        for (i, entry) in entries.iter().enumerate() {
            if entry.op == TrackOp::Still {
                assert!(i > 0 && entries[i - 1].id == entry.id);
                assert!(matches!(entries[i - 1].op, TrackOp::Measured(_)));
            }
        }
    }
}

/// A track sent open whose later reads no longer report it (it ended in the store before their start) gets its end
/// from a lookup of the track, at the start of the read that missed it.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_track_missing_from_a_later_read_is_ended_from_a_lookup() {
    let base = (now() - 3600 * S) / S * S;
    let dir = tempfile::tempdir().unwrap();
    let (mut store, live, _) = open_store(dir.path());
    store
        .apply(track(WALKER, live, base, &every(0, 2 * S), None))
        .unwrap();
    let store = Arc::new(Mutex::new(store));
    let reads = gated_reads(
        store.clone(),
        crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        Arc::new(AtomicBool::new(false)),
        0,
        Arc::default(),
    );
    let mut s = stored::StoredTracks::new(CAMERA, true, base + 60 * S, false);
    s.reset(base, false, reads);
    // Up to 4 s sent: the first read covers 0 to 10 s, and the next waits until less than 5 s is read ahead.
    s.sent(base + 4 * S, false);
    reads_done(&mut s).await;
    let first: Vec<Track> = s
        .take(usize::MAX)
        .into_iter()
        .flat_map(|(_, e)| e)
        .collect();
    assert_eq!(first.len(), 21);
    assert!(first.iter().all(|t| matches!(t.op, TrackOp::Measured(_))));
    // Then it ends in the store at 2.05 s, before the next read starts at 10 s.
    let ended = track(WALKER, live, base, &[0, 2_050 * MS], Some(2_050 * MS))
        .pop()
        .unwrap();
    store.lock().unwrap().apply(vec![ended]).unwrap();
    s.sent(base + 10 * S, false);
    reads_done(&mut s).await;
    let records = s.take(usize::MAX);
    assert_eq!(
        records,
        vec![(
            base + 10 * S,
            vec![Track {
                id: Uuid::from_u128(WALKER).into_bytes(),
                op: TrackOp::End,
            }]
        )]
    );
}

/// A format change mid-play is a reset key: a new epoch with its own Timing and a fresh seed at that picture.
#[tokio::test(flavor = "multi_thread")]
async fn a_format_change_mid_play_starts_a_fresh_epoch_with_its_seed() {
    let base = (now() - 3600 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let archive = record_with(one.path(), base, &every(0, 19_900 * MS), Some(10 * S));
    let (mut store, live, _) = open_store(two.path());
    let parked: Vec<i64> = (0..=4).map(|n| n * 5 * S).collect();
    let mut ops = track(PARKED, live, base, &parked, None);
    ops.extend(track(
        WALKER,
        live,
        base,
        &every(8 * S, 12 * S),
        Some(12 * S),
    ));
    store.apply(ops).unwrap();
    let f = Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    };
    let reads = f.reads();
    let mut b = f.lane(0, 20 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "play", "at_us": 9 * S, "rate_quarters": 4}),
    )
    .await;
    let out = f.one_by_one(&mut b, &reads, 15).await;
    assert_ordered(&out);
    let at = out
        .iter()
        .position(|w| *w == W::Picture(2, 10 * S, true))
        .unwrap();
    assert_eq!(out[at - 1], W::Timing(2, 100_000));
    assert_eq!(
        out[at + 1..at + 4],
        [
            W::Tracks(2, 5 * S, vec![(PARKED, 'm')]),
            W::Tracks(2, 9_900 * MS, vec![(WALKER, 'm')]),
            W::Tracks(2, 10 * S, vec![(PARKED, 'm'), (WALKER, 'm')]),
        ]
    );
}

/// A fixture near now: pictures every 100 ms from 0 to 3.9 s with `base` 4 s before now (a key every second), and
/// the walker stored every 100 ms from 0 to `stored_to`, still going: the rest of its samples are not stored yet.
fn near_now(stored_to: i64) -> (Fixture, RunId) {
    let base = (now() - 4 * S) / (100 * MS) * (100 * MS);
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let archive = record(one.path(), base, &every(0, 3_900 * MS));
    let (mut store, live, _) = open_store(two.path());
    store
        .apply(track(WALKER, live, base, &every(0, stored_to), None))
        .unwrap();
    let f = Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    };
    (f, live)
}

impl Fixture {
    /// Store the walker's samples from `from` to `to` (from the base) with its row's newest time, as the analysis
    /// writer does a moment after the pictures were analysed; returns the server's time once they are stored.
    fn store_walker(&self, run: RunId, from: i64, to: i64) -> i64 {
        let mut ops = track(WALKER, run, self.base, &[0, to], None);
        ops.truncate(1);
        ops.push(WriteOp::Samples {
            track: Uuid::from_u128(WALKER),
            samples: every(from, to)
                .into_iter()
                .map(|t| sample(self.base + t, WALKER as u16))
                .collect(),
        });
        self.store.lock().unwrap().apply(ops).unwrap();
        now()
    }

    /// Wait until the lane has sent a box at or after `at` (from the base), at most until `deadline` on the server's
    /// clock, taking every record due on the way. Returns them and the server's time when the last came.
    async fn boxes_until(&self, b: &mut Binding, at: i64, deadline: i64) -> (Vec<W>, i64) {
        self.box_of_until(b, at, None, deadline).await
    }

    /// As [`Fixture::boxes_until`], for a box of `track` when one is given.
    async fn box_of_until(
        &self,
        b: &mut Binding,
        at: i64,
        track: Option<u128>,
        deadline: i64,
    ) -> (Vec<W>, i64) {
        let mut out = vec![];
        let mut came = now();
        while !measured(&out)
            .iter()
            .any(|(t, id)| *t >= at && track.is_none_or(|k| k == *id))
        {
            let left = deadline - now();
            assert!(left > 0, "no box at {at} by the deadline: {out:?}");
            let s = b.stored.as_mut().unwrap();
            let ready = tokio::time::timeout(
                std::time::Duration::from_micros(left as u64),
                std::future::poll_fn(|cx| s.poll_ready(cx)),
            )
            .await;
            assert!(ready.is_ok(), "no box at {at} by the deadline: {out:?}");
            out.extend(stored_messages(b).into_iter().map(|m| self.read(m)));
            came = now();
        }
        (out, came)
    }
}

/// A seek to a picture half a second old lands before the store has the samples around it (the analysis and the
/// writer's 500 ms batches take a moment). The lane keeps looking while the picture stays on screen and sends them
/// once they are stored: the seed (the walker's sample just before the key) and every sample up to the picture,
/// within a second of the store having them, long before the picture is 3 s old; nothing past the picture.
#[tokio::test(flavor = "multi_thread")]
async fn a_still_picture_near_now_gets_its_boxes_soon_after_the_store_has_them() {
    let (f, run) = near_now(2 * S);
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let mut out = f.deliver(&mut b, &reads).await;
    assert_eq!(
        out.iter().filter(|w| matches!(w, W::Picture(..))).count(),
        6
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    b.stored.as_mut().unwrap().pump();
    out.extend(stored_messages(&mut b).into_iter().map(|m| f.read(m)));
    let picture = f.base + 3_500 * MS;
    let stored = f.store_walker(run, 2_100 * MS, 3_900 * MS);
    assert!(
        stored < picture + 1_500 * MS,
        "the setup took too long for the test to mean anything"
    );
    // The old rule sent them only once the picture was 3 s old.
    let (more, came) = f
        .boxes_until(&mut b, 3_500 * MS, picture + 2_500 * MS)
        .await;
    out.extend(more);
    assert!(
        came - stored < S,
        "{} ms after the store had them",
        (came - stored) / MS
    );
    out.extend(f.settle(&mut b).await);
    assert_ordered_held(&out);
    // The seed as the store had it at the seek (the walker's sample at 2 s), then as it has it once the rest came.
    let mut expected = vec![(2 * S, WALKER), (2_900 * MS, WALKER)];
    expected.extend(every(3 * S, 3_500 * MS).into_iter().map(|t| (t, WALKER)));
    assert_eq!(measured(&out), expected);
}

/// A pause of a lane playing near now: the pictures before it went out before their samples were stored. The lane keeps
/// the paused epoch's reads, and the samples up to its last picture follow the pause once they are stored; nothing
/// past that picture.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_near_now_sends_the_boxes_of_the_pictures_sent_once_stored() {
    let (f, run) = near_now(2 * S);
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        20,
        serde_json::json!({"op": "play", "at_us": S, "rate_quarters": 4}),
    )
    .await;
    let mut out = f.deliver(&mut b, &reads).await;
    assert_eq!(
        out.iter().rfind(|w| matches!(w, W::Picture(..))),
        Some(&W::Picture(1, 2_900 * MS, false))
    );
    b.archive.as_mut().unwrap().pause();
    paused(&mut b);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let picture = f.base + 2_900 * MS;
    let stored = f.store_walker(run, 2_100 * MS, 3_900 * MS);
    assert!(
        stored < picture + 2 * S,
        "the setup took too long for the test to mean anything"
    );
    let (more, came) = f.boxes_until(&mut b, 2_900 * MS, picture + 3 * S).await;
    out.extend(more);
    assert!(
        came - stored < S,
        "{} ms after the store had them",
        (came - stored) / MS
    );
    out.extend(f.settle(&mut b).await);
    assert_ordered_held(&out);
    let mut expected = vec![(900 * MS, WALKER)];
    expected.extend(every(S, 2_900 * MS).into_iter().map(|t| (t, WALKER)));
    assert_eq!(measured(&out), expected);
}

/// A parked car's last measurement is skipped (a still track stores a sample only every 5 s), and
/// the tracker stores it when the car's track ends, after later samples of the walker. A held picture near now keeps
/// reading until it settles, so the car's last box reaches it then, before the picture is 3 s old.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_picture_near_now_gets_a_tracks_last_sample_stored_after_later_samples() {
    let (f, run) = near_now(2 * S);
    f.store
        .lock()
        .unwrap()
        .apply(track(PARKED, run, f.base, &[0], None))
        .unwrap();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let mut out = f.deliver(&mut b, &reads).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    b.stored.as_mut().unwrap().pump();
    out.extend(stored_messages(&mut b).into_iter().map(|m| f.read(m)));
    let picture = f.base + 3_500 * MS;
    // The walker's samples up to 3.9 s are stored, and sent up to the picture.
    f.store_walker(run, 2_100 * MS, 3_900 * MS);
    let (more, _) = f
        .boxes_until(&mut b, 3_500 * MS, picture + 2_500 * MS)
        .await;
    out.extend(more);
    // The car's track ends: its skipped last sample at 3.2 s is stored with its end.
    let mut ended = track(PARKED, run, f.base, &[0, 3_200 * MS], Some(3_200 * MS));
    ended[1] = WriteOp::Samples {
        track: Uuid::from_u128(PARKED),
        samples: vec![sample(f.base + 3_200 * MS, PARKED as u16)],
    };
    f.store.lock().unwrap().apply(ended).unwrap();
    let stored = now();
    assert!(
        stored < picture + 2 * S,
        "the setup took too long for the test to mean anything"
    );
    let (more, came) = f
        .box_of_until(&mut b, 3_200 * MS, Some(PARKED), picture + 2_500 * MS)
        .await;
    out.extend(more);
    assert!(
        came - stored < S,
        "{} ms after the store had it",
        (came - stored) / MS
    );
    out.extend(f.settle(&mut b).await);
    assert_ordered_held(&out);
    let mut sent = measured(&out);
    sent.sort();
    let mut expected = vec![(0, PARKED), (2 * S, WALKER), (2_900 * MS, WALKER)];
    expected.extend(every(3 * S, 3_500 * MS).into_iter().map(|t| (t, WALKER)));
    expected.push((3_200 * MS, PARKED));
    expected.sort();
    assert_eq!(sent, expected);
    assert_eq!(ends(&out), vec![(3_300 * MS, PARKED)]);
}

/// The walker's last sample is stored at the picture's own time and the analysis stores nothing
/// more (the source stopped). A held picture near now gets that box at once, not when it is 3 s old.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_picture_near_now_gets_a_last_sample_at_its_own_time_with_no_more_analysis() {
    let (f, _) = near_now(3_500 * MS);
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let mut out = f.deliver(&mut b, &reads).await;
    let delivered = now();
    let picture = f.base + 3_500 * MS;
    let (more, came) = f
        .boxes_until(&mut b, 3_500 * MS, picture + 2_500 * MS)
        .await;
    out.extend(more);
    assert!(
        came - delivered < S,
        "{} ms after the picture went out",
        (came - delivered) / MS
    );
    out.extend(f.settle(&mut b).await);
    assert_ordered_held(&out);
    let mut expected = vec![(2_900 * MS, WALKER)];
    expected.extend(every(3 * S, 3_500 * MS).into_iter().map(|t| (t, WALKER)));
    assert_eq!(measured(&out), expected);
}

/// Reads of the fixture's store, counted.
fn counted_reads(f: &Fixture) -> (Option<stored::Reads>, Arc<std::sync::atomic::AtomicUsize>) {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (store, counted) = (f.store.clone(), count.clone());
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            store.lock().unwrap().reader()
        }),
    });
    (reads, count)
}

/// Far from now nothing reads more than before: a play at 1× reads one 10 s window at a time, read ahead, however
/// often the lane is polled; a seek that lands reads its seed and its window once, and its still picture then reads
/// nothing more; a pause reads nothing.
#[tokio::test(flavor = "multi_thread")]
async fn far_from_now_a_lane_reads_no_more_than_before() {
    let f = fixture();
    let (reads, count) = counted_reads(&f);
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "play", "at_us": 4 * S, "rate_quarters": 4}),
    )
    .await;
    // 4 s to 13.9 s: the first window [4, 14) and, once less than 5 s is left in it, [14, 24).
    let out = f.one_by_one(&mut b, &reads, 100).await;
    assert_ordered(&out);
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        b.stored.as_mut().unwrap().pump();
    }
    assert_eq!(count.load(Ordering::Relaxed), 2);
    b.archive.as_mut().unwrap().pause();
    paused(&mut b);
    assert!(
        f.settle(&mut b)
            .await
            .iter()
            .all(|w| matches!(w, W::Tracks(_, at, _) if *at <= 13_900 * MS))
    );
    assert_eq!(count.load(Ordering::Relaxed), 2);

    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 6_200 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 3;
    let _ = f.deliver(&mut b, &reads).await;
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        b.stored.as_mut().unwrap().pump();
    }
    assert_eq!(count.load(Ordering::Relaxed), 3);
}

/// A held picture near now with nothing stored around it looks at the store at most four times a second while the
/// picture is newer than the 3 s rule, then once more, and no more: at most about 14 reads for the held picture.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_picture_near_now_reads_at_most_four_times_a_second_until_it_settles() {
    let (f, _) = near_now(2 * S);
    let (reads, count) = counted_reads(&f);
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let _ = f.deliver(&mut b, &reads).await;
    let started = std::time::Instant::now();
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        b.stored.as_mut().unwrap().pump();
    }
    let seconds = started.elapsed().as_secs_f64();
    let early = count.load(Ordering::Relaxed) as f64;
    assert!(
        early <= 1.0 + 4.0 * seconds,
        "{early} reads in {seconds:.2} s"
    );
    // Past the 3 s rule (with a moment for the last read), and half a second more.
    let settled = f.base + 3_500 * MS + SETTLE + 300 * MS;
    while now() < settled {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        b.stored.as_mut().unwrap().pump();
    }
    let last = count.load(Ordering::Relaxed);
    for _ in 0..25 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        b.stored.as_mut().unwrap().pump();
    }
    assert_eq!(
        count.load(Ordering::Relaxed),
        last,
        "reads after it settled"
    );
    assert!(last <= 15, "{last} reads for one held picture");
    assert!(!b.stored.as_ref().unwrap().busy());
}

impl Fixture {
    /// Pump the lane's reads and take its records until the server's clock reaches `until` (from the base).
    async fn run_until(&self, b: &mut Binding, until: i64) -> Vec<W> {
        let mut out = vec![];
        while now() < self.base + until {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            b.stored.as_mut().unwrap().pump();
            out.extend(stored_messages(b).into_iter().map(|m| self.read(m)));
        }
        out
    }

    /// Store `track`'s last sample at `at` (from the base) with its end there, as the tracker does for a still track
    /// whose last measurement it skipped.
    fn end_with_last_sample(&self, run: RunId, track_id: u128, first: i64, at: i64) {
        let mut ops = track(track_id, run, self.base, &[first, at], Some(at));
        ops[1] = WriteOp::Samples {
            track: Uuid::from_u128(track_id),
            samples: vec![sample(self.base + at, track_id as u16)],
        };
        self.store.lock().unwrap().apply(ops).unwrap();
    }
}

/// A held picture reads its whole span (the seed at its key and every sample from the key to the
/// picture) at every refresh. A sample committed after its own time crossed the settle horizon, while the picture is
/// still newer than it, is found and sent by the final read at the latest.
#[tokio::test(flavor = "multi_thread")]
async fn review119_item1_a_sample_committed_after_it_crosses_the_horizon_is_sent_by_the_final_read()
{
    let (f, run) = near_now(3_900 * MS);
    f.store
        .lock()
        .unwrap()
        .apply(track(PARKED, run, f.base, &[0], None))
        .unwrap();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let mut out = f.deliver(&mut b, &reads).await;
    // The car's skipped last sample at 3.1 s, committed once 3.1 s is behind the horizon and the picture is not.
    out.extend(f.run_until(&mut b, 3_100 * MS + SETTLE + 100 * MS).await);
    assert!(
        now() < f.base + 3_500 * MS + SETTLE,
        "the setup took too long for the test to mean anything"
    );
    f.end_with_last_sample(run, PARKED, 0, 3_100 * MS);
    out.extend(f.run_until(&mut b, 3_500 * MS + SETTLE + 500 * MS).await);
    out.extend(f.settle(&mut b).await);
    assert_ordered_held(&out);
    assert!(
        measured(&out).contains(&(3_100 * MS, PARKED)),
        "{:?}",
        measured(&out)
    );
    let (reads, _, done) = b.stored.as_ref().unwrap().held_reads().unwrap();
    assert!(done && reads <= 15, "{reads} reads, done {done}");
    assert!(!b.stored.as_ref().unwrap().busy());
}

/// The boxes a client draws on a still picture at `p` from a lane's records, by track: its newest measured sample at or
/// before `p` that its operation 3 leaves (a client drops samples after a track's end), unless that end is 200 ms or
/// more before `p` (the box has faded out).
fn shown_at(out: &[W], p: i64) -> BTreeMap<u128, i64> {
    let ends: BTreeMap<u128, i64> = ends(out).into_iter().map(|(t, id)| (id, t)).collect();
    let mut shown = BTreeMap::new();
    for (t, id) in measured(out) {
        let end = ends.get(&id).copied();
        if t > p || end.is_some_and(|e| t > e || p >= e + 200 * MS) {
            continue;
        }
        let newest = shown.entry(id).or_insert(t);
        *newest = (*newest).max(t);
    }
    shown
}

/// A held picture on a key seeds an open track; then the track's end, before the key, is stored
/// (its last sample with it). A fresh seek to the key would not seed it, so the held lane withdraws it: the held
/// picture ends with exactly the boxes a fresh seek to the same key draws.
#[tokio::test(flavor = "multi_thread")]
async fn review119_item2_a_held_picture_ends_with_the_boxes_of_a_fresh_seek_to_its_key() {
    let (f, run) = near_now(3_900 * MS);
    f.store
        .lock()
        .unwrap()
        .apply(track(RUNNER, run, f.base, &[2_800 * MS], None))
        .unwrap();
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3 * S}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 1;
    let mut out = f.deliver(&mut b, &reads).await;
    out.extend(f.run_until(&mut b, now() - f.base + 400 * MS).await);
    assert!(
        measured(&out).contains(&(2_800 * MS, RUNNER)),
        "the open track is seeded: {:?}",
        measured(&out)
    );
    // Its end at 2.95 s, before the key, is stored with its last sample.
    f.end_with_last_sample(run, RUNNER, 2_800 * MS, 2_950 * MS);
    out.extend(f.run_until(&mut b, 3 * S + SETTLE + 500 * MS).await);
    out.extend(f.settle(&mut b).await);
    assert_ordered_held(&out);
    assert!(b.stored.as_ref().unwrap().held_reads().unwrap().2);

    // A fresh seek to the same key, with everything stored.
    let mut fresh = f.lane(0, 60 * S, true).await;
    f.command(
        &mut fresh,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3 * S}),
    )
    .await;
    fresh.archive.as_mut().unwrap().credit = 1;
    let mut again = f.deliver(&mut fresh, &reads).await;
    again.extend(f.settle(&mut fresh).await);
    let (held, sought) = (shown_at(&out, 3 * S), shown_at(&again, 3 * S));
    assert_eq!(held, sought, "held {out:?}\nsought {again:?}");
    assert!(!held.contains_key(&RUNNER));
    assert_eq!(held.get(&WALKER), Some(&(3 * S)));
}

/// A held picture's last read is one logical read, all its pages included. Over 2,048 samples in
/// the span take two pages a read; every sample up to the picture reaches it once, and when the last read is done the
/// lane reads no more.
#[tokio::test(flavor = "multi_thread")]
async fn review119_item4_a_paged_last_read_is_one_read() {
    let (f, run) = near_now(3_900 * MS);
    let busy: Vec<i64> = (3_000..=3_500).map(|ms| ms * MS).collect();
    for id in 10..15 {
        f.store
            .lock()
            .unwrap()
            .apply(track(id, run, f.base, &busy, None))
            .unwrap();
    }
    let reads = f.reads();
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let mut out = f.deliver(&mut b, &reads).await;
    out.extend(f.run_until(&mut b, 3_500 * MS + SETTLE + 500 * MS).await);
    out.extend(f.settle(&mut b).await);
    // 2,500 samples are past what the lane remembers as sent: some may come twice, which a client takes as one.
    assert_held_order(&out);
    let (logical, pages, done) = b.stored.as_ref().unwrap().held_reads().unwrap();
    assert!(done, "{logical} reads, {pages} pages");
    assert!(logical <= 15, "{logical} reads");
    assert_eq!(pages, 2 * logical, "{logical} reads, {pages} pages");
    let mut sent = measured(&out);
    sent.sort();
    sent.dedup();
    for id in 10..15 {
        assert_eq!(sent.iter().filter(|(_, k)| *k == id).count(), busy.len());
    }
    let before = pages;
    out.extend(f.run_until(&mut b, now() - f.base + 600 * MS).await);
    assert_eq!(b.stored.as_ref().unwrap().held_reads().unwrap().1, before);
    assert!(!b.stored.as_ref().unwrap().busy());
}

/// A held picture's read that fails is tried again after a second, at most twice; then the lane
/// stops reading for that picture.
#[tokio::test(flavor = "multi_thread")]
async fn review119_item4_a_failing_read_is_tried_twice_more_then_never() {
    let (f, _) = near_now(3_900 * MS);
    let failing = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (store, fail, count) = (f.store.clone(), failing.clone(), calls.clone());
    let reads = Some(stored::Reads {
        pool: crate::footage::Footage::named(2, 64, "test-tracks").unwrap(),
        reader: Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            if fail.load(Ordering::Relaxed) {
                return Err(sw_analysis_store::StoreError::BadChunk);
            }
            store.lock().unwrap().reader()
        }),
    });
    let mut b = f.lane(0, 60 * S, true).await;
    f.command(
        &mut b,
        &reads,
        0,
        serde_json::json!({"op": "seek", "at_us": 3_500 * MS}),
    )
    .await;
    b.archive.as_mut().unwrap().credit = 6;
    let _ = f.deliver(&mut b, &reads).await;
    // Just before the picture settles, every read fails.
    let _ = f.run_until(&mut b, 3_500 * MS + SETTLE - 300 * MS).await;
    failing.store(true, Ordering::Relaxed);
    let from = calls.load(Ordering::Relaxed);
    let _ = f.run_until(&mut b, 3_500 * MS + SETTLE + 2_600 * MS).await;
    let failed = calls.load(Ordering::Relaxed) - from;
    assert!((1..=3).contains(&failed), "{failed} failed reads");
    assert!(b.stored.as_ref().unwrap().held_reads().unwrap().2);
    let _ = f.run_until(&mut b, now() - f.base + 1_200 * MS).await;
    assert_eq!(
        calls.load(Ordering::Relaxed) - from,
        failed,
        "reads after it gave up"
    );
    assert!(!b.stored.as_ref().unwrap().busy());
}
