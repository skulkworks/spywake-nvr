//! Live lanes with tracks, against a fake analysis: a real `TrackBus` the test publishes to, and a `LiveTracks` that
//! names it. Each test reads what the socket would write, in order, by polling the lanes as the session does.
use super::live_tests::{allocations, avc, publish};
use super::*;
use crate::live_tracks::{AnalysedCamera, LiveTracks};
use futures_util::FutureExt;
use std::sync::Mutex;
use sw_geom::{PERSON, Rect};
use sw_media::StreamKind;
use sw_track::report::Op;
use sw_track_bus::TrackBus;
use sw_wire::{LaneOptions, Payload, Record, TrackOp};
use uuid::Uuid;

/// The test camera's API id; its archive name (the name its streams are recorded and published under) is `gate`, as
/// for a camera migrated from before the API.
const CAMERA: &str = "11111111-0000-4000-8000-000000000001";

/// The analysis of camera `CAMERA` as the test sets it; any other camera is not analysed.
struct Fake(Mutex<Option<AnalysedCamera>>);
impl Fake {
    fn new(found: Option<AnalysedCamera>) -> Self {
        Self(Mutex::new(found))
    }
    fn set(&self, found: Option<AnalysedCamera>) {
        *self.0.lock().unwrap() = found;
    }
}
impl LiveTracks for Fake {
    fn camera(&self, camera: &str) -> Option<AnalysedCamera> {
        if camera != CAMERA {
            return None;
        }
        self.0.lock().unwrap().clone()
    }
}

fn analysed(bus: &TrackBus, analysed: StreamKind, same_view: bool) -> AnalysedCamera {
    AnalysedCamera {
        bus: bus.clone(),
        analysed,
        same_view,
        delay_p95_us: Some(240_000),
    }
}

/// One live lane numbered `id` on the camera's `stream`, joined now.
fn lane(
    id: u16,
    bus: &sw_ingest::PacketBus,
    stream: StreamKind,
    tracks: bool,
    lookup: &Fake,
) -> (u16, Binding) {
    let profile = match stream {
        StreamKind::Main => "main",
        StreamKind::Sub => "sub",
    };
    let spec: Lane = serde_json::from_value(serde_json::json!({
        "lane": id, "camera_id": CAMERA, "stream": profile,
        "source": {"kind": "live"}, "codecs": ["avc"], "tracks": tracks
    }))
    .unwrap();
    let key = StreamKey::new("gate", stream).unwrap();
    let tracks = lane_tracks(&spec, &key, Some(lookup));
    let binding = Binding {
        spec,
        key,
        live: Some(live::Live::new(Some(bus.clone()), PREFIX_BUDGET)),
        archive: None,
        tracks,
        stored: None,
        sound: None,
        ending: None,
        epoch: 0,
        closed: false,
        generation: 0,
    };
    (id, binding)
}

/// A record as the tests compare it.
#[derive(Debug, PartialEq)]
enum W {
    /// Lane, epoch, detector period, delay.
    Timing(u16, u32, u32, u32),
    /// Lane, epoch, sequence, reset.
    Picture(u16, u32, u64, bool),
    /// Lane, epoch, sample time, then each entry's track number and `m` measured or `e` end.
    Tracks(u16, u32, i64, Vec<(u128, char)>),
}

fn read(bytes: axum::body::Bytes) -> W {
    let options = LaneOptions {
        avc: true,
        tracks: true,
        ..Default::default()
    };
    let record = Record::decode_for(bytes, options).unwrap();
    match record.payload {
        Payload::Timing {
            detector_period_us,
            analysis_delay_us,
        } => W::Timing(
            record.lane,
            record.epoch,
            detector_period_us,
            analysis_delay_us,
        ),
        Payload::Sound(_) => panic!("no lane here asked for sound"),
        Payload::Picture(p) => W::Picture(record.lane, record.epoch, p.sequence, p.reset),
        Payload::Tracks { sample_us, entries } => W::Tracks(
            record.lane,
            record.epoch,
            sample_us,
            entries
                .into_iter()
                .map(|t| {
                    let kind = match t.op {
                        TrackOp::Measured(_) => 'm',
                        TrackOp::End => 'e',
                        _ => panic!("a v1 server sends only operations 1 and 3"),
                    };
                    (u128::from_be_bytes(t.id), kind)
                })
                .collect(),
        ),
    }
}

/// What the socket would write for the next ready item, decoded, as the session does it (the live analysis read for
/// a key); `None` when nothing is ready.
fn step(lanes: &mut Bindings, lookup: &Fake, turn: &mut Turn) -> Option<Vec<W>> {
    let ready = next_ready(lanes, *turn).now_or_never()?;
    turn.note(&ready);
    Some(match ready {
        Ready::Sound(..) => panic!("no lane here asked for sound"),
        Ready::Live(
            id,
            live::Output::Picture {
                unit,
                reset,
                still,
                edge,
            },
        ) => {
            let lookup: Option<&dyn LiveTracks> = unit.key.then_some(lookup);
            let b = lanes.get_mut(&id).unwrap();
            let messages = messages(b, id, unit, reset, still, edge, lookup)
                .unwrap()
                .unwrap();
            messages.into_iter().map(read).collect()
        }
        Ready::Tracks(id, batch) => track_messages(&lanes[&id], &batch)
            .into_iter()
            .map(read)
            .collect(),
        Ready::Live(_, live::Output::Detached)
        | Ready::Woken
        | Ready::Stored(_)
        | Ready::Ended(_) => {
            panic!("unexpected")
        }
    })
}

/// Everything the socket would write now, in order, until no lane has anything ready.
fn drain(lanes: &mut Bindings, lookup: &Fake) -> Vec<W> {
    let mut out = Vec::new();
    let mut turn = Turn::default();
    while let Some(written) = step(lanes, lookup, &mut turn) {
        out.extend(written);
    }
    out
}

fn measured(id: u128, x: f32) -> Op {
    Op::Measured {
        id: Uuid::from_u128(id),
        class: PERSON,
        rect: Rect::new(x, 0.4, 0.05, 0.2).unwrap(),
        confidence: 0.8,
    }
}
fn end(id: u128) -> Op {
    Op::End {
        id: Uuid::from_u128(id),
    }
}
fn bindings(lanes: impl IntoIterator<Item = (u16, Binding)>) -> Bindings {
    lanes.into_iter().collect()
}
fn tracks_of(out: &[W]) -> Vec<&W> {
    out.iter().filter(|w| matches!(w, W::Tracks(..))).collect()
}
/// Track times on the wire never go back within a lane and epoch.
fn assert_ordered(out: &[W]) {
    let mut last: BTreeMap<(u16, u32), i64> = BTreeMap::new();
    for w in out {
        if let W::Tracks(lane, epoch, at, _) = w {
            let previous = last.insert((*lane, *epoch), *at);
            assert!(
                previous.is_none_or(|p| p <= *at),
                "track time went back on lane {lane} epoch {epoch}: {out:?}"
            );
        }
    }
}
const T: i64 = 100_000;

/// A lane joining an analysed camera: Timing with the period and delay, the reset key, then the seed (each active
/// track's last two samples, oldest first). After that, a batch ready together with pictures takes its turn between
/// two pictures, so a picture waits behind at most one track record. Batches go out in the lane's epoch, in the bus's
/// order.
#[test]
fn tracks_follow_the_reset_key_and_take_turns_with_ready_pictures() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    tracks.publish(T, vec![measured(1, 0.2), measured(2, 0.5)]);
    tracks.publish(2 * T, vec![measured(1, 0.3), measured(2, 0.5)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Timing(1, 1, 100_000, 240_000),
            W::Picture(1, 1, 0, true),
            W::Tracks(1, 1, T, vec![(1, 'm'), (2, 'm')]),
            W::Tracks(1, 1, 2 * T, vec![(1, 'm'), (2, 'm')]),
        ]
    );
    // A batch and three pictures ready together: a picture, then the batch, then the other pictures.
    tracks.publish(3 * T, vec![measured(1, 0.4), end(2)]);
    for n in 1..4 {
        publish(&video, &avc, n, false);
    }
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Picture(1, 1, 1, false),
            W::Tracks(1, 1, 3 * T, vec![(1, 'm'), (2, 'e')]),
            W::Picture(1, 1, 2, false),
            W::Picture(1, 1, 3, false),
        ]
    );
    tracks.publish(4 * T, vec![measured(1, 0.5)]);
    publish(&video, &avc, 4, false);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Picture(1, 1, 4, false),
            W::Tracks(1, 1, 4 * T, vec![(1, 'm')]),
        ]
    );
}

/// No Tracks records and zero Timing for a lane that did not ask, beside one that did; and none for a camera that is
/// not analysed, whose lane holds no subscription.
#[test]
fn nothing_for_a_lane_that_did_not_ask_or_a_camera_not_analysed() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([
        lane(1, &video, StreamKind::Main, false, &fake),
        lane(2, &video, StreamKind::Main, true, &fake),
    ]);
    assert!(lanes[&1].tracks.is_none());
    tracks.publish(T, vec![measured(1, 0.2)]);
    let out = drain(&mut lanes, &fake);
    assert_eq!(
        out,
        vec![
            W::Timing(1, 1, 0, 0),
            W::Picture(1, 1, 0, true),
            W::Timing(2, 1, 100_000, 240_000),
            W::Picture(2, 1, 0, true),
            W::Tracks(2, 1, 0, vec![(1, 'm')]),
            W::Tracks(2, 1, T, vec![(1, 'm')]),
        ]
    );

    let not_analysed = Fake::new(None);
    let mut lanes = bindings([lane(3, &video, StreamKind::Main, true, &not_analysed)]);
    tracks.publish(2 * T, vec![measured(1, 0.3)]);
    publish(&video, &avc, 1, false);
    assert_eq!(
        drain(&mut lanes, &not_analysed),
        vec![
            W::Timing(3, 1, 0, 0),
            W::Picture(3, 1, 0, true),
            W::Picture(3, 1, 1, false),
        ]
    );
}

/// `overlay_view: separate`: the other stream's lane gets no boxes and zero Timing, and the camera's health must say
/// `overlays_unaligned` for it. With `same`, the other stream gets the same records at the same sample times.
#[test]
fn the_other_stream_gets_boxes_only_when_both_show_the_same_view() {
    let main = sw_ingest::PacketBus::new(0);
    let sub = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    publish(&main, &avc, 0, true);
    publish(&sub, &avc, 0, true);

    let separate = Fake::new(Some(analysed(&tracks, StreamKind::Sub, false)));
    let camera = separate.camera(CAMERA).unwrap();
    assert!(camera.overlays_unaligned(StreamKind::Main));
    assert!(!camera.overlays_unaligned(StreamKind::Sub));
    let mut lanes = bindings([
        lane(1, &main, StreamKind::Main, true, &separate),
        lane(2, &sub, StreamKind::Sub, true, &separate),
    ]);
    tracks.publish(T, vec![measured(1, 0.2)]);
    assert_eq!(
        drain(&mut lanes, &separate),
        vec![
            W::Timing(1, 1, 0, 0),
            W::Picture(1, 1, 0, true),
            W::Timing(2, 1, 100_000, 240_000),
            W::Picture(2, 1, 0, true),
            W::Tracks(2, 1, 0, vec![(1, 'm')]),
            W::Tracks(2, 1, T, vec![(1, 'm')]),
        ]
    );

    let same = Fake::new(Some(analysed(&tracks, StreamKind::Sub, true)));
    assert!(
        !same
            .camera(CAMERA)
            .unwrap()
            .overlays_unaligned(StreamKind::Main)
    );
    let mut lanes = bindings([
        lane(3, &main, StreamKind::Main, true, &same),
        lane(4, &sub, StreamKind::Sub, true, &same),
    ]);
    tracks.publish(2 * T, vec![measured(1, 0.3)]);
    let out = drain(&mut lanes, &same);
    let on = |id: u16| {
        out.iter()
            .filter_map(|w| match w {
                W::Tracks(lane, _, at, entries) if *lane == id => Some((*at, entries.clone())),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(on(3), on(4));
    assert_eq!(on(3).len(), 2, "{out:?}");
    assert!(out.contains(&W::Timing(3, 1, 100_000, 240_000)));
}

/// A lane epoch change of the lane's own (its video queue overflowed) seeds again after the reset key, from the bus
/// as it is then, and passes on only what follows that seed.
#[test]
fn an_overflow_reset_seeds_again_from_the_bus_as_it_is_then() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(TrackBus::CAPACITY);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    tracks.publish(0, vec![measured(1, 0.1)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    // The viewer reads nothing while far more pictures arrive than its queue holds; tracks carry on.
    for n in 1..400u64 {
        publish(&video, &avc, n, n % 10 == 0);
        let at = i64::try_from(n).unwrap() * T;
        let ops = match n {
            50 => vec![measured(1, 0.2), measured(2, 0.6)],
            60 => vec![end(1), measured(2, 0.6)],
            n if n > 60 => vec![measured(2, 0.6), measured(3, 0.7)],
            _ => vec![measured(1, 0.2)],
        };
        tracks.publish(at, ops);
    }
    let out = drain(&mut lanes, &fake);
    let reset = out
        .iter()
        .position(|w| matches!(w, W::Picture(1, 2, _, true)))
        .expect("a reset key in a fresh epoch");
    assert_eq!(out[reset - 1], W::Timing(1, 2, 100_000, 240_000));
    // Whatever went out in the old epoch first, the new epoch opens with the seed: tracks 2 and 3, each with its
    // last two samples, the oldest time first.
    assert_eq!(
        out[reset + 1..reset + 3],
        [
            W::Tracks(1, 2, 398 * T, vec![(2, 'm'), (3, 'm')]),
            W::Tracks(1, 2, 399 * T, vec![(2, 'm'), (3, 'm')]),
        ]
    );
    assert!(
        out[reset + 3..]
            .iter()
            .all(|w| matches!(w, W::Picture(1, 2, _, false))),
        "nothing from before the seed follows it: {out:?}"
    );
    assert_ordered(&out);
    tracks.publish(400 * T, vec![end(2), end(3)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Tracks(1, 2, 400 * T, vec![(2, 'e'), (3, 'e')])]
    );
}

/// A bus epoch move: the batch ending the old epoch's tracks goes out in the current lane epoch (operation 3 for
/// every open track); pictures carry on in that epoch, the new epoch's batches are held back, and the next key opens
/// a fresh lane epoch whose seed and batches hold only the new bus epoch's tracks. A batch of an older bus epoch that
/// arrives after the seed is dropped.
#[test]
fn a_bus_epoch_move_ends_the_open_tracks_then_seeds_a_fresh_lane_epoch() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(10 * T, vec![measured(1, 0.1), measured(2, 0.2)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    tracks.publish(11 * T, vec![measured(1, 0.1), measured(2, 0.2)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Timing(1, 1, 100_000, 240_000),
            W::Picture(1, 1, 0, true),
            W::Tracks(1, 1, 10 * T, vec![(1, 'm'), (2, 'm')]),
            W::Tracks(1, 1, 11 * T, vec![(1, 'm'), (2, 'm')]),
        ]
    );
    // Time goes back: bus epoch 0 ends tracks 1 and 2 at its last time, and bus epoch 1 starts with track 8.
    tracks.publish(T, vec![measured(8, 0.5)]);
    tracks.publish(2 * T, vec![measured(8, 0.5)]);
    publish(&video, &avc, 1, false);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Picture(1, 1, 1, false),
            W::Tracks(1, 1, 11 * T, vec![(1, 'e'), (2, 'e')]),
        ],
        "operation 3 for every open track, in the current lane epoch; pictures go on"
    );
    assert_eq!(
        lanes[&1].tracks.as_ref().unwrap().phase(),
        tracks::Phase::Waiting
    );
    // Before the lane's next key, time goes back again: bus epoch 1 ends track 8, and epoch 2 starts with track 9.
    // The lane reads none of it before the key.
    tracks.publish(T / 2, vec![measured(9, 0.7)]);
    publish(&video, &avc, 2, false);
    publish(&video, &avc, 3, true);
    let out = drain(&mut lanes, &fake);
    assert_eq!(
        out,
        vec![
            W::Picture(1, 1, 2, false),
            W::Timing(1, 2, 100_000, 240_000),
            W::Picture(1, 2, 3, true),
            W::Tracks(1, 2, T / 2, vec![(9, 'm')]),
        ],
        "the seed holds only bus epoch 2's track; bus epoch 1's batches, late or ending, are dropped"
    );
    tracks.publish(T, vec![measured(9, 0.7)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Tracks(1, 2, T, vec![(9, 'm')])]
    );
}

/// A lane that falls behind its bus (`Lagged`) treats it as a missed dependency: it sends no more batches, its
/// pictures carry on, and its next key opens a fresh epoch with Timing and the seed.
#[test]
fn a_lagged_lane_resumes_at_its_next_key_with_a_fresh_epoch_and_seed() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(4);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 2);
    for n in 1..=20 {
        tracks.publish(n * T, vec![measured(1, 0.1)]);
    }
    publish(&video, &avc, 1, false);
    assert_eq!(drain(&mut lanes, &fake), vec![W::Picture(1, 1, 1, false)]);
    publish(&video, &avc, 2, true);
    tracks.publish(21 * T, vec![measured(1, 0.1)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Timing(1, 2, 100_000, 240_000),
            W::Picture(1, 2, 2, true),
            W::Tracks(1, 2, 20 * T, vec![(1, 'm')]),
            W::Tracks(1, 2, 21 * T, vec![(1, 'm')]),
        ]
    );
}

/// Analysis that starts after a lane opened (or a camera given a new bus) is taken at the lane's next look, and its
/// next key opens a fresh epoch with the period, delay and seed; analysis that stops gives a fresh epoch with zero
/// Timing at the next key.
#[test]
fn analysis_that_starts_or_stops_under_an_open_lane_opens_a_fresh_epoch_at_the_next_key() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(None);
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Timing(1, 1, 0, 0), W::Picture(1, 1, 0, true)]
    );
    fake.set(Some(analysed(&tracks, StreamKind::Main, false)));
    lanes
        .get_mut(&1)
        .unwrap()
        .tracks
        .as_mut()
        .unwrap()
        .refresh_from(Some(&fake));
    tracks.publish(T, vec![measured(1, 0.1)]);
    publish(&video, &avc, 1, false);
    publish(&video, &avc, 2, true);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Picture(1, 1, 1, false),
            W::Timing(1, 2, 100_000, 240_000),
            W::Picture(1, 2, 2, true),
            W::Tracks(1, 2, T, vec![(1, 'm')]),
        ]
    );
    fake.set(None);
    lanes
        .get_mut(&1)
        .unwrap()
        .tracks
        .as_mut()
        .unwrap()
        .refresh_from(Some(&fake));
    tracks.publish(2 * T, vec![measured(1, 0.1)]);
    publish(&video, &avc, 3, true);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Timing(1, 3, 0, 0), W::Picture(1, 3, 3, true)]
    );
}

/// Per-lane memory under a fast bus and a slow lane. The bound: a lane keeps no queue of track batches. What it can
/// still read is the bus's broadcast ring, one per camera and shared by all its lanes, at most the bus's capacity
/// (`TrackBus::CAPACITY`, 128 batches) however far behind the lane is; the lane reads it one batch at a time and,
/// once lagged, drops what it reads without building anything, until its next key re-seeds it from at most two
/// samples per active track.
#[test]
fn a_slow_lane_on_a_fast_bus_holds_nothing_and_reads_at_most_the_ring() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(TrackBus::CAPACITY);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 2);
    // A hundred thousand batches, ten tracks each, while the lane reads nothing.
    for n in 1..=100_000 {
        tracks.publish(n * T, (0..10).map(|id| measured(id, 0.1)).collect());
    }
    let mut read = 0;
    let before = allocations();
    std::future::poll_fn(|cx| {
        let t = lanes.get_mut(&1).unwrap().tracks.as_mut().unwrap();
        while t.poll_next(cx).is_ready() {
            read += 1;
        }
        std::task::Poll::Ready(())
    })
    .now_or_never()
    .unwrap();
    let made = allocations() - before;
    assert_eq!(read, 0, "a lagged lane passes nothing on");
    assert_eq!(made, 0, "reading the ring allocated {made} times");
    assert_eq!(
        lanes[&1].tracks.as_ref().unwrap().phase(),
        tracks::Phase::Waiting
    );
    // The next key re-seeds from the bus as it is: ten tracks, two samples each, in two records.
    publish(&video, &avc, 1, true);
    let out = drain(&mut lanes, &fake);
    assert_eq!(out.len(), 4, "{out:?}");
    assert_eq!(
        out[2],
        W::Tracks(1, 2, 99_999 * T, (0..10).map(|id| (id, 'm')).collect())
    );
}

/// A batch of more than 256 operations is split into consecutive records at the same time, and the seed of more than
/// 256 samples at one time likewise; every box passes `sw-wire`'s checks, a degenerate one included.
#[test]
fn large_batches_split_at_256_and_every_box_passes_the_wire_checks() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    let many = |x: f32| (0..300).map(|id| measured(id, x)).collect::<Vec<_>>();
    tracks.publish(0, many(0.1));
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    let mut out = drain(&mut lanes, &fake);
    // A box at the very edge, one smaller than a wire step and a confidence above one all quantise to valid samples.
    let mut ops = many(0.2);
    ops.push(Op::Measured {
        id: Uuid::from_u128(999),
        class: PERSON,
        rect: Rect::new(0.999_999, 0.999_999, 0.000_001, 0.000_001).unwrap(),
        confidence: 1.5,
    });
    tracks.publish(T, ops);
    out.extend(drain(&mut lanes, &fake));
    let sizes: Vec<(i64, usize)> = tracks_of(&out)
        .into_iter()
        .map(|w| match w {
            W::Tracks(_, _, at, entries) => (*at, entries.len()),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(sizes, vec![(0, 256), (0, 44), (T, 256), (T, 45)]);
}

/// A lane that joins on a retained still key sends no seed with it (the still is old and the next natural key resets
/// anyway): the seed comes with that key, in its fresh epoch.
#[test]
fn a_still_join_seeds_at_the_natural_reset_key() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    for n in 0..3 {
        publish(&video, &avc, n, n == 0);
    }
    video.reset();
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Timing(1, 1, 100_000, 240_000), W::Picture(1, 1, 0, true)]
    );
    tracks.publish(T, vec![measured(1, 0.1)]);
    publish(&video, &avc, 3, false);
    publish(&video, &avc, 4, true);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Timing(1, 2, 100_000, 240_000),
            W::Picture(1, 2, 4, true),
            W::Tracks(1, 2, 0, vec![(1, 'm')]),
            W::Tracks(1, 2, T, vec![(1, 'm')]),
        ]
    );
}

/// Ten live lanes that always have a picture ready, with track batches waiting: track records still go out on every
/// lane, and no lane falls behind its bus.
#[test]
fn a_socket_busy_with_pictures_still_sends_every_lane_its_tracks() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(TrackBus::CAPACITY);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings((1..=10).map(|id| lane(id, &video, StreamKind::Main, true, &fake)));
    drain(&mut lanes, &fake);
    let mut sent: BTreeMap<u16, usize> = BTreeMap::new();
    let mut turn = Turn::default();
    // Each round brings every lane one picture and one batch, and the socket writes ten items: pictures are ready at
    // every turn.
    for n in 1..=40u64 {
        publish(&video, &avc, n, false);
        tracks.publish(i64::try_from(n).unwrap() * T, vec![measured(1, 0.1)]);
        for _ in 0..10 {
            for w in step(&mut lanes, &fake, &mut turn).unwrap() {
                if let W::Tracks(lane, ..) = w {
                    *sent.entry(lane).or_default() += 1;
                }
            }
        }
    }
    assert!(
        (1..=10).all(|id| sent.get(&id).is_some_and(|n| *n > 0)),
        "track records per lane: {sent:?}"
    );
    assert!(lanes.values().all(|b| matches!(
        b.tracks.as_ref().unwrap().phase(),
        tracks::Phase::Live { .. }
    )));
}

/// Two lanes with batches waiting and no picture take turns, so neither waits for the other's backlog.
#[test]
fn lanes_take_turns_with_their_track_batches() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings((1..=2).map(|id| lane(id, &video, StreamKind::Main, true, &fake)));
    drain(&mut lanes, &fake);
    for n in 1..=3 {
        tracks.publish(n * T, vec![measured(1, 0.1)]);
    }
    let order: Vec<u16> = drain(&mut lanes, &fake)
        .into_iter()
        .map(|w| match w {
            W::Tracks(lane, ..) => lane,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(order, vec![1, 2, 1, 2, 1, 2]);
}

/// Lanes look their camera up by its API id (`Lane::camera_id`), the id the analysis runtime and store key cameras by,
/// not by the archive name its streams are published under, which differs for a camera migrated from before the API.
#[test]
fn a_lane_looks_its_camera_up_by_its_api_id_not_its_archive_name() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(lanes[&1].key.camera(), "gate");
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Timing(1, 1, 100_000, 240_000),
            W::Picture(1, 1, 0, true),
            W::Tracks(1, 1, 0, vec![(1, 'm')]),
        ]
    );
}

/// The lane's once-a-second look at its camera's analysis (`Session::reattach`); it writes nothing.
fn look(lanes: &mut Bindings, lookup: &Fake) -> Vec<W> {
    for t in lanes.values_mut().filter_map(|b| b.tracks.as_mut()) {
        t.refresh_from(Some(lookup));
    }
    Vec::new()
}

/// A camera given a new bus (its analysed stream changed): the lane leaves the old bus at its next look, its next key
/// opens a fresh epoch seeded from the new bus only, and the old bus's later batches never reach it.
#[test]
fn a_replaced_bus_is_seeded_from_at_the_next_key_and_the_old_one_is_left() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let first = TrackBus::new(16);
    first.publish(0, vec![measured(1, 0.1)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&first, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    let second = TrackBus::new(16);
    second.publish(5 * T, vec![measured(7, 0.7)]);
    fake.set(Some(analysed(&second, StreamKind::Main, false)));
    let mut out = look(&mut lanes, &fake);
    first.publish(T, vec![measured(1, 0.2)]);
    publish(&video, &avc, 1, false);
    publish(&video, &avc, 2, true);
    out.extend(drain(&mut lanes, &fake));
    second.publish(6 * T, vec![measured(7, 0.7)]);
    first.publish(2 * T, vec![measured(1, 0.3)]);
    out.extend(drain(&mut lanes, &fake));
    assert_eq!(
        out,
        vec![
            W::Picture(1, 1, 1, false),
            W::Timing(1, 2, 100_000, 240_000),
            W::Picture(1, 2, 2, true),
            W::Tracks(1, 2, 5 * T, vec![(7, 'm')]),
            W::Tracks(1, 2, 6 * T, vec![(7, 'm')]),
        ]
    );
}

/// A source restart in the middle of the stream (`SourceReset`): the lane's next key opens a fresh epoch with Timing
/// and a seed of the bus as it is then, and the batches after the seed follow in that epoch.
#[test]
fn a_source_reset_mid_stream_seeds_again_at_the_next_key() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    tracks.publish(0, vec![measured(1, 0.1)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    tracks.publish(T, vec![measured(1, 0.2)]);
    publish(&video, &avc, 1, false);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![
            W::Picture(1, 1, 1, false),
            W::Tracks(1, 1, T, vec![(1, 'm')])
        ]
    );
    video.reset();
    tracks.publish(2 * T, vec![measured(1, 0.3)]);
    publish(&video, &avc, 2, false);
    publish(&video, &avc, 3, true);
    let out = drain(&mut lanes, &fake);
    let reset = out
        .iter()
        .position(|w| *w == W::Picture(1, 2, 3, true))
        .unwrap_or_else(|| panic!("no reset key in a fresh epoch: {out:?}"));
    assert_eq!(out[reset - 1], W::Timing(1, 2, 100_000, 240_000));
    assert_eq!(
        out[reset + 1..],
        [
            W::Tracks(1, 2, T, vec![(1, 'm')]),
            W::Tracks(1, 2, 2 * T, vec![(1, 'm')]),
        ]
    );
    assert!(
        !out.contains(&W::Picture(1, 1, 2, false)),
        "the delta after the restart is not sent"
    );
    tracks.publish(3 * T, vec![measured(1, 0.4)]);
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Tracks(1, 2, 3 * T, vec![(1, 'm')])]
    );
}

/// `tracks: true` is accepted on live and recorded lanes; a recorded lane that names an analysis run is refused
/// with unsupported_feature, since choosing a run (`analysis.runs`) is not offered: recorded lanes draw the live runs.
#[test]
fn tracks_are_accepted_on_live_and_recorded_lanes_and_a_chosen_run_is_refused() {
    let set = |source: serde_json::Value| -> Subscriptions {
        serde_json::from_value(serde_json::json!({"request": 1, "lanes": [{
            "lane": 1, "camera_id": CAMERA, "stream": "main", "source": source,
            "codecs": ["avc"], "tracks": true
        }]}))
        .unwrap()
    };
    let connection = |purpose: MediaPurpose| MediaConnection {
        connection: None,
        instance: serde_json::from_value(serde_json::json!(CAMERA)).unwrap(),
        purpose,
    };
    assert!(
        allowed(
            &connection(MediaPurpose::Live),
            &set(serde_json::json!({"kind": "live"})),
            false
        )
        .is_ok()
    );
    let recorded = serde_json::json!({"kind": "recorded", "range": {"start_us": 1_000_000, "end_us": 61_000_000}});
    assert!(
        allowed(
            &connection(MediaPurpose::Archive),
            &set(recorded.clone()),
            false
        )
        .is_ok()
    );
    let chosen = serde_json::json!({"kind": "recorded", "range": {"start_us": 1_000_000, "end_us": 61_000_000},
        "analysis_run_id": "33333333-0000-4000-8000-000000000003"});
    assert!(matches!(
        allowed(&connection(MediaPurpose::Archive), &set(chosen), true),
        Err(Error::Rule("unsupported_feature"))
    ));
    // Operation 6 only while analysis.still is listed.
    let mut still = set(recorded);
    still.lanes[0].still = true;
    let archive = connection(MediaPurpose::Archive);
    assert!(allowed(&archive, &still, true).is_ok());
    assert!(matches!(
        allowed(&archive, &still, false),
        Err(Error::Rule("unsupported_feature"))
    ));
}

/// A camera removed from the runtime: it ends its open tracks on its bus and closes the bus, and the lane looks
/// before it read them. Operation 3 still reaches the lane for every open track, in the current lane epoch; then no
/// more tracks and zero Timing at the next key, and a new bus is seeded from at the key after it appears.
#[test]
fn a_closed_bus_still_delivers_its_final_ends_then_a_new_bus_is_seeded_from() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1), measured(2, 0.2)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    tracks.publish(T, vec![end(1), end(2)]);
    tracks.close();
    fake.set(None);
    let mut out = look(&mut lanes, &fake);
    out.extend(drain(&mut lanes, &fake));
    publish(&video, &avc, 1, true);
    out.extend(drain(&mut lanes, &fake));
    assert_eq!(
        out,
        vec![
            W::Tracks(1, 1, T, vec![(1, 'e'), (2, 'e')]),
            W::Timing(1, 2, 0, 0),
            W::Picture(1, 2, 1, true),
        ]
    );
    let replacement = TrackBus::new(16);
    replacement.publish(2 * T, vec![measured(5, 0.5)]);
    fake.set(Some(analysed(&replacement, StreamKind::Main, false)));
    let mut out = look(&mut lanes, &fake);
    publish(&video, &avc, 2, true);
    out.extend(drain(&mut lanes, &fake));
    assert_eq!(
        out,
        vec![
            W::Timing(1, 3, 100_000, 240_000),
            W::Picture(1, 3, 2, true),
            W::Tracks(1, 3, 2 * T, vec![(5, 'm')]),
        ]
    );
}

/// A camera removed and added again (a new bus at once): the lane still sends the closed bus's final ends in the
/// current lane epoch, then its next key opens a fresh epoch seeded from the new bus.
#[test]
fn a_closed_and_replaced_bus_sends_its_ends_before_the_new_bus_is_seeded_from() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let first = TrackBus::new(16);
    first.publish(0, vec![measured(1, 0.1)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&first, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    first.publish(T, vec![end(1)]);
    first.close();
    let second = TrackBus::new(16);
    second.publish(5 * T, vec![measured(7, 0.7)]);
    fake.set(Some(analysed(&second, StreamKind::Main, false)));
    let mut out = look(&mut lanes, &fake);
    out.extend(drain(&mut lanes, &fake));
    publish(&video, &avc, 1, true);
    out.extend(drain(&mut lanes, &fake));
    assert_eq!(
        out,
        vec![
            W::Tracks(1, 1, T, vec![(1, 'e')]),
            W::Timing(1, 2, 100_000, 240_000),
            W::Picture(1, 2, 1, true),
            W::Tracks(1, 2, 5 * T, vec![(7, 'm')]),
        ]
    );
}

/// A lookup that still answers with the closed bus for a while (the removal not seen yet) is the same as no
/// analysis: one reset with zero Timing, and later keys are not made resets again and again.
#[test]
fn a_closed_bus_the_lookup_still_answers_resets_the_lane_once_with_zero_timing() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    tracks.publish(T, vec![end(1)]);
    tracks.close();
    let mut out = look(&mut lanes, &fake);
    out.extend(drain(&mut lanes, &fake));
    for n in 1..=3 {
        publish(&video, &avc, n, true);
        out.extend(look(&mut lanes, &fake));
        out.extend(drain(&mut lanes, &fake));
    }
    assert_eq!(
        out,
        vec![
            W::Tracks(1, 1, T, vec![(1, 'e')]),
            W::Timing(1, 2, 0, 0),
            W::Picture(1, 2, 1, true),
            W::Picture(1, 2, 2, false),
            W::Picture(1, 2, 3, false),
        ]
    );
}

/// A source restart while the lane still holds a closed bus's unread ends: the reset clears the client's overlays,
/// so the lane lets the closed bus go there, with zero Timing and no tracks in the new epoch.
#[test]
fn a_reset_lets_a_closed_bus_go_with_zero_timing() {
    let video = sw_ingest::PacketBus::new(0);
    let avc = avc();
    let tracks = TrackBus::new(16);
    tracks.publish(0, vec![measured(1, 0.1)]);
    publish(&video, &avc, 0, true);
    let fake = Fake::new(Some(analysed(&tracks, StreamKind::Main, false)));
    let mut lanes = bindings([lane(1, &video, StreamKind::Main, true, &fake)]);
    assert_eq!(drain(&mut lanes, &fake).len(), 3);
    tracks.publish(T, vec![end(1)]);
    tracks.close();
    video.reset();
    publish(&video, &avc, 1, true);
    // A fresh turn serves the ready picture first, so the reset comes before the lane reads the ends.
    assert_eq!(
        drain(&mut lanes, &fake),
        vec![W::Timing(1, 2, 0, 0), W::Picture(1, 2, 1, true)]
    );
    publish(&video, &avc, 2, true);
    assert_eq!(drain(&mut lanes, &fake), vec![W::Picture(1, 2, 2, false)]);
}
