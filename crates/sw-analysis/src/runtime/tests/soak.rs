//! A simulated hour, and shutdown.

use super::*;

/// Each camera has people coming and going on its own rhythm: walks of 6 to 15 s every 40 to 85 s.
fn coming_and_going(camera: usize, t: Us) -> Result<Option<Rect>, ()> {
    let n = i64::try_from(camera).unwrap();
    Ok(walker(
        t,
        T0 + n * 3 * SEC,
        (6 + n) * SEC,
        (40 + 5 * n) * SEC,
    ))
}

/// A size to watch: its name, how to read it, its bound, and whether it must also not grow.
type Field = (&'static str, fn(&Sizes) -> usize, usize, bool);

/// The outputs' sizes: writer input, image jobs, mirror entries, and the writer's per-track and per-incident maps.
#[derive(Clone, Copy, Debug, Default)]
struct OutSizes {
    inbox: usize,
    images: usize,
    mirror: usize,
    writer: usize,
}

fn out_sizes(sim: &Sim) -> OutSizes {
    let inner = sim.out.as_ref().unwrap().outputs.inner();
    let (previews, snapshots) = inner.lock_images().counts();
    OutSizes {
        inbox: inner.lock_inbox().items.len(),
        images: previews + snapshots,
        mirror: inner.mirror.as_ref().unwrap().lock().unwrap().len(),
        writer: inner.writer_held.load(Ordering::Acquire),
    }
}

#[test]
fn an_hour_with_a_detector_failure_keeps_memory_bounded() {
    // Ten cameras, half on steady-2 and half on gate, 10 pictures a second, two workers at 40 ms. The clock moves
    // in 100 ms steps; the runtime's sizes are sampled every simulated 10 s. The real outputs (a store in a
    // temporary directory, the mirror and notices) take every output beside the recording sink.
    let mut sim = Sim::new(SimOptions {
        cost_us: 40 * MS,
        schedules: vec!["steady-2", "gate"],
        outputs: Some(crate::outputs::Limits::default()),
        ..SimOptions::default()
    });
    let mut out_samples: Vec<(Us, OutSizes)> = Vec::new();
    let hour = 3_600 * SEC;
    let mut samples: Vec<(Us, Sizes)> = Vec::new();
    let mut t = T0;
    let mut failed = false;
    let mut saw_failed = false;
    let mut loads_at_failure = 0;
    while t < T0 + hour {
        let next = t + 10 * SEC;
        sim.run_every(next, 100 * MS, 100 * MS, &coming_and_going);
        t = next;
        samples.push((t - T0, sim.rt().shared.sizes(sim.now())));
        out_samples.push((t - T0, out_sizes(&sim)));
        if !failed && t >= T0 + hour / 2 && (0..10).any(|c| sim.sink.log(c).open_tracks() > 0) {
            // Three runs in a row fail at half time (once someone is tracked, so a track ends `analysis_failed`);
            // the reload 60 s later succeeds.
            loads_at_failure = sim.detector.loads.load(Ordering::Acquire);
            sim.detector.fail_runs.store(6, Ordering::Release);
            failed = true;
        }
        if sim.state(0) == AnalysisState::Failed {
            saw_failed = true;
            sim.detector.fail_runs.store(0, Ordering::Release);
        }
    }
    let health = sim.health(0);
    assert_eq!(health.state, AnalysisState::Running, "{health:?}");
    // The mid-hour failure happened, and the model was loaded again after it.
    assert!(saw_failed, "the detector never failed");
    assert!(
        sim.detector.loads.load(Ordering::Acquire) > loads_at_failure,
        "no reload after the failure"
    );
    assert_eq!(health.model.as_deref(), Some("sim@1"));
    let report = sim.shutdown();
    assert!(report.elapsed < Duration::from_secs(1));

    // Every size stays under its fixed bound (the queue, channel and pictures by construction), and the maps that
    // follow the people (seed, live tracks) reach no more after the first ten minutes than in them, within a small
    // slack: they come and go, they do not accumulate. The delay window counts the runs of the last 60 s (pruned at
    // each sample), which follows the load, not memory, so it is held to its bound only.
    let early: Vec<&Sizes> = samples
        .iter()
        .filter(|(at, _)| *at <= 600 * SEC)
        .map(|(_, s)| s)
        .collect();
    let late: Vec<&Sizes> = samples
        .iter()
        .filter(|(at, _)| *at > 600 * SEC)
        .map(|(_, s)| s)
        .collect();
    let fields: [Field; 6] = [
        ("channel", |s| s.channel_items, 64, false),
        ("queue", |s| s.queue_pending, 10, false),
        ("pictures", |s| s.pictures_held, RUNTIME_PICTURES, false),
        ("seed", |s| s.seed_tracks, 4, true),
        ("delay window", |s| s.delay_window, 600, false),
        ("live tracks", |s| s.live_tracks, 4, true),
    ];
    for (name, f, bound, follows_people) in fields {
        let e = early.iter().map(|s| f(s)).max().unwrap_or(0);
        let l = late.iter().map(|s| f(s)).max().unwrap_or(0);
        assert!(
            e <= bound && l <= bound,
            "{name}: early {e}, late {l}, bound {bound}"
        );
        if follows_people {
            assert!(l <= e + (e / 5).max(2), "{name} grew: early {e}, late {l}");
        }
    }

    let mut tracks = 0;
    let mut failed_ends = 0;
    for camera in 0..10 {
        let c = sim.counters(camera);
        assert_tickets_accounted(&c);
        assert!(c.stall_ticks == 0, "camera {camera}: {c:?}");
        let log = sim.sink.log(camera);
        tracks += log.tracks.len();
        failed_ends += log.ended_with(EndReason::AnalysisFailed);
        assert!(
            log.incidents.len() >= 30,
            "camera {camera}: {}",
            log.incidents.len()
        );
    }
    assert!(tracks >= 500, "{tracks} tracks");
    assert!(failed_ends >= 1, "no track ended analysis_failed");
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);

    // The outputs: their queues stay under their bounds, the maps that follow the people do not accumulate, and
    // after the shutdown every track is stored, ended, with nothing lost.
    let out = sim.out.take().unwrap();
    let shut = out.outputs.shutdown();
    assert!(shut.elapsed < Duration::from_secs(1), "{shut:?}");
    assert_eq!((shut.unwritten, shut.threads_left), (0, 0));
    let max = |f: fn(&OutSizes) -> usize, early: bool| {
        out_samples
            .iter()
            .filter(|(at, _)| (*at <= 600 * SEC) == early)
            .map(|(_, s)| f(s))
            .max()
            .unwrap_or(0)
    };
    assert!(max(|s| s.inbox, false) <= 65_536 + 4_096 + 16);
    assert!(max(|s| s.images, true).max(max(|s| s.images, false)) <= 32);
    for (name, f) in [
        (
            "mirror",
            (|s: &OutSizes| s.mirror) as fn(&OutSizes) -> usize,
        ),
        ("writer", |s: &OutSizes| s.writer),
    ] {
        let (e, l) = (max(f, true), max(f, false));
        assert!(l <= e + (e / 5).max(4), "{name} grew: early {e}, late {l}");
    }
    let stats = out.outputs.stats();
    assert_eq!(
        (stats.dropped_writes, stats.faulty_ops),
        (0, 0),
        "{stats:?}"
    );
    let reader = out.reader();
    for camera in 0..10 {
        let log = sim.sink.log(camera);
        for (id, t) in &log.tracks {
            let row = reader.track(*id).unwrap().unwrap().row;
            assert_eq!(row.end_us, Some(t.last_us), "camera {camera} track {id}");
        }
    }
}

#[test]
fn shutdown_ends_every_live_track_within_a_second() {
    // Ten busy cameras; each detector run takes 30 ms of real time, so runs are in flight at the call.
    let mut sim = Sim::new(SimOptions {
        cost_us: 0,
        ..SimOptions::default()
    });
    sim.detector.real_cost_us.store(30_000, Ordering::Release);
    sim.run(T0 + 8 * SEC, 10 * MS, &|camera, t| {
        Ok(walker(
            t,
            T0 + i64::try_from(camera).unwrap() * 100 * MS,
            30 * SEC,
            60 * SEC,
        ))
    });
    let buses: Vec<TrackBus> = (0..10)
        .map(|c| sim.rt().track_bus(&sim.ids[c]).unwrap())
        .collect();
    for (camera, bus) in buses.iter().enumerate() {
        assert!(sim.sink.log(camera).open_tracks() >= 1, "camera {camera}");
        assert!(bus.active() >= 1);
    }
    let report = sim.shutdown();
    assert!(report.elapsed < Duration::from_secs(1), "{report:?}");
    assert_eq!(report.threads_left, 0);
    assert_eq!(report.cameras_not_ended, 0);
    for (camera, bus) in buses.iter().enumerate() {
        let log = sim.sink.log(camera);
        assert_eq!(log.open_tracks(), 0, "camera {camera}");
        assert!(
            log.ended_with(EndReason::ServerRestart) >= 1,
            "camera {camera}"
        );
        assert_eq!(log.open_incidents(), 0, "camera {camera}");
        assert_eq!(bus.active(), 0, "camera {camera}: the bus saw the ends");
        assert_tickets_accounted(&sim.counters(camera));
    }
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}
