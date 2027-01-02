//! Recorded sound on a recorded lane: what goes out, where among the pictures, and when nothing does.
use super::*;
use serde_json::json;
use sw_media::{SoundCodec, SoundFormat, SoundUnit};

const BLOCK: i64 = 50 * MS;

fn format(rate: u32) -> Arc<SoundFormat> {
    Arc::new(SoundFormat {
        codec: SoundCodec::Aac,
        rate,
        channels: 1,
        config: vec![0x14, 0x08].into(),
    })
}

pub(super) fn block(wall_us: i64, format: &Arc<SoundFormat>) -> SoundUnit {
    SoundUnit {
        data: vec![7; 60].into(),
        format: format.clone(),
        wall_us,
        duration_us: BLOCK as u32,
        sequence: 0,
    }
}

/// An hour ago: pictures every 100 ms over [0, 7 s) and [10 s, 12 s), another format of them from 11 s on. Sound in blocks of
/// 50 ms over [0, 3 s) and [5 s, 7 s) and [10 s, 12 s), at 16 kHz until 6 s and at 8 kHz from there.
fn heard() -> Fixture {
    let base = (now() - 3600 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut times = every(0, 6_900 * MS);
    times.extend(every(10 * S, 11_900 * MS));
    let (high, low) = (format(16_000), format(8_000));
    let blocks: Vec<_> = (0..240)
        .map(|n| n * BLOCK)
        .filter(|at| !(3 * S..5 * S).contains(at) && !(7 * S..10 * S).contains(at))
        .map(|at| {
            (
                at,
                if at < 6 * S {
                    high.clone()
                } else {
                    low.clone()
                },
            )
        })
        .collect();
    let archive = record_heard(one.path(), base, &times, Some(11 * S), &blocks);
    let (store, ..) = open_store(two.path());
    Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    }
}

impl Fixture {
    /// A lane over all of it that asks for sound, or doesn't.
    async fn sounding(&self, sound: bool) -> Binding {
        let mut b = self.lane(0, 12 * S, false).await;
        turn(&mut b, sound);
        b
    }
    async fn run(&self, b: &mut Binding, credit: u16, action: serde_json::Value) -> Vec<W> {
        self.command(b, &None, credit, action).await;
        self.deliver(b, &None).await
    }
}

/// What a subscription that changes nothing but `sound` does to the lane.
fn turn(b: &mut Binding, on: bool) {
    b.spec.sound = on;
    b.archive.as_mut().unwrap().listen(on);
}

fn blocks(out: &[W]) -> Vec<(i64, bool)> {
    (out.iter())
        .filter_map(|w| match *w {
            W::Sound(_, at, reset, _) => Some((at, reset)),
            _ => None,
        })
        .collect()
}

fn pictures(out: &[W]) -> Vec<i64> {
    (out.iter())
        .filter_map(|w| match *w {
            W::Picture(_, at, _) => Some(at),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn sound_comes_before_the_picture_it_belongs_to_and_starts_afresh_where_it_must() {
    let f = heard();
    let mut b = f.sounding(true).await;
    let action = json!({"op": "play", "at_us": 1_530 * MS, "rate_quarters": 4});
    f.command(&mut b, &None, 0, action).await;
    let mut out = vec![];
    while !b.closed {
        // Sound costs no credit: each picture of it brings one picture, whatever it is heard with.
        b.archive.as_mut().unwrap().credit = 1;
        let one = f.deliver(&mut b, &None).await;
        assert!(pictures(&one).len() <= 1, "{one:?}");
        out.extend(one);
    }

    // Every block from the first picture played on, the one at 1.6 s, once. None for the pictures from the key at 1 s on that
    // are only there to decode.
    let played = |at: &i64| (1_600 * MS..3 * S).contains(at) || (5 * S..7 * S).contains(at);
    let expected: Vec<i64> = (0..240)
        .map(|n| n * BLOCK)
        .filter(|at| played(at) || (10 * S..=11_900 * MS).contains(at))
        .collect();
    let sent = blocks(&out);
    assert_eq!(sent.iter().map(|b| b.0).collect::<Vec<_>>(), expected);
    // Afresh after the play, the silence, the change of its format, the gap, and the epoch of the wider pictures.
    let fresh: Vec<i64> = sent.iter().filter(|b| b.1).map(|b| b.0).collect();
    assert_eq!(fresh, [1_600 * MS, 5 * S, 6 * S, 10 * S, 11 * S]);

    // Each goes out before the first picture at or after it, in the epoch that is open then.
    let (mut last, mut epoch) = (i64::MIN, 0);
    for (i, w) in out.iter().enumerate() {
        match *w {
            W::Timing(e, _) => epoch = e,
            W::Picture(_, at, _) => last = at,
            W::Sound(e, at, ..) => {
                assert_eq!(e, epoch);
                assert!(last < at && pictures(&out[i..])[0] >= at, "{at}: {out:?}");
            }
            W::Silence(e, _) => assert_eq!(e, epoch),
            _ => {}
        }
    }
    // The break in the sound is told once, where it starts; the one in the pictures is none of its own.
    let silence = |w: &&W| matches!(w, W::Silence(..));
    assert_eq!(
        out.iter().filter(silence).collect::<Vec<_>>(),
        [&W::Silence(1, 3 * S)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_play_at_normal_speed_on_a_lane_that_asks_is_heard() {
    let f = heard();
    let normal = json!({"op": "play", "at_us": S, "rate_quarters": 4});
    let mut b = f.sounding(true).await;
    for quiet in [
        json!({"op": "seek", "at_us": S}),
        json!({"op": "scrub", "at_us": S}),
        json!({"op": "play", "at_us": S, "rate_quarters": 2}),
        json!({"op": "play", "at_us": S, "rate_quarters": 8}),
    ] {
        let out = f.run(&mut b, 5, quiet.clone()).await;
        assert!(!pictures(&out).is_empty());
        assert!(
            !out.iter()
                .any(|w| matches!(w, W::Sound(..) | W::Silence(..))),
            "{quiet}: {out:?}"
        );
    }
    let out = f.run(&mut b, 3, normal.clone()).await;
    assert_eq!(blocks(&out)[0], (S, true));
    assert_eq!(blocks(&out).len(), 5);

    // Turned off and on again while it plays: the pictures go on as they were, and the sound comes back afresh with them.
    turn(&mut b, false);
    b.archive.as_mut().unwrap().credit = 3;
    let off = f.deliver(&mut b, &None).await;
    assert_eq!(off.len(), 3);
    assert_eq!(pictures(&off), [1_300 * MS, 1_400 * MS, 1_500 * MS]);
    turn(&mut b, true);
    // The epoch is the same, so its numbers go on from where they stopped.
    let sequence = |b: &Binding| {
        let sound = b.archive.as_ref().unwrap().sound.as_ref();
        sound.unwrap().sequence()
    };
    assert_eq!(sequence(&b), 5);
    b.archive.as_mut().unwrap().credit = 2;
    let on = f.deliver(&mut b, &None).await;
    assert_eq!(pictures(&on), [1_600 * MS, 1_700 * MS]);
    assert_eq!(
        blocks(&on),
        [
            (1_550 * MS, true),
            (1_600 * MS, false),
            (1_650 * MS, false),
            (1_700 * MS, false)
        ]
    );

    assert_eq!(sequence(&b), 9);

    let mut silent = f.sounding(false).await;
    let out = f.run(&mut silent, 5, normal).await;
    assert!(blocks(&out).is_empty());
    assert_eq!(pictures(&out).len(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn silence_across_a_gap_is_told_in_the_epoch_that_starts_after_it() {
    let base = (now() - 3600 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut times = every(0, 1_900 * MS);
    times.extend(every(10 * S, 11_900 * MS));
    let heard: Vec<_> = (0..40).map(|n| (n * BLOCK, format(16_000))).collect();
    let f = Fixture {
        archive: record_heard(one.path(), base, &times, None, &heard),
        store: Arc::new(Mutex::new(open_store(two.path()).0)),
        _dirs: vec![one, two],
        base,
    };
    let mut b = f.sounding(true).await;
    let action = json!({"op": "play", "at_us": 0, "rate_quarters": 4});
    let out = f.run(&mut b, 25, action).await;
    let silence = |w: &&W| matches!(w, W::Silence(..));
    assert_eq!(
        out.iter().filter(silence).collect::<Vec<_>>(),
        [&W::Silence(2, 10 * S)]
    );
}

/// Two storage locations whose recordings overlap: going on at the second starts from a key that was already played past.
#[tokio::test(flavor = "multi_thread")]
async fn sound_is_not_repeated_where_two_locations_overlap() {
    let base = (now() - 3600 * S) / S * S;
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let heard: Vec<_> = (0..240).map(|n| (n * BLOCK, format(16_000))).collect();
    let second = record_heard(
        dirs[1].path(),
        base,
        &every(4 * S, 7_900 * MS),
        None,
        &heard,
    );
    let f = Fixture {
        archive: record_heard(dirs[0].path(), base, &every(0, 4_500 * MS), None, &heard),
        store: Arc::new(Mutex::new(open_store(dirs[2].path()).0)),
        _dirs: dirs,
        base,
    };
    let mut b = f.sounding(true).await;
    let archive = archive::Archive::bind(
        crate::footage::Footage::new(2, 8).unwrap(),
        crate::footage::BindingBudget::default()
            .charge(1024)
            .unwrap(),
        vec![f.archive.reader(), second.reader()],
        b.key.clone(),
        base..base + 12 * S,
        false,
    )
    .await
    .unwrap();
    b.archive = Some(archive);
    turn(&mut b, true);
    let action = json!({"op": "play", "at_us": 0, "rate_quarters": 4});
    let out = f.run(&mut b, 200, action).await;
    assert!(pictures(&out).windows(2).any(|p| p[1] < p[0]));
    let times: Vec<i64> = blocks(&out).into_iter().map(|b| b.0).collect();
    let expected: Vec<i64> = (0..).map(|n| n * BLOCK).take(times.len()).collect();
    assert_eq!(times, expected);
    assert_eq!(times.last(), Some(&(7_900 * MS)));
}

/// A lane a few seconds behind recording: it reads to the end of what there is again and again, and misses nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_lane_that_follows_recording_misses_no_sound_where_it_catches_up_with_the_files() {
    let base = (now() - 60 * S) / S * S;
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut archive = record(one.path(), base, &every(0, 900 * MS));
    let (store, ..) = open_store(two.path());
    drop(archive);
    let root = one.path().join("footage");
    archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: one.path().join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    let high = format(16_000);
    let (reader, mut given) = (archive.reader(), 10);
    let mut go_on = |to: i64| {
        for n in given..to {
            let at = n * 100 * MS;
            let whole = n % 10 == 0;
            let mut data = 3u32.to_be_bytes().to_vec();
            data.extend([if whole { 0x65 } else { 0x41 }, 1, 1]);
            w.push(sw_media::AccessUnit {
                parameters: parameters(),
                key: whole,
                wall_us: base + at,
                arrival_us: base + at,
                sequence: n as u64,
                camera_tick: at * 9 / 100,
                nominal_ticks: 9000,
                data: data.into(),
            })
            .unwrap();
            w.sound(block(base + at, &high));
            w.sound(block(base + at + BLOCK, &high));
        }
        given = to;
        // Until the sound is there up to a second before the newest picture.
        let until = base + (to - 12) * 100 * MS;
        for _ in 0..500 {
            let there = reader.sound_coverage(&key, base, i64::MAX, 1).unwrap();
            if there.last().is_some_and(|(_, end)| *end >= until) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no sound up to {to}");
    };
    go_on(50);
    let f = Fixture {
        _dirs: vec![one, two],
        archive,
        store: Arc::new(Mutex::new(store)),
        base,
    };
    let mut b = f.lane_with(0, 3600 * S, false, true, None).await;
    turn(&mut b, true);
    let action = json!({"op": "play", "at_us": S, "rate_quarters": 4});
    let mut out = f.run(&mut b, 20, action).await;
    for to in [57, 64, 71, 78] {
        go_on(to);
        b.archive.as_mut().unwrap().credit = 7;
        out.extend(f.deliver(&mut b, &None).await);
    }
    let times: Vec<i64> = blocks(&out).into_iter().map(|b| b.0).collect();
    let last = *pictures(&out).last().unwrap();
    let expected: Vec<i64> = (20..)
        .map(|n| n * BLOCK)
        .take_while(|at| *at <= last)
        .collect();
    assert_eq!(times, expected);
    assert!(!out.iter().any(|w| matches!(w, W::Silence(..))));
}
