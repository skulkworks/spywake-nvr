//! Health states, the detector failure rule, settings while running, discarded tickets.

use super::*;

/// Reads camera 0's health and checks `since_us` moved only with the state.
struct Watch {
    last: Option<(AnalysisState, Us)>,
    seen: Vec<AnalysisState>,
}

impl Watch {
    fn new() -> Watch {
        Watch {
            last: None,
            seen: Vec::new(),
        }
    }

    fn read(&mut self, sim: &Sim) -> CameraHealth {
        let h = sim.health(0);
        match self.last {
            Some((state, since)) if state == h.state => {
                assert_eq!(since, h.since_us, "since moved")
            }
            Some((_, since)) => {
                assert!(h.since_us >= since, "since went back");
                self.seen.push(h.state);
            }
            None => self.seen.push(h.state),
        }
        self.last = Some((h.state, h.since_us));
        h
    }

    fn until(&mut self, sim: &Sim, state: AnalysisState) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.read(sim).state != state {
            assert!(
                Instant::now() < deadline,
                "never {state:?}; seen {:?}",
                self.seen
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn quiet(_: usize, _: Us) -> Result<Option<Rect>, ()> {
    Ok(None)
}

#[test]
fn health_states_figures_and_since_follow_section_10_2() {
    // Ten quiet cameras on steady-2: base runs at 2 Hz each, staggered; four workers at 120 ms never queue.
    let mut sim = Sim::new(SimOptions {
        cost_us: 120 * MS,
        workers: 4,
        ..SimOptions::default()
    });
    sim.sink.dropped_writes[0].store(7, Ordering::Relaxed);
    let mut watch = Watch::new();
    let h = watch.read(&sim);
    assert_eq!(
        (h.state, h.since_us, h.delay_p95_us),
        (AnalysisState::Starting, T0, None)
    );
    let changes = sim.rt().health_changes();

    sim.run(T0 + 70 * SEC, 10 * MS, &quiet);
    let h = watch.read(&sim);
    assert_eq!(h.state, AnalysisState::Running);
    assert!(changes.has_changed().unwrap());
    assert_eq!(h.model.as_deref(), Some("sim@1"));
    assert_eq!(h.dropped_writes, 7);
    // The doubles produce 2 runs a second at 120 ms; the clock moves in 10 ms steps, so a run can finish up to
    // one step late.
    assert!((h.runs_per_s - 2.0).abs() <= 0.1, "{h:?}");
    let p95 = h.delay_p95_us.unwrap();
    assert!((120_000..=130_000).contains(&p95), "{h:?}");
    assert_eq!(h.to_api().unwrap().delay_p95_us.map(u64::from), Some(p95));

    // Behind: camera 0's thread stops while its video keeps coming.
    sim.decoders[0].hang(true);
    sim.hung[0] = true;
    sim.run(sim.now() + 3 * SEC, 10 * MS, &quiet);
    watch.until(&sim, AnalysisState::Behind);
    sim.decoders[0].hang(false);
    sim.hung[0] = false;
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    watch.until(&sim, AnalysisState::Running);

    // Waiting: a person walks for 4 s, then the video stops. After 2 s by the wall clock the watchdog calls
    // `stall` with the wall clock: tracks end `stalled`, the recording cue ends at that time, and the state is
    // `waiting`.
    let walk_from = sim.now();
    sim.run(walk_from + 4 * SEC, 10 * MS, &|camera, t| {
        Ok((camera == 0)
            .then(|| walker(t, walk_from, 4 * SEC, 60 * SEC))
            .flatten())
    });
    assert_eq!(sim.sink.log(0).open_incidents(), 1);
    let last_picture = walk_from + 4 * SEC - 50 * MS;
    let stall_at = last_picture + 2 * SEC;
    sim.set_time(stall_at - 10 * MS);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(sim.counters(0).stall_ticks, 0, "stalled early");
    sim.set_time(stall_at);
    sim.wait_for("the first stall", |s| s.counters(0).stall_ticks >= 1);
    watch.until(&sim, AnalysisState::Waiting);
    // The recording asked for ends where the incident's range will: at its activity end plus the post-roll.
    let until = {
        let log = sim.sink.log(0);
        assert!(log.ended_with(EndReason::Stalled) >= 1);
        assert_eq!(log.open_tracks(), 0);
        match log.cues.last() {
            Some(&RecordingCue::End { at_us, until_us }) if at_us == stall_at => until_us,
            other => panic!("{other:?}"),
        }
    };
    // While the stall lasts, `stall` is called again every 250 ms of wall clock, and the open incident closes on
    // schedule: at activity end plus the merge gap (10 s), with end at activity end plus the post-roll.
    for n in 1..=48 {
        sim.set_time(stall_at + n * 250 * MS);
        sim.wait_for("a stall tick", |s| {
            s.counters(0).stall_ticks > u64::try_from(n).unwrap()
        });
    }
    {
        let log = sim.sink.log(0);
        assert_eq!(log.open_incidents(), 0);
        let closed = log.incidents.values().last().unwrap();
        assert_eq!(closed.reason, Some(CloseReason::Ended));
        assert_eq!(closed.end_us, Some(closed.activity_end_us + 10 * SEC));
        assert_eq!(closed.end_us, Some(until));
    }

    // Paused and back.
    sim.rt().set_enabled("cam0", false).unwrap();
    watch.until(&sim, AnalysisState::Paused);
    let analysed = sim.counters(0).pictures;
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(
        sim.counters(0).pictures,
        analysed,
        "a paused camera analyses nothing"
    );
    assert_eq!(sim.state(0), AnalysisState::Paused);
    sim.rt().set_enabled("cam0", true).unwrap();
    watch.until(&sim, AnalysisState::Starting);
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    watch.until(&sim, AnalysisState::Running);

    assert_eq!(
        watch.seen,
        [
            AnalysisState::Starting,
            AnalysisState::Running,
            AnalysisState::Behind,
            AnalysisState::Running,
            AnalysisState::Waiting,
            AnalysisState::Paused,
            AnalysisState::Starting,
            AnalysisState::Running
        ]
    );
    for camera in 1..10 {
        assert_eq!(sim.state(camera), AnalysisState::Running);
    }
    sim.shutdown();
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}

#[test]
fn the_detector_failure_rule_stops_every_camera_and_reloads_every_minute() {
    let mut sim = Sim::new(SimOptions {
        cost_us: 20 * MS,
        ..SimOptions::default()
    });
    sim.run(T0 + 10 * SEC, 10 * MS, &|camera, t| {
        Ok(walker(
            t,
            T0 + i64::try_from(camera).unwrap() * 100 * MS,
            30 * SEC,
            60 * SEC,
        ))
    });
    for camera in 0..10 {
        assert_eq!(sim.state(camera), AnalysisState::Running);
        assert!(sim.sink.log(camera).open_tracks() >= 1, "camera {camera}");
    }
    // Two failed runs do not stop anything; a third in a row does. (Up to one run per worker already in flight
    // may succeed between the failures, so six are asked for to get three in a row.)
    sim.detector.fail_runs.store(2, Ordering::Release);
    sim.run(sim.now() + SEC, 10 * MS, &busy_all);
    assert_eq!(sim.detector.fail_runs.load(Ordering::Acquire), 0);
    assert!(sim.rt().health("cam0").unwrap().model.is_some());
    assert_eq!(sim.state(0), AnalysisState::Running);
    sim.detector.load_fails.store(true, Ordering::Release);
    sim.detector.fail_runs.store(6, Ordering::Release);
    sim.run(sim.now() + SEC, 10 * MS, &busy_all);
    sim.detector.fail_runs.store(0, Ordering::Release);
    let failed_at = sim.now();
    for camera in 0..10 {
        sim.wait_for("failed", |s| s.state(camera) == AnalysisState::Failed);
        let log = sim.sink.log(camera);
        assert_eq!(log.open_tracks(), 0, "camera {camera}");
        assert!(
            log.ended_with(EndReason::AnalysisFailed) >= 1,
            "camera {camera}"
        );
        assert_eq!(log.open_incidents(), 0, "camera {camera}");
    }
    assert_eq!(sim.rt().health("cam3").unwrap().model, None);
    // Analysis keeps reading the bus and decoding it, so motion is still watched; nothing is run.
    let loads = sim.detector.loads.load(Ordering::Relaxed);
    let runs = sim.detector.runs.load(Ordering::Relaxed);
    let analysed = sim.counters(0).pictures;
    sim.run(failed_at + 58 * SEC, 50 * MS, &busy_all);
    assert_eq!(
        sim.detector.loads.load(Ordering::Relaxed),
        loads,
        "retried before 60 s"
    );
    assert_eq!(
        sim.detector.runs.load(Ordering::Relaxed),
        runs,
        "ran while failed"
    );
    assert!(
        sim.counters(0).pictures > analysed,
        "motion not watched while failed"
    );
    // The retry 60 s after the failure fails (a load error): still failed, next try 60 s later.
    sim.set_time(failed_at + 61 * SEC);
    sim.wait_for("a retry", |s| {
        s.detector.loads.load(Ordering::Relaxed) == loads + 1
    });
    assert_eq!(sim.state(0), AnalysisState::Failed);
    sim.detector.load_fails.store(false, Ordering::Release);
    sim.run(failed_at + 120 * SEC, 50 * MS, &busy_all);
    assert_eq!(sim.detector.loads.load(Ordering::Relaxed), loads + 1);
    assert_eq!(sim.state(0), AnalysisState::Failed);
    // The retry at 121 s loads: every camera goes to `starting`, then to `running` at its next picture (its decoder
    // never stopped).
    let mut changes = sim.rt().health_changes();
    changes.mark_unchanged();
    sim.set_time(failed_at + 121 * SEC);
    sim.wait_for("reload", |s| s.rt().health("cam0").unwrap().model.is_some());
    for camera in 0..10 {
        assert_eq!(
            sim.state(camera),
            AnalysisState::Starting,
            "camera {camera}"
        );
    }
    assert!(changes.has_changed().unwrap());
    sim.run(sim.now() + 2 * SEC, 10 * MS, &busy_all);
    for camera in 0..10 {
        assert_eq!(sim.state(camera), AnalysisState::Running, "camera {camera}");
        assert!(
            sim.sink.log(camera).open_tracks() >= 1,
            "camera {camera} tracks again"
        );
    }
    sim.shutdown();
    for camera in 0..10 {
        assert_tickets_accounted(&sim.counters(camera));
    }
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}

fn busy_all(camera: usize, t: Us) -> Result<Option<Rect>, ()> {
    Ok(walker(
        t,
        T0 + i64::try_from(camera).unwrap() * 100 * MS,
        30 * SEC,
        60 * SEC,
    ))
}

#[test]
fn settings_change_mid_track_and_recording_policy_change_mid_incident() {
    // Enough detector for every camera's boosts: this test is about settings, not load.
    let mut sim = Sim::new(SimOptions {
        workers: 4,
        ..SimOptions::default()
    });
    sim.run(T0 + 6 * SEC, 10 * MS, &busy_all);
    {
        let log = sim.sink.log(0);
        assert_eq!(log.open_tracks(), 1);
        assert_eq!(log.open_incidents(), 1);
    }
    // An analysis settings change on camera 0: its live track ends `settings_changed`, its incident closes
    // `settings_changed`, and the next picture runs under the new settings (always-10 issues a base ticket every
    // 100 ms, steady-2 never does while a track moves).
    sim.rt()
        .update_settings("cam0", camera_config("always-10"))
        .unwrap();
    let seen_before = {
        let log = sim.sink.log(0);
        assert_eq!(log.open_tracks(), 0);
        assert_eq!(log.ended_with(EndReason::SettingsChanged), 1);
        let closed = log.incidents.values().find(|i| i.closed == 1).unwrap();
        assert_eq!(closed.reason, Some(CloseReason::SettingsChanged));
        log.tickets_seen.len()
    };
    sim.run(sim.now() + 2 * SEC, 10 * MS, &busy_all);
    {
        let log = sim.sink.log(0);
        let after = &log.tickets_seen[seen_before..];
        assert_eq!(after.len(), 20);
        assert!(
            after.iter().all(|c| *c == sw_cadence::Cause::Base),
            "{after:?}"
        );
        assert_eq!(log.open_tracks(), 1, "the person is tracked again");
    }

    // A recording policy change on camera 1 keeps its open incident, which closes with the new post-roll.
    let open = sim.sink.log(1).open_incidents();
    assert_eq!(open, 1);
    sim.rt()
        .set_incident_settings("cam1", incident_settings(20 * SEC))
        .unwrap();
    assert_eq!(sim.sink.log(1).open_incidents(), 1);
    // The person leaves at 30 s; the incident closes after the new merge gap.
    sim.run(T0 + 59 * SEC, 50 * MS, &busy_all);
    {
        let log = sim.sink.log(1);
        assert_eq!(log.open_incidents(), 0);
        assert_eq!(log.incidents.len(), 1);
        let first = log.incidents.values().next().unwrap();
        assert_eq!(first.reason, Some(CloseReason::Ended));
        assert_eq!(first.end_us, Some(first.activity_end_us + 20 * SEC));
    }
    // Zones and masks go to the step without a rebuild: nothing ends.
    let ended = sim
        .sink
        .log(2)
        .tracks
        .values()
        .filter(|t| t.ended > 0)
        .count();
    sim.rt().set_zones("cam2", Vec::new()).unwrap();
    sim.rt()
        .set_masks("cam2", CellMask::empty(GRID_W, GRID_H), Vec::new())
        .unwrap();
    assert_eq!(
        sim.sink
            .log(2)
            .tracks
            .values()
            .filter(|t| t.ended > 0)
            .count(),
        ended
    );
    assert!(matches!(
        sim.rt().set_zones("nope", Vec::new()),
        Err(RuntimeError::UnknownCamera(_))
    ));

    // A model change rebuilds every camera with the new detector.
    sim.detector.set_version("2");
    sim.run(T0 + 75 * SEC, 50 * MS, &busy_all);
    sim.run(T0 + 80 * SEC, 10 * MS, &|camera, t| {
        Ok(walker(
            t,
            T0 + 75 * SEC + i64::try_from(camera).unwrap() * 10 * MS,
            10 * SEC,
            60 * SEC,
        ))
    });
    let tracks_before: Vec<usize> = (0..10).map(|c| sim.sink.log(c).open_tracks()).collect();
    assert!(tracks_before.iter().all(|&n| n == 1), "{tracks_before:?}");
    sim.rt().set_detector(sim.detector.factory());
    for camera in 0..10 {
        assert_eq!(sim.sink.log(camera).open_tracks(), 0);
        assert!(sim.sink.log(camera).ended_with(EndReason::SettingsChanged) >= 1);
    }
    sim.wait_for("the new model", |s| {
        s.health(0).model.as_deref() == Some("sim@2")
    });
    sim.run(T0 + 82 * SEC, 10 * MS, &|camera, t| {
        Ok(walker(
            t,
            T0 + 75 * SEC + i64::try_from(camera).unwrap() * 10 * MS,
            10 * SEC,
            60 * SEC,
        ))
    });
    assert_eq!(sim.state(0), AnalysisState::Running);
    sim.shutdown();
    for camera in 0..10 {
        assert_tickets_accounted(&sim.counters(camera));
    }
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}

#[test]
fn a_ticket_the_queue_gives_back_is_discarded_at_once_and_every_ticket_once() {
    let mut sim = Sim::new(SimOptions {
        cost_us: 150 * MS,
        ..SimOptions::default()
    });
    // Overload: ten walking cameras want about 100 runs a second, two workers at 150 ms give about 13. A camera
    // with no track offers only routine tickets; the queue promotes one after 500 ms without a run, so every
    // camera still gets a run within 500 ms plus a round of the others' urgent runs (5 rounds of 150 ms on two
    // workers, plus a run in progress and its own): 1.4 s, plus the 50 ms this loop looks at.
    let mut last_run: Vec<Option<Us>> = vec![None; 10];
    let mut done: Vec<u64> = vec![0; 10];
    let mut longest: Us = 0;
    while sim.now() < T0 + 10 * SEC {
        sim.run(sim.now() + 50 * MS, 10 * MS, &busy_all);
        for camera in 0..10 {
            let completed = sim.counters(camera).tickets_completed;
            if completed > done[camera] {
                done[camera] = completed;
                if let Some(last) = last_run[camera] {
                    longest = longest.max(sim.now() - last);
                }
                last_run[camera] = Some(sim.now());
            }
        }
    }
    eprintln!(
        "longest gap between a camera's runs under overload: {} ms",
        longest / MS
    );
    assert!(done.iter().all(|&n| n > 0), "{done:?}");
    assert!(longest <= 1_450 * MS, "longest gap {} ms", longest / MS);
    let before: Vec<CameraCounters> = (0..10).map(|c| sim.counters(c)).collect();
    assert!(before.iter().all(|c| c.refused == 0));
    // Close the queue mid-run: from then on every ticket comes back from `offer` and is discarded before the
    // camera thread takes its next picture.
    sim.rt().shared.close_queue();
    for _ in 0..40 {
        sim.run(sim.now() + 50 * MS, 10 * MS, &busy_all);
        for (camera, b) in before.iter().enumerate() {
            let c = sim.counters(camera);
            assert_eq!(
                c.tickets_issued - b.tickets_issued,
                c.refused,
                "camera {camera}: {c:?}"
            );
        }
    }
    sim.shutdown();
    let mut refused = 0;
    for camera in 0..10 {
        let c = sim.counters(camera);
        assert_tickets_accounted(&c);
        refused += c.refused;
        // Every camera, routine-only ones included: promotion keeps them served under overload.
        assert!(c.tickets_completed > 0, "camera {camera}: {c:?}");
    }
    // At least the base rate: 2 s at 2 a second on ten cameras (more while tracks last and boost).
    assert!(refused >= 40, "{refused}");
    assert_lifecycle_complete(&sim);
    assert_pictures_bounded(&sim);
}

/// Stalls camera 0 of a one-camera sim: pictures until `T0 + 3 s`, then none until the first stall tick.
fn stalled_sim() -> Sim {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.run(T0 + 3 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.state(0), AnalysisState::Running);
    sim.set_time(sim.now() + 2 * SEC);
    sim.wait_for("the first stall", |s| s.counters(0).stall_ticks >= 1);
    sim.wait_for("waiting", |s| s.state(0) == AnalysisState::Waiting);
    sim
}

/// Moves the clock 250 ms at a time for `ticks` stall ticks, waiting for each.
fn stall_ticks(sim: &Sim, ticks: u64) {
    let from = sim.counters(0).stall_ticks;
    for n in 1..=ticks {
        sim.set_time(sim.now() + 250 * MS);
        sim.wait_for("a stall tick", |s| s.counters(0).stall_ticks >= from + n);
    }
}

#[test]
fn a_model_change_keeps_a_stalled_camera_waiting() {
    let sim = stalled_sim();
    sim.rt().set_detector(sim.detector.factory());
    sim.wait_for("the model", |s| s.health(0).model.is_some());
    stall_ticks(&sim, 8);
    assert_eq!(sim.state(0), AnalysisState::Waiting);
}

#[test]
fn a_quick_pause_and_resume_keeps_a_stalled_camera_waiting() {
    let sim = stalled_sim();
    // Both within one poll of the camera thread: its watchdog never sees the pause.
    sim.rt().set_enabled("cam0", false).unwrap();
    sim.rt().set_enabled("cam0", true).unwrap();
    // The resume restarts the camera; the video is still gone, so 2 s later it stalls again.
    for _ in 0..12 {
        sim.set_time(sim.now() + 250 * MS);
        std::thread::sleep(Duration::from_millis(30));
    }
    sim.wait_for("waiting again", |s| s.state(0) == AnalysisState::Waiting);
    stall_ticks(&sim, 4);
    assert_eq!(sim.state(0), AnalysisState::Waiting);
}

#[test]
fn a_model_change_keeps_decoding_delta_pictures() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    // One key, then deltas only: a decoder reset would wait for a key that does not come.
    sim.key_every = 1_000_000;
    sim.run(T0 + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.state(0), AnalysisState::Running);
    let before = sim.counters(0);
    sim.rt().set_detector(sim.detector.factory());
    sim.run(sim.now() + 2_500 * MS, 10 * MS, &quiet);
    let after = sim.counters(0);
    assert_eq!(after.pictures - before.pictures, 50, "{after:?}");
    assert_eq!(after.waiting_key, before.waiting_key);
    assert_eq!(sim.state(0), AnalysisState::Running);
}

#[test]
fn a_camera_paused_during_a_decode_analyses_nothing() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.decoders[0].hang(true);
    sim.hung[0] = true;
    sim.frame(0, walker(T0, T0, 4 * SEC, 8 * SEC));
    sim.wait_for("a decode begun", |s| {
        s.decoders[0].entered.load(Ordering::Acquire) >= 1
    });
    sim.rt().set_enabled("cam0", false).unwrap();
    assert_eq!(sim.state(0), AnalysisState::Paused);
    sim.decoders[0].hang(false);
    sim.hung[0] = false;
    sim.wait_for("the decode returned", |s| {
        s.decoders[0].decodes.load(Ordering::Acquire) >= 1
    });
    sim.settle();
    assert_eq!(sim.counters(0).pictures, 0);
    assert_eq!(sim.sink.log(0).pictures, 0);
    assert_eq!(sim.state(0), AnalysisState::Paused);
    assert_pictures_bounded(&sim);
}

#[test]
fn a_run_finishing_after_a_pause_is_discarded() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.run(T0 + 2 * SEC, 10 * MS, &quiet);
    // A picture that issues a ticket, and its run waiting for the clock.
    loop {
        let issued = sim.counters(0).tickets_issued;
        sim.set_time(sim.now() + 50 * MS);
        sim.frame(0, None);
        sim.settle();
        if sim.counters(0).tickets_issued > issued {
            break;
        }
    }
    sim.wait_for("a run in flight", |s| s.detector.running() == 1);
    let before = sim.counters(0);
    let at = sim.now();
    let runs = sim.shared.cam(0).lock_health().window_len(at);
    sim.rt().set_enabled("cam0", false).unwrap();
    sim.set_time(sim.now() + 100 * MS);
    sim.wait_for("the run discarded", |s| {
        s.counters(0).tickets_discarded > before.tickets_discarded
            || s.counters(0).tickets_completed > before.tickets_completed
    });
    let after = sim.counters(0);
    assert_eq!(
        after.tickets_completed, before.tickets_completed,
        "{after:?}"
    );
    assert_eq!(sim.shared.cam(0).lock_health().window_len(at), runs);
    assert_tickets_accounted(&after);
}

/// Runs one camera until a picture issues a ticket and its run waits for the clock.
fn run_in_flight(sim: &mut Sim) {
    loop {
        let issued = sim.counters(0).tickets_issued;
        sim.set_time(sim.now() + 50 * MS);
        sim.frame(0, None);
        sim.settle();
        if sim.counters(0).tickets_issued > issued {
            break;
        }
    }
    sim.wait_for("a run in flight", |s| s.detector.running() == 1);
}

#[test]
fn an_old_models_failed_run_does_not_count_against_the_new_model() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        cost_us: 100 * MS,
        ..SimOptions::default()
    });
    sim.run(T0 + 2 * SEC, 10 * MS, &quiet);
    run_in_flight(&mut sim);
    // The run of the old model fails after the model change; then the new model's first two runs fail. Only two
    // of the new model's runs failed in a row, so it is not failed.
    sim.detector.fail_at_end.store(1, Ordering::Release);
    sim.rt().set_detector(sim.detector.factory());
    sim.set_time(sim.now() + 200 * MS);
    sim.wait_for("the old run failed", |s| {
        s.detector.fail_at_end.load(Ordering::Acquire) == 0
    });
    sim.detector.fail_runs.store(2, Ordering::Release);
    sim.run(sim.now() + 3 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.detector.fail_runs.load(Ordering::Acquire), 0);
    assert_eq!(sim.state(0), AnalysisState::Running);
    assert!(sim.health(0).model.is_some());
}

#[test]
fn a_model_change_wakes_the_workers() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.run(T0 + SEC, 10 * MS, &quiet);
    let seq = sim.shared.wake_seq();
    sim.rt().set_detector(sim.detector.factory());
    assert!(sim.shared.wake_seq() > seq);
}

#[test]
fn an_old_models_load_error_does_not_fail_the_model_that_replaced_it() {
    let sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        ..SimOptions::default()
    });
    sim.wait_for("loaded", |s| s.health(0).model.is_some());
    let shared = Arc::clone(&sim.shared);
    let gate = shared.fail_gate.lock().unwrap();
    // The next model does not load; its load error is held at the door of `fail_detector`.
    sim.detector.load_fails.store(true, Ordering::Release);
    sim.rt().set_detector(sim.detector.factory());
    sim.wait_for("the load error", |s| {
        s.shared.fail_entered.load(Ordering::Acquire) == 1
    });
    // A model that loads replaces it before the error is counted.
    sim.detector.load_fails.store(false, Ordering::Release);
    sim.rt().set_detector(sim.detector.factory());
    drop(gate);
    sim.wait_for("the new model loaded", |s| {
        s.shared.model_loaded.load(Ordering::Acquire) || s.shared.det_failed.load(Ordering::Acquire)
    });
    sim.settle();
    assert!(
        !sim.shared.det_failed.load(Ordering::Acquire),
        "the new model failed"
    );
    assert!(sim.health(0).model.is_some());
}

#[test]
fn a_load_overtaken_by_a_model_change_runs_nothing() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        schedules: vec!["always-10"],
        ..SimOptions::default()
    });
    sim.run(T0 + SEC, 10 * MS, &quiet);
    let detector = Arc::clone(&sim.detector);
    let loads = detector.loads.load(Ordering::Acquire);
    // Model 2's load is held in the factory while model 3 replaces it and the camera offers a job.
    let gate = detector.load_gate.lock().unwrap();
    detector.set_version("2");
    sim.rt().set_detector(detector.factory());
    sim.wait_for("model 2's load", |s| {
        s.detector.loads.load(Ordering::Acquire) == loads + 1
    });
    detector.set_version("3");
    sim.rt().set_detector(detector.factory());
    while !sim.shared.cam(0).has_pending() {
        sim.clock.set(sim.now() + 50 * MS);
        sim.frame(0, None);
        // No `settle`: it waits for a loaded model.
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(gate);
    sim.wait_for("a load or a run", |s| {
        s.detector.loads.load(Ordering::Acquire) == loads + 2 || s.detector.running() == 1
    });
    if sim.detector.running() == 1 {
        sim.clock.set(sim.now() + SEC);
    }
    sim.wait_for("model 3's load", |s| {
        s.detector.loads.load(Ordering::Acquire) == loads + 2
    });
    sim.run(sim.now() + SEC, 10 * MS, &quiet);
    let ran = detector.ran.lock().unwrap().clone();
    assert!(!ran.iter().any(|v| v == "2"), "{ran:?}");
    assert!(ran.iter().any(|v| v == "3"), "{ran:?}");
}

#[test]
fn a_job_handed_back_by_a_close_counts_as_closed_whatever_its_age() {
    // One worker whose runs take 5 s: a second ticket waits behind the first and grows older than 1 s.
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        cost_us: 5 * SEC,
        schedules: vec!["always-10"],
        ..SimOptions::default()
    });
    run_in_flight(&mut sim);
    let issued = sim.counters(0).tickets_issued;
    while sim.counters(0).tickets_issued == issued {
        sim.set_time(sim.now() + 50 * MS);
        sim.frame(0, None);
        sim.settle();
    }
    assert!(sim.shared.cam(0).has_pending());
    sim.set_time(sim.now() + 2 * SEC);
    // Closed with the job 2 s old; the worker hands it back when its run ends.
    sim.shared.close_queue();
    sim.set_time(sim.now() + 5 * SEC);
    sim.wait_for("the job handed back", |s| !s.shared.cam(0).has_pending());
    let c = sim.counters(0);
    assert_eq!((c.stale_routine, c.stale_urgent), (0, 0), "{c:?}");
    assert_tickets_accounted(&c);
}

#[test]
fn a_camera_removed_from_the_queue_leaves_other_cameras_stale_jobs_stale() {
    // One worker whose runs take 5 s: camera 0's run is in flight, and each camera has a job waiting.
    let mut sim = Sim::new(SimOptions {
        cameras: 2,
        workers: 1,
        cost_us: 5 * SEC,
        schedules: vec!["always-10", "always-10"],
        ..SimOptions::default()
    });
    run_in_flight(&mut sim);
    while !(sim.shared.cam(0).has_pending() && sim.shared.cam(1).has_pending()) {
        sim.set_time(sim.now() + 50 * MS);
        sim.frame(0, None);
        sim.frame(1, None);
        sim.settle();
    }
    // Camera 1 is retired with its job pending (as the outputs remove a camera); the queue counts that job as closed.
    let removed = sim.shared.queue.remove_camera(1);
    let Some(removed) = removed else {
        panic!("camera 1 had a pending job");
    };
    sim.shared
        .discard_job(&sim.shared.cam(1), removed.job, Discard::Closed);
    assert_eq!(sim.shared.queue.stats().closed, 1);
    // Camera 0's job grows older than 1 s while the run goes on; the worker hands it back as stale when it ends.
    sim.set_time(sim.now() + 2 * SEC);
    sim.set_time(sim.now() + 5 * SEC);
    sim.wait_for("camera 0's job handed back", |s| {
        !s.shared.cam(0).has_pending()
    });
    let c = sim.counters(0);
    assert_eq!((c.stale_routine, c.stale_urgent), (1, 0), "{c:?}");
    assert_tickets_accounted(&c);
}

#[test]
fn a_refused_picture_is_logged_once_per_run_of_failures() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.run(T0 + SEC, 10 * MS, &quiet);
    let logs = sim.shared.cam(0).counters.logs.load(Ordering::Acquire);
    sim.shared.refuse_pictures.store(true, Ordering::Release);
    sim.run(sim.now() + SEC, 10 * MS, &quiet);
    let c = sim.counters(0);
    assert_eq!(c.picture_errors, 20, "{c:?}");
    let logged = sim.shared.cam(0).counters.logs.load(Ordering::Acquire) - logs;
    assert_eq!(logged, 1);
}

/// One camera, one worker whose runs take `cost`; a run in flight and a second ticket waiting behind it.
fn run_and_ticket_waiting(cost: Us) -> Sim {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        cost_us: cost,
        schedules: vec!["always-10"],
        ..SimOptions::default()
    });
    run_in_flight(&mut sim);
    let issued = sim.counters(0).tickets_issued;
    while sim.counters(0).tickets_issued == issued {
        sim.set_time(sim.now() + 50 * MS);
        sim.frame(0, None);
        sim.settle();
    }
    assert!(sim.shared.cam(0).has_pending());
    sim
}

/// A failed detector's retry is held inside the factory across shutdown, then let go (to load when `loads`, to fail
/// again otherwise): the worker it leaves detached changes nothing once shutdown has returned.
fn a_detached_retry_after_shutdown(loads: bool) {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        load_fails: true,
        ..SimOptions::default()
    });
    sim.wait_for("failed", |s| s.state(0) == AnalysisState::Failed);
    sim.settle();
    let detector = Arc::clone(&sim.detector);
    let gate = detector.load_gate.lock().unwrap();
    let before = detector.loads.load(Ordering::Acquire);
    detector.load_fails.store(!loads, Ordering::Release);
    sim.set_time(T0 + 61 * SEC);
    sim.wait_for("a retry", |s| {
        s.detector.loads.load(Ordering::Acquire) == before + 1
    });
    let report = sim.shutdown();
    assert_eq!(report.threads_left, 1, "{report:?}");
    let shared = Arc::clone(&sim.shared);
    let read = || {
        let det = shared.lock_det();
        let cam0 = shared.cam(0);
        let health = cam0.lock_health();
        (
            det.failed,
            det.retrying,
            det.retry_at_us,
            det.model.clone(),
            shared.det_failed.load(Ordering::Acquire),
            shared.model_loaded.load(Ordering::Acquire),
            health.state(),
            health.since_us(),
            shared.cam(0).restart.load(Ordering::Acquire),
        )
    };
    let after_shutdown = read();
    assert!(after_shutdown.0);
    drop(gate);
    sim.wait_for("the detached worker gone", |s| {
        s.shared.workers_done.load(Ordering::Acquire) == 1
    });
    assert_eq!(read(), after_shutdown);
}

#[test]
fn a_retry_that_loads_after_shutdown_changes_nothing() {
    a_detached_retry_after_shutdown(true);
}

#[test]
fn a_retry_that_fails_after_shutdown_changes_nothing() {
    a_detached_retry_after_shutdown(false);
}

#[test]
fn shutdown_keeps_its_budget_while_a_sink_holds_a_camera() {
    let mut sim = run_and_ticket_waiting(5 * SEC);
    // The camera thread's next sink call blocks for 2 s holding the camera's lock, with a ticket in the queue.
    sim.sink.block_next_ms.store(2_000, Ordering::Release);
    sim.clock.set(sim.now() + 50 * MS);
    sim.frame(0, None);
    sim.wait_for("the sink blocking", |s| {
        s.sink.blocking.load(Ordering::Acquire)
    });
    let report = sim.shutdown();
    assert!(report.elapsed < Duration::from_secs(1), "{report:?}");
    assert_eq!(report.cameras_not_ended, 1);
}

#[test]
fn a_run_finishing_after_shutdown_reaches_no_step() {
    let mut sim = run_and_ticket_waiting(5 * SEC);
    // The sink holds the camera's lock past shutdown's budget, so the camera's step is never closed; the run in
    // flight returns at shutdown and waits for that lock.
    sim.sink.block_next_ms.store(2_000, Ordering::Release);
    sim.clock.set(sim.now() + 50 * MS);
    sim.frame(0, None);
    sim.wait_for("the sink blocking", |s| {
        s.sink.blocking.load(Ordering::Acquire)
    });
    let completed = sim.counters(0).tickets_completed;
    let report = sim.shutdown();
    assert_eq!(report.cameras_not_ended, 1, "{report:?}");
    sim.wait_for("the detached worker gone", |s| {
        s.shared.workers_done.load(Ordering::Acquire) == 1
    });
    assert_eq!(sim.counters(0).tickets_completed, completed);
}

#[test]
fn a_run_failing_after_shutdown_is_ignored() {
    let mut sim = run_and_ticket_waiting(100 * MS);
    // Two runs fail in a row; the third, in flight at shutdown, fails after it and would be the third in a row.
    sim.detector.fail_at_end.store(3, Ordering::Release);
    for left in [2, 1] {
        sim.set_time(sim.now() + 100 * MS);
        sim.wait_for("a failed run", |s| {
            s.detector.fail_at_end.load(Ordering::Acquire) == left
        });
        if sim.detector.running() == 0 {
            run_in_flight(&mut sim);
        }
    }
    assert_eq!(sim.detector.running(), 1);
    assert_eq!(sim.state(0), AnalysisState::Running);
    let report = sim.runtime.take().unwrap().shutdown();
    assert_eq!(report.threads_left, 1, "{report:?}");
    sim.detector.release_all();
    sim.wait_for("the last run failed", |s| {
        s.detector.fail_at_end.load(Ordering::Acquire) == 0
    });
    std::thread::sleep(Duration::from_millis(50));
    assert!(!sim.shared.det_failed.load(Ordering::Acquire));
}

#[test]
fn a_camera_thread_left_in_a_decode_at_shutdown_changes_nothing_when_the_decode_returns() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    sim.run(T0 + 3 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.state(0), AnalysisState::Running);
    // The thread stops in a decode while the video keeps coming: behind.
    sim.decoders[0].hang(true);
    sim.hung[0] = true;
    sim.run(sim.now() + 3 * SEC, 10 * MS, &quiet);
    sim.wait_for("behind", |s| s.state(0) == AnalysisState::Behind);
    // Behind follows the clock and the bus, so it can come before the thread has begun the decode.
    sim.wait_for_decode_parked(0);
    let report = sim.shutdown();
    assert_eq!(report.threads_left, 1, "{report:?}");
    let cam = sim.shared.cam(0);
    let before = cam.lock_health().state();
    // Long after the last arrival: a refresh now would find the camera running again.
    sim.clock.set(sim.now() + 10 * SEC);
    let decodes = sim.decoders[0].decodes.load(Ordering::Relaxed);
    sim.decoders[0].hang(false);
    sim.hung[0] = false;
    sim.wait_for("the decode to return", |s| {
        s.decoders[0].decodes.load(Ordering::Relaxed) > decodes
    });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(cam.lock_health().state(), before);
}

/// A stills cadence change goes to the running step in place: an open track and an open incident stay open, no
/// track ends, and off stops the stills while the person is still there.
#[test]
fn a_stills_cadence_change_keeps_the_open_track_and_incident() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 2,
        ..SimOptions::default()
    });
    sim.run(T0 + 6 * SEC, 10 * MS, &busy_all);
    let ended = |sim: &Sim| {
        sim.sink
            .log(0)
            .tracks
            .values()
            .filter(|t| t.ended > 0)
            .count()
    };
    let (tracks, incidents, previews) = {
        let log = sim.sink.log(0);
        (log.open_tracks(), log.open_incidents(), log.previews_due)
    };
    assert_eq!((tracks, incidents), (1, 1));
    assert!(previews > 0);
    sim.rt()
        .set_preview(
            "cam0",
            Some(PreviewPolicy {
                quiet_us: 60 * SEC,
                busy_us: 200 * MS,
            }),
        )
        .unwrap();
    sim.run(T0 + 8 * SEC, 10 * MS, &busy_all);
    let previews_on = {
        let log = sim.sink.log(0);
        assert_eq!((log.open_tracks(), log.open_incidents()), (1, 1));
        log.previews_due
    };
    assert!(previews_on > previews, "busy stills go on at the busy rate");
    assert_eq!(ended(&sim), 0);
    // Off: no more stills, while the track and incident go on.
    sim.rt().set_preview("cam0", None).unwrap();
    sim.run(T0 + 10 * SEC, 10 * MS, &busy_all);
    {
        let log = sim.sink.log(0);
        assert_eq!((log.open_tracks(), log.open_incidents()), (1, 1));
        assert_eq!(log.previews_due, previews_on);
    }
    assert_eq!(ended(&sim), 0);
    assert!(matches!(
        sim.rt().set_preview("nope", None),
        Err(RuntimeError::UnknownCamera(_))
    ));
    sim.shutdown();
    assert_lifecycle_complete(&sim);
}

/// With nothing to do no thread looks around for work, so each is woken by what it waits for: a picture and its
/// detector run come through at once, and so does the stop.
#[test]
fn idle_threads_are_told_of_a_picture_and_of_the_stop() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        cost_us: 0,
        ..SimOptions::default()
    });
    sim.settle();
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    sim.frame(0, Some(Rect::new(0.4, 0.4, 0.1, 0.2).unwrap()));
    sim.wait_for("the detector's run", |sim| {
        sim.counters(0).tickets_completed == 1
    });
    assert!(started.elapsed() < Duration::from_millis(500));
    std::thread::sleep(Duration::from_millis(100));
    let report = sim.shutdown();
    assert_eq!(report.threads_left, 0);
    assert!(
        report.elapsed < Duration::from_millis(200),
        "{:?}",
        report.elapsed
    );
}
