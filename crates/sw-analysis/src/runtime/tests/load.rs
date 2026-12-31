//! Load: a detector slower than demand, the drop order, a stopped camera thread, pictures held.

use super::*;
use std::collections::BTreeSet;

/// Motion everywhere: each camera has a person walking for 8 s of every 12 s, starting 1.2 s apart.
fn busy(camera: usize, t: Us) -> Result<Option<Rect>, ()> {
    Ok(walker(
        t,
        T0 + i64::try_from(camera).unwrap() * 1_200 * MS,
        8 * SEC,
        12 * SEC,
    ))
}

#[test]
fn a_detector_slower_than_demand_loses_no_lifecycle_record() {
    // Ten cameras at 20 pictures a second on steady-2 with moving people (10 Hz boosts): about 100 runs a second
    // wanted. Two workers at 80 ms a run serve 25.
    let mut sim = Sim::new(SimOptions {
        cost_us: 80 * MS,
        ..SimOptions::default()
    });
    sim.run(T0 + 90 * SEC, 10 * MS, &busy);
    let runs = sim.detector.runs.load(Ordering::Relaxed);
    let report = sim.shutdown();
    assert_eq!(report.threads_left, 0);

    let mut dropped = 0;
    let mut issued = 0;
    for camera in 0..10 {
        let c = sim.counters(camera);
        let log = sim.sink.log(camera);
        // Every picture's outputs reached the sink, and so did every run's tracks and incidents.
        assert_eq!(log.pictures, c.pictures);
        assert_eq!(c.pictures, 1_800, "camera {camera}: {c:?}");
        assert!(
            log.tracks.len() >= 5,
            "camera {camera}: {} tracks",
            log.tracks.len()
        );
        // The 4 s between passes is under the merge gap, so the passes usually make one incident.
        assert!(!log.incidents.is_empty(), "camera {camera}");
        assert_eq!(c.skipped_pictures(), 0);
        assert_tickets_accounted(&c);
        dropped += c.stale_routine + c.stale_urgent + c.tickets_merged;
        issued += c.tickets_issued + c.tickets_held;
    }
    // The detector really was slower than demand, and what it could not run was counted, dropped or held back.
    assert!(runs * 2 < issued, "{runs} runs for {issued} wanted");
    assert!(dropped > 0);
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}

/// What was dropped, by kind, over every camera.
#[derive(Debug, Default)]
struct Drops {
    previews: u64,
    routine: u64,
    urgent: u64,
    pictures: u64,
}

fn drops(sim: &Sim) -> Drops {
    let mut d = Drops::default();
    for camera in 0..sim.ids.len() {
        let c = sim.counters(camera);
        d.previews += sim.sink.log(camera).previews_dropped;
        d.routine += c.stale_routine + c.merged_routine;
        d.urgent += c.stale_urgent;
        d.pictures += c.skipped_pictures();
    }
    d
}

#[test]
fn drops_come_in_the_order_of_section_2_3() {
    // Stage 1: only the sink is slow (it holds preview pictures). Plenty of detector: four workers at 10 ms.
    let mut sim = Sim::new(SimOptions {
        cost_us: 10 * MS,
        workers: 4,
        slow_sink: true,
        ..SimOptions::default()
    });
    sim.run(T0 + 30 * SEC, 10 * MS, &busy);
    let d = drops(&sim);
    assert!(
        d.previews > 0 && d.routine == 0 && d.urgent == 0 && d.pictures == 0,
        "{d:?}"
    );
    assert_pictures_bounded(&sim);
    drop(sim);

    // Stage 2: the detector cannot serve every camera. Five cameras with constant motion on `gate` (urgent
    // motion tickets at 10 Hz, 50 a second) and five quiet ones on `always-10` (routine, 50 a second); two workers
    // at 30 ms serve about 66: urgent tickets are all served, routine ones are replaced or go stale.
    let mut sim = Sim::new(SimOptions {
        cost_us: 30 * MS,
        workers: 2,
        slow_sink: true,
        schedules: vec!["gate", "always-10"],
        ..SimOptions::default()
    });
    let constant = |camera: usize, t: Us| {
        Ok(if camera.is_multiple_of(2) {
            walker(t, T0, 4 * SEC, 4 * SEC)
        } else {
            None
        })
    };
    sim.run(T0 + 30 * SEC, 10 * MS, &constant);
    let d = drops(&sim);
    assert!(
        d.previews > 0 && d.routine > 0 && d.urgent == 0 && d.pictures == 0,
        "{d:?}"
    );
    assert_pictures_bounded(&sim);
    drop(sim);

    // Stage 3: far too little detector. Ten gate cameras with people coming and going, one worker at 300 ms: a
    // camera waits about 3 s for its turn, so the last motion ticket of a pass goes stale.
    let mut sim = Sim::new(SimOptions {
        cost_us: 300 * MS,
        workers: 1,
        slow_sink: true,
        schedules: vec!["gate"],
        ..SimOptions::default()
    });
    let intermittent = |camera: usize, t: Us| {
        Ok(walker(
            t,
            T0 + i64::try_from(camera).unwrap() * 700 * MS,
            3 * SEC,
            6 * SEC,
        ))
    };
    sim.run(T0 + 40 * SEC, 10 * MS, &intermittent);
    let d = drops(&sim);
    assert!(
        d.previews > 0 && d.routine > 0 && d.urgent > 0 && d.pictures == 0,
        "{d:?}"
    );
    assert_pictures_bounded(&sim);

    // Stage 4: as stage 3, and camera 0's thread now decodes slower than its bus delivers (5 ms of real time a
    // picture while 200 pictures arrive at once): the reader skips pictures, and health shows `behind`.
    sim.decoders[0].set_delay(Duration::from_millis(5));
    sim.hung[0] = true;
    let start = sim.now();
    for n in 1..=200 {
        sim.clock.set(start + n * 50 * MS);
        sim.frame(0, walker(sim.now(), start, 3 * SEC, 6 * SEC));
    }
    sim.wait_for("camera 0 behind", |s| s.state(0) == AnalysisState::Behind);
    sim.wait_for("camera 0 skipping", |s| s.counters(0).skipped_full > 0);
    sim.decoders[0].set_delay(Duration::ZERO);
    sim.hung[0] = false;
    let d = drops(&sim);
    assert!(
        d.previews > 0 && d.routine > 0 && d.urgent > 0 && d.pictures > 0,
        "{d:?}"
    );
    // Every picture not analysed is counted: published = analysed + skipped + passed over waiting for a key.
    sim.settle();
    let c = sim.counters(0);
    let published = 800 + 200;
    assert_eq!(
        c.pictures + c.skipped_pictures() + c.waiting_key,
        published,
        "{c:?}"
    );
    sim.run(sim.now() + 3 * SEC, 10 * MS, &intermittent);
    sim.wait_for("camera 0 running again", |s| {
        s.state(0) == AnalysisState::Running
    });
    assert_pictures_bounded(&sim);
}

#[test]
fn a_stopped_camera_thread_never_makes_its_bus_wait() {
    let mut sim = Sim::new(SimOptions::default());
    sim.decoders[0].hang(true);
    sim.hung[0] = true;
    let mut slowest = Duration::ZERO;
    let mut t = T0;
    for _ in 0..400 {
        t += 50 * MS;
        sim.clock.set(t);
        for camera in 0..10 {
            let started = Instant::now();
            sim.frame(camera, busy(camera, t).unwrap());
            slowest = slowest.max(started.elapsed());
        }
        sim.settle();
    }
    // Publishing never waited for the stopped camera (a generous bound for a loaded machine: the bus only copies
    // into its ring and a broadcast channel).
    assert!(
        slowest < Duration::from_millis(100),
        "slowest publish {slowest:?}"
    );
    let stuck = sim.counters(0);
    assert_eq!(stuck.pictures, 0);
    // 64 waiting in the channel, one in the decoder, the rest skipped and counted.
    assert!(stuck.skipped_full >= 300, "{stuck:?}");
    for camera in 1..10 {
        let c = sim.counters(camera);
        assert_eq!(c.pictures, 400, "camera {camera}: {c:?}");
        assert_eq!(c.skipped_pictures(), 0);
        assert_eq!(sim.state(camera), AnalysisState::Running);
    }
    // Shutdown does not wait for the stopped thread: it is left detached and exits when its decoder returns. The
    // thread is in the decode before shutdown starts, so that there is a thread to leave.
    sim.wait_for_decode_parked(0);
    let report = sim.shutdown();
    assert!(report.elapsed < Duration::from_secs(1), "{report:?}");
    assert_eq!(report.threads_left, 1);
    assert_eq!(report.cameras_not_ended, 0);
    for camera in 1..10 {
        assert_eq!(sim.sink.log(camera).open_tracks(), 0);
    }
    assert_pictures_bounded(&sim);
}

#[test]
fn a_full_channel_resumes_at_the_next_key_after_a_discontinuity() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.decoders[0].hang(true);
    sim.hung[0] = true;
    // 110 pictures while the thread is stopped: 64 fit the channel (the first is in the decoder), the rest are
    // skipped, the key at 100 too, as the channel is still full.
    for n in 0..110 {
        sim.clock.set(T0 + n * 50 * MS);
        sim.frame(0, None);
    }
    // Every picture read before the thread resumes: a key read after it would find room and end the skipping.
    sim.wait_for("all read", |s| {
        s.shared.cam(0).counters.received.load(Ordering::Acquire) >= 110
    });
    assert!(sim.counters(0).skipped_full >= 45);
    sim.decoders[0].hang(false);
    sim.hung[0] = false;
    sim.settle();
    let before = sim.counters(0);
    assert_eq!(
        before.pictures + before.skipped_full + before.waiting_key,
        110,
        "{before:?}"
    );
    // Pictures 110 to 119 are deltas, skipped until the key at 120, which follows the reader's Discontinuity.
    for n in 110..=125 {
        sim.clock.set(T0 + n * 50 * MS);
        sim.frame(0, None);
        sim.settle();
    }
    let after = sim.counters(0);
    assert_eq!(after.pictures - before.pictures, 6, "{before:?} {after:?}");
    assert_eq!(after.waiting_key - before.waiting_key, 0);
    assert_eq!(after.skipped_full - before.skipped_full, 10);
    assert_pictures_bounded(&sim);
}

#[test]
fn four_workers_keep_a_behind_camera_within_its_three_pictures() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 4,
        schedules: vec!["always-10"],
        ..SimOptions::default()
    });
    sim.run(T0 + 2 * SEC, 10 * MS, &|_, _| Ok(None));
    assert_eq!(sim.state(0), AnalysisState::Running);
    // Workers linger a moment over the stale jobs the queue hands them, as a preempted thread would.
    sim.rt()
        .shared
        .hold_after_next_us
        .store(30_000, Ordering::Relaxed);
    // Three seconds of pictures while the camera thread is stopped; then it works through them slowly, its tickets
    // already older than the queue's 1 s, and every worker free to take them.
    sim.decoders[0].hang(true);
    sim.hung[0] = true;
    let start = sim.now();
    for n in 1..=60 {
        sim.clock.set(start + n * 50 * MS);
        sim.frame(0, None);
    }
    sim.decoders[0].set_delay(Duration::from_millis(3));
    sim.decoders[0].hang(false);
    sim.hung[0] = false;
    sim.wait_for("behind", |s| s.state(0) == AnalysisState::Behind);
    sim.settle();
    let c = sim.counters(0);
    assert!(c.stale_routine >= 5, "{c:?}");
    assert_pictures_bounded(&sim);
}

#[test]
fn a_detector_that_cannot_keep_up_slows_every_camera_alike_and_recovers() {
    // Eight cameras with somebody always walking want 80 runs a second; two workers at 40 ms a run manage 50.
    let mut sim = Sim::new(SimOptions {
        cameras: 8,
        cost_us: 40 * MS,
        schedules: vec!["steady-1"],
        ..SimOptions::default()
    });
    let walking = |_: usize, t: Us| Ok(walker(t, T0, 4 * SEC, 4 * SEC));
    sim.run(T0 + 10 * SEC, 10 * MS, &walking);
    let slowed = sim.rt().slowed().expect("slowed down");
    assert!(slowed.since_us > T0 && slowed.since_us < T0 + 6 * SEC);
    let before: Vec<_> = (0..8).map(|c| sim.counters(c)).collect();
    sim.run(T0 + 40 * SEC, 10 * MS, &walking);
    let (mut completed, mut merged, mut held) = (vec![], 0, 0);
    for (camera, before) in before.iter().enumerate() {
        let c = sim.counters(camera);
        completed.push(c.tickets_completed - before.tickets_completed);
        merged += c.tickets_merged - before.tickets_merged;
        held += c.tickets_held - before.tickets_held;
        assert_eq!(
            c.stale_routine + c.stale_urgent,
            0,
            "camera {camera}: {c:?}"
        );
        assert_eq!(c.skipped_pictures(), 0);
        // Still well over the base rate, and no result late.
        assert!(sim.health(camera).delay_p95_us.unwrap() < 200_000);
        assert_eq!(sim.state(camera), AnalysisState::Running);
    }
    let total: u64 = completed.iter().sum();
    let (least, most) = (
        completed.iter().min().unwrap(),
        completed.iter().max().unwrap(),
    );
    // Most of the 50 a second is used, shared evenly, and pictures are left out by the pace, not by chance.
    assert!((1_200..=1_500).contains(&total), "{completed:?}");
    assert!(most - least <= least / 5, "{completed:?}");
    assert!(merged * 10 < held, "{merged} replaced, {held} held back");

    // Nobody about: full pace at once.
    sim.run(sim.now() + 15 * SEC, 10 * MS, &|_, _| Ok(None));
    assert_eq!(sim.rt().slowed(), None);
    sim.shutdown();
    assert_lifecycle_complete(&sim);
}

/// As slow as it gets: every camera wants ten looks a second and the detector manages a twelfth of that, so their looks are
/// a second apart or a little more. Whoever walks by is still tracked, all the way across, on every schedule.
#[test]
fn detection_still_works_at_the_slowest_pace() {
    let schedules = ["always-10", "gate", "always-10", "steady-1"];
    let mut sim = Sim::new(SimOptions {
        cameras: 12,
        cost_us: 200 * MS,
        schedules: schedules.to_vec(),
        ..SimOptions::default()
    });
    // Across in 24 s, a third of the body's width each second, and the next one 3 s later.
    let walking = |_: usize, t: Us| Ok(walker(t, T0, 24 * SEC, 27 * SEC));
    let slowest = |sim: &Sim| {
        let slowed = sim.rt().slowed().expect("slowed down");
        assert_eq!(slowed.interval_us, sw_cadence::SLOWEST_PACE_US);
    };
    sim.run(T0 + 23 * SEC, 10 * MS, &walking);
    slowest(&sim);
    let before: Vec<_> = (0..12).map(|c| sim.counters(c).tickets_completed).collect();
    let earlier: Vec<BTreeSet<Uuid>> = (0..12)
        .map(|c| sim.sink.log(c).confirmed.keys().copied().collect())
        .collect();
    for walk in 1..=2 {
        sim.run(T0 + (walk * 27 + 23) * SEC, 10 * MS, &walking);
        slowest(&sim);
    }
    let looks: Vec<u64> = (0..12)
        .map(|c| sim.counters(c).tickets_completed - before[c])
        .collect();
    sim.shutdown();
    for camera in 0..12 {
        let schedule = schedules[camera % 4];
        // At most one a second in 54 s. The detector manages 45 for each camera, shared out unevenly.
        assert!((30..=56).contains(&looks[camera]), "{looks:?}");
        let log = sim.sink.log(camera);
        let mut walks: Vec<(Us, Us)> = log
            .confirmed
            .iter()
            .filter(|(id, _)| !earlier[camera].contains(id))
            .map(|(id, &at)| (at, log.tracks[id].last_us))
            .collect();
        walks.sort_unstable();
        // Two people in that time, one track each, confirmed within 5 s and followed to within 3 s of the end.
        assert_eq!(walks.len(), 2, "camera {camera}, {schedule}: {walks:?}");
        for (n, (confirmed_us, last_us)) in (1..).zip(walks) {
            let start = T0 + n * 27 * SEC;
            assert!(
                confirmed_us < start + 5 * SEC && last_us > start + 20 * SEC,
                "camera {camera}, {schedule}: confirmed {} ms in, last seen {} ms in",
                (confirmed_us - start) / MS,
                (last_us - start) / MS
            );
        }
        // An incident with the last of them in it, not only whoever passed before the cameras were this slow.
        let until = log.incidents.values().map(|i| i.activity_end_us).max();
        assert!(
            until.is_some_and(|at| at > T0 + (2 * 27 + 20) * SEC),
            "camera {camera}, {schedule}: {until:?}"
        );
    }
    assert_lifecycle_complete(&sim);
}

/// A computer without a graphics card: five cameras on the default schedule and a detector that takes 0.28 or 0.55 s for a
/// look, so their base looks alone are more than it manages. Somebody walks past one camera, then past two at once: the looks
/// go there, they are named, and the others are still looked at now and then.
#[test]
fn a_slow_detector_looks_where_somebody_walks() {
    for (cost_ms, longest_s) in [(280, 7), (550, 12)] {
        let mut sim = Sim::new(SimOptions {
            cameras: 5,
            workers: 1,
            cost_us: cost_ms * MS,
            schedules: vec!["steady-1"],
            ..SimOptions::default()
        });
        let quiet = |_: usize, _: Us| Ok(None);
        sim.run(T0 + 20 * SEC, 10 * MS, &quiet);
        assert!(sim.rt().slowed().is_some());
        // Past one camera in 14 s, half the body's width each second.
        let (first, second) = (T0 + 20 * SEC, T0 + 50 * SEC);
        let walks = |camera: usize, t: Us| {
            let start = match camera {
                1 => first,
                2 | 3 => second,
                _ => return Ok(None),
            };
            Ok((t < start + 14 * SEC)
                .then(|| walker(t, start, 14 * SEC, 14 * SEC))
                .flatten())
        };
        let mut looks = [(sim.now(), 0); 5];
        let mut longest = 0;
        while sim.now() < T0 + 80 * SEC {
            sim.run(sim.now() + 500 * MS, 10 * MS, &walks);
            for (camera, (since, seen)) in looks.iter_mut().enumerate() {
                let done = sim.counters(camera).tickets_completed;
                if done > *seen {
                    (*since, *seen) = (sim.now(), done);
                }
                longest = longest.max(sim.now() - *since);
            }
        }
        sim.shutdown();
        for camera in [1, 2, 3] {
            let log = sim.sink.log(camera);
            assert_eq!(log.confirmed.len(), 1, "camera {camera} at {cost_ms} ms");
            assert_eq!(log.incidents.len(), 1, "camera {camera} at {cost_ms} ms");
        }
        assert!(
            longest <= longest_s * SEC,
            "{} s without a look at {cost_ms} ms",
            longest / SEC
        );
        assert_lifecycle_complete(&sim);
    }
}
