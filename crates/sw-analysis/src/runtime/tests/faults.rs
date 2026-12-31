//! Faults at the edges: a detector that does not load, a decoder that cannot be made or fails, a decoder with no
//! picture to give, and unreadable reads.

use super::*;

fn quiet(_: usize, _: Us) -> Result<Option<Rect>, ()> {
    Ok(None)
}

#[test]
fn a_detector_that_fails_to_load_at_start_is_retried_every_minute() {
    let mut sim = Sim::new(SimOptions {
        cameras: 3,
        load_fails: true,
        ..SimOptions::default()
    });
    sim.wait_for("failed", |s| {
        (0..3).all(|c| s.state(c) == AnalysisState::Failed)
    });
    sim.settle();
    assert_eq!(sim.health(0).model, None);
    let loads = sim.detector.loads.load(Ordering::Acquire);
    sim.run(T0 + 59 * SEC, 50 * MS, &quiet);
    assert_eq!(
        sim.detector.loads.load(Ordering::Acquire),
        loads,
        "retried early"
    );
    assert_eq!(sim.detector.runs.load(Ordering::Acquire), 0);
    for camera in 0..3 {
        // Its pictures are still watched for motion; every ticket is let go unrun.
        let c = sim.counters(camera);
        assert!(c.pictures > 0);
        assert_eq!(c.tickets_completed, 0);
        assert_eq!(c.tickets_discarded, c.tickets_issued, "{c:?}");
        assert_eq!(sim.state(camera), AnalysisState::Failed);
    }
    // The retry a minute after the failure fails too; the next one, a minute later, loads.
    sim.set_time(T0 + 61 * SEC);
    sim.wait_for("a retry", |s| {
        s.detector.loads.load(Ordering::Acquire) == loads + 1
    });
    assert_eq!(sim.state(0), AnalysisState::Failed);
    sim.detector.load_fails.store(false, Ordering::Release);
    sim.run(T0 + 120 * SEC, 50 * MS, &quiet);
    assert_eq!(sim.detector.loads.load(Ordering::Acquire), loads + 1);
    sim.set_time(T0 + 122 * SEC);
    sim.wait_for("loaded", |s| s.health(0).model.is_some());
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    for camera in 0..3 {
        assert_eq!(sim.state(camera), AnalysisState::Running, "camera {camera}");
    }
    assert!(sim.detector.runs.load(Ordering::Acquire) > 0);
}

/// A retry whose loaded detector panics when asked for its model: a load error like any other,
/// so the one worker lives on, its claim on the retry is cleared, and the retry a minute later loads.
#[test]
fn a_retry_whose_model_panics_is_a_load_error_and_the_worker_lives_on() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        load_fails: true,
        ..SimOptions::default()
    });
    sim.wait_for("failed", |s| s.state(0) == AnalysisState::Failed);
    let loads = sim.detector.loads.load(Ordering::Acquire);
    sim.detector.load_fails.store(false, Ordering::Release);
    sim.detector.panic_model.store(1, Ordering::Release);
    sim.run(T0 + 60 * SEC, 50 * MS, &quiet);
    sim.set_time(T0 + 61 * SEC);
    sim.wait_for("the retry", |s| {
        s.detector.loads.load(Ordering::Acquire) == loads + 1
            && s.detector.panic_model.load(Ordering::Acquire) == 0
    });
    sim.settle();
    assert_eq!(sim.state(0), AnalysisState::Failed);
    assert_eq!(sim.health(0).model, None);
    sim.run(T0 + 120 * SEC, 50 * MS, &quiet);
    sim.set_time(T0 + 122 * SEC);
    sim.wait_for("loaded", |s| s.health(0).model.is_some());
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.state(0), AnalysisState::Running);
    assert_eq!(sim.detector.loads.load(Ordering::Acquire), loads + 2);
    assert!(sim.detector.runs.load(Ordering::Acquire) > 0);
}

#[test]
fn a_decoder_that_cannot_be_made_is_retried_every_minute() {
    let mut sim = Sim::new(SimOptions {
        cameras: 2,
        ..SimOptions::default()
    });
    sim.decoders[0].factory_fails.store(true, Ordering::Release);
    sim.run(T0 + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.state(0), AnalysisState::Failed);
    assert_eq!(sim.state(1), AnalysisState::Running);
    assert_eq!(sim.counters(0).pictures, 0);
    let cam0 = sim.shared.cam(0);
    let logs = &cam0.counters.logs;
    assert_eq!(logs.load(Ordering::Acquire), 1, "logged once");
    sim.decoders[0]
        .factory_fails
        .store(false, Ordering::Release);
    sim.run(T0 + 59 * SEC, 50 * MS, &quiet);
    assert_eq!(
        sim.decoders[0].made.load(Ordering::Acquire),
        0,
        "retried early"
    );
    assert_eq!(sim.state(0), AnalysisState::Failed);
    // The first try was at the first picture, T0; the next is a minute later.
    sim.run(T0 + 62 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.decoders[0].made.load(Ordering::Acquire), 1);
    assert_eq!(sim.state(0), AnalysisState::Running);
    assert!(sim.counters(0).pictures > 0);
}

#[test]
fn need_key_decode_errors_and_an_empty_pool_are_counted() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    // Twenty pictures a second, a key every twenty: each second starts with a key.
    sim.run(T0 + SEC, 10 * MS, &quiet);
    let start = sim.counters(0);
    assert_eq!(start.pictures, 20);
    let shared = Arc::clone(&sim.shared);
    let logs = || shared.cam(0).counters.logs.load(Ordering::Acquire);
    let logs_before = logs();

    // NeedKey on the second's key: it and the 19 deltas after it wait for the next key.
    sim.decoders[0]
        .script
        .lock()
        .unwrap()
        .push_back(Scripted::NeedKey);
    sim.run(T0 + 2 * SEC, 10 * MS, &quiet);
    let c = sim.counters(0);
    assert_eq!(c.waiting_key - start.waiting_key, 20, "{c:?}");
    assert_eq!(c.pictures, start.pictures);
    sim.run(T0 + 3 * SEC, 10 * MS, &quiet);
    assert_eq!(sim.counters(0).pictures, start.pictures + 20);

    // A decode error on the key: counted and logged, the decoder reset, and the 19 deltas wait for a key.
    sim.decoders[0]
        .script
        .lock()
        .unwrap()
        .push_back(Scripted::Error);
    let before = sim.counters(0);
    sim.run(T0 + 4 * SEC, 10 * MS, &quiet);
    let c = sim.counters(0);
    assert_eq!(c.decode_errors - before.decode_errors, 1, "{c:?}");
    assert_eq!(c.waiting_key - before.waiting_key, 19);
    assert_eq!(c.pictures, before.pictures);
    assert_eq!(logs() - logs_before, 1);

    // Three decodes with no picture to give (the pool is out): counted as skipped, and decoding goes on.
    {
        let mut script = sim.decoders[0].script.lock().unwrap();
        for _ in 0..3 {
            script.push_back(Scripted::PoolFull);
        }
    }
    let before = sim.counters(0);
    sim.run(T0 + 5 * SEC, 10 * MS, &quiet);
    let c = sim.counters(0);
    assert_eq!(c.skipped_pool - before.skipped_pool, 3, "{c:?}");
    assert_eq!(c.skipped_pictures() - before.skipped_pictures(), 3);
    assert_eq!(c.pictures - before.pictures, 17);
    assert_eq!(c.waiting_key, before.waiting_key);
    assert_eq!(sim.state(0), AnalysisState::Running);
}

/// A person standing in view of one camera with a key every `key_every` pictures (20 a second), whose decoder refuses
/// the picture after the first key past 6 s. Runs up to just before that picture.
fn standing_until_refusal(key_every: u64) -> Sim {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        schedules: vec!["steady-1"],
        ..SimOptions::default()
    });
    sim.key_every = key_every;
    let key_us = Us::try_from(key_every).unwrap() * 50 * MS;
    let refused = T0 + key_us * (6 * SEC / key_us + 1) + 50 * MS;
    sim.run(refused, 10 * MS, &standing);
    assert_eq!(sim.sink.log(0).open_tracks(), 1);
    sim.decoders[0]
        .script
        .lock()
        .unwrap()
        .push_back(Scripted::Error);
    sim
}

fn standing(_: usize, _: Us) -> Result<Option<Rect>, ()> {
    Ok(Rect::new(0.4, 0.4, 0.1, 0.3).ok())
}

#[test]
fn a_refused_unit_and_the_wait_for_a_key_keep_the_track() {
    // Keys every 3 s: no picture from the key's own to the next key's.
    let mut sim = standing_until_refusal(60);
    let refused = sim.now();
    let before = sim.counters(0);
    sim.run(refused + 2_500 * MS, 10 * MS, &standing);
    let c = sim.counters(0);
    assert_eq!(c.decode_errors - before.decode_errors, 1);
    assert_eq!(c.pictures, before.pictures);
    assert_eq!(c.stall_ticks, 0, "{c:?}");
    // Health is as ever: no picture for 2 s.
    sim.wait_for("waiting", |s| s.state(0) == AnalysisState::Waiting);

    sim.run(refused + 6 * SEC, 10 * MS, &standing);
    assert_eq!(sim.state(0), AnalysisState::Running);
    let c = sim.counters(0);
    assert!(c.pictures > before.pictures);
    assert_eq!(c.stall_ticks, 0, "{c:?}");
    let log = sim.sink.log(0);
    assert_eq!(log.tracks.len(), 1, "{:?}", log.tracks);
    assert_eq!(log.open_tracks(), 1);
    assert_eq!(log.ended_with(EndReason::SourceReset), 0);
    assert_eq!(log.ended_with(EndReason::Stalled), 0);
}

#[test]
fn a_loss_past_the_limit_stalls_the_camera() {
    // Keys every 15 s: the wait for one outlasts the 10 s carried.
    let mut sim = standing_until_refusal(300);
    let refused = sim.now();
    // The last picture was 50 ms before.
    sim.run(refused + 9_900 * MS, 10 * MS, &standing);
    assert_eq!(sim.counters(0).stall_ticks, 0);
    assert_eq!(sim.sink.log(0).open_tracks(), 1);
    sim.run(refused + 10_500 * MS, 10 * MS, &standing);
    sim.wait_for("the stall", |s| s.counters(0).stall_ticks >= 1);
    assert_eq!(sim.sink.log(0).ended_with(EndReason::Stalled), 1);
    sim.run(refused + 18 * SEC, 10 * MS, &standing);
    let log = sim.sink.log(0);
    assert_eq!(log.tracks.len(), 2, "a new track after it");
    assert_eq!(log.open_tracks(), 1);
}

/// A unit is refused and then the camera sends nothing: the gap is a silence, not a loss, so it stalls as soon as
/// the camera has sent nothing for 2 s, not 10 s after the last picture.
#[test]
fn a_silence_right_after_a_refused_unit_stalls_at_two_seconds() {
    let mut sim = standing_until_refusal(60);
    let refused = sim.now();
    // The refused unit, then nothing from the camera.
    sim.run(refused + 10 * MS, 10 * MS, &standing);
    assert_eq!(sim.counters(0).decode_errors, 1);
    sim.run(refused + 1_900 * MS, 10 * MS, &|_, _| Err(()));
    assert_eq!(sim.counters(0).stall_ticks, 0);
    sim.run(refused + 3 * SEC, 10 * MS, &|_, _| Err(()));
    sim.wait_for("the stall", |s| s.counters(0).stall_ticks >= 1);
    assert_eq!(sim.sink.log(0).ended_with(EndReason::Stalled), 1);
}

#[test]
fn a_source_break_during_a_loss_stalls_at_two_seconds() {
    let mut sim = standing_until_refusal(60);
    let refused = sim.now();
    sim.run(refused + 500 * MS, 10 * MS, &standing);
    sim.buses[0].discontinuity();
    sim.published[0] += 1;
    sim.settle();
    sim.run(refused + 1_900 * MS, 10 * MS, &standing);
    assert_eq!(sim.counters(0).stall_ticks, 0);
    sim.run(refused + 2_300 * MS, 10 * MS, &standing);
    sim.wait_for("the stall", |s| s.counters(0).stall_ticks >= 1);
    assert_eq!(sim.sink.log(0).ended_with(EndReason::Stalled), 1);
}

/// The camera stalls, and the first unit it sends again is refused: the silence is a break, so the step goes on being
/// ticked while the decoder waits for a key, and the motion background from before the silence is not carried.
#[test]
fn a_unit_refused_after_a_stall_does_not_make_the_silence_a_loss() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        schedules: vec!["steady-1"],
        ..SimOptions::default()
    });
    // Keys every 3 s of pictures.
    sim.key_every = 60;
    sim.run(T0 + 6 * SEC + 50 * MS, 10 * MS, &standing);
    let reference = sim.shared.cam(0).lock_slot().step.motion_reference();
    // Nothing from the camera for 3 s.
    sim.run(T0 + 9 * SEC, 10 * MS, &|_, _| Err(()));
    sim.wait_for("the stall", |s| s.counters(0).stall_ticks >= 1);
    assert_eq!(sim.sink.log(0).ended_with(EndReason::Stalled), 1);
    sim.decoders[0]
        .script
        .lock()
        .unwrap()
        .push_back(Scripted::Error);
    let before = sim.counters(0);
    sim.run(sim.now() + 50 * MS, 10 * MS, &standing);
    let ticks = sim.counters(0).stall_ticks;
    assert_eq!(sim.counters(0).decode_errors, before.decode_errors + 1);
    // 2 s more, the key still to come.
    sim.run(sim.now() + 2 * SEC, 10 * MS, &standing);
    assert_eq!(sim.counters(0).pictures, before.pictures);
    sim.wait_for("more stall ticks", |s| s.counters(0).stall_ticks > ticks);
    // The key, 6 s after the last picture.
    sim.run(sim.now() + 2 * SEC, 10 * MS, &standing);
    assert!(sim.counters(0).pictures > before.pictures);
    let after = sim.shared.cam(0).lock_slot().step.motion_reference();
    assert_ne!(after, reference, "the background was carried");
}

/// A unit is refused, then the camera is paused for 5 s. Its pictures come again before the thread has seen the
/// restart ([`Runtime::set_enabled`] sets `enabled` first): the motion background from before the pause is not carried
/// all the same.
#[test]
fn a_pause_after_a_refused_unit_does_not_carry_the_motion_background_across() {
    // Keys every 3 s of pictures.
    let mut sim = standing_until_refusal(60);
    let refused = sim.now();
    let reference = sim.shared.cam(0).lock_slot().step.motion_reference();
    sim.run(refused + 100 * MS, 10 * MS, &standing);
    assert_eq!(sim.counters(0).decode_errors, 1);
    let id = sim.ids[0].clone();
    sim.rt().set_enabled(&id, false).unwrap();
    sim.run(refused + 5 * SEC, 10 * MS, &standing);
    let before = sim.counters(0).pictures;
    // The first half of `set_enabled(true)`: the restart is not stored yet.
    sim.shared.cam(0).enabled.store(true, Ordering::Release);
    // The next key, 6 s after the last picture.
    sim.run(refused + 7 * SEC, 10 * MS, &standing);
    assert!(sim.counters(0).pictures > before);
    let after = sim.shared.cam(0).lock_slot().step.motion_reference();
    assert_ne!(after, reference, "the background was carried");
}

#[test]
fn unreadable_reads_are_logged_when_they_grow() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        ..SimOptions::default()
    });
    let logged = |sim: &Sim| sim.shared.unreadable_logs.load(Ordering::Acquire);
    sim.run(T0 + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(logged(&sim), 0);
    sim.unreadable.store(3, Ordering::Release);
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(logged(&sim), 1);
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(logged(&sim), 1, "no growth, no line");
    sim.unreadable.store(5, Ordering::Release);
    sim.run(sim.now() + 2 * SEC, 10 * MS, &quiet);
    assert_eq!(logged(&sim), 2);
}
