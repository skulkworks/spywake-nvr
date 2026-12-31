//! Plain motion: what a motion incident records and notifies with the defaults and with `motion_records`, and
//! motion kept while the detector is down.

use sw_analysis_store::StoreReader;

use super::*;
use crate::outputs::Limits;

/// A bright box swaying between two places every 500 ms from `start_us` for `len_us`, then gone: a branch in the
/// wind, plain motion for as long as it lasts.
fn sweep(t: Us, start_us: Us, len_us: Us) -> Option<Rect> {
    if t < start_us || t > start_us + len_us {
        return None;
    }
    let x = if ((t - start_us) / (500 * MS)) % 2 == 0 {
        0.3
    } else {
        0.36
    };
    Rect::new(x, 0.4, 0.08, 0.2).ok()
}

/// One camera with the real outputs and a detector that recognises nothing, so every change in the picture is
/// plain motion.
fn blind_sim() -> Sim {
    let sim = Sim::new(SimOptions {
        cameras: 1,
        outputs: Some(Limits::default()),
        ..SimOptions::default()
    });
    sim.detector.blind.store(true, Ordering::Release);
    sim
}

fn stored_motion(reader: &StoreReader, id: Uuid) -> sw_analysis_store::IncidentRow {
    reader
        .incident(id)
        .unwrap()
        .unwrap_or_else(|| panic!("motion incident {id} not stored"))
        .row
}

/// Motion that records, end to end through the recording cues and the real outputs: with the defaults a camera's plain
/// motion (a 20 s sway, and a 12-minute one split at the 10-minute cap) is published as motion incidents, each with a
/// stored snapshot its end names, and never starts a recording or a notice; with `motion_records` on, the same
/// motion starts a recording; a flicker under 2 s is never published and leaves nothing stored.
#[test]
fn plain_motion_records_and_notifies_nothing_with_the_defaults_and_records_with_motion_records() {
    let mut sim = blind_sim();
    let cues = sim.rt().cues(&sim.ids[0]).unwrap();
    sim.run(T0 + 90 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 5 * SEC, 20 * SEC))
    });
    sim.run(T0 + 900 * SEC, 250 * MS, &|_, t| {
        Ok(sweep(t, T0 + 100 * SEC, 720 * SEC))
    });
    {
        let log = sim.sink.log(0);
        assert!(
            log.tracks.is_empty() && log.incidents.is_empty(),
            "no object"
        );
        assert!(
            log.cues.is_empty(),
            "plain motion cued a recording: {:?}",
            log.cues
        );
        assert_eq!(
            log.motions.len(),
            3,
            "20 s, then 10 min and 2 min: {:?}",
            log.motions
        );
        assert!(
            log.motions.iter().all(|m| m.detector_ran),
            "the detector looked at every one"
        );
        assert!(log.snapshot_asks >= 3, "each asked for a snapshot");
    }
    assert_eq!(*cues.borrow(), CueState::default());

    // `motion_records` on: the same motion starts a recording once it has lasted 2 s, and ends it with the interval.
    let mut on = incident_settings(10 * SEC);
    on.motion_records = true;
    sim.rt().set_incident_settings(&sim.ids[0], on).unwrap();
    sim.run(T0 + 980 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 910 * SEC, 10 * SEC))
    });
    // The recording asked for is the incident's advertised range: from its start (activity start less the pre-roll)
    // to its end (activity end plus the post-roll), not from the cue's time.
    let recorded = {
        let log = sim.sink.log(0);
        assert_eq!(log.cues.len(), 2, "{:?}", log.cues);
        assert!(
            matches!(log.cues[0], RecordingCue::Start { at_us, .. } if at_us >= T0 + 912 * SEC)
        );
        let m = log.motions.last().expect("published").clone();
        assert!(m.activity_start_us >= T0 + 910 * SEC, "{m:?}");
        assert_eq!(
            log.cues,
            vec![
                RecordingCue::Start {
                    at_us: m.activity_start_us + 2 * SEC,
                    from_us: m.start_us
                },
                RecordingCue::End {
                    at_us: m.activity_end_us + 3 * SEC,
                    until_us: m.end_us.expect("ended")
                },
            ]
        );
        m
    };
    let cue = *cues.borrow();
    assert_eq!(
        (cue.active, cue.starts, cue.from_us, cue.until_us),
        (false, 1, Some(recorded.start_us), recorded.end_us)
    );
    assert_eq!(cue.from_after(0), Some(recorded.start_us));

    // A flicker shorter than 2 s: asked for, never published, nothing of it stored.
    sim.run(T0 + 1_060 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 1_000 * SEC, 1_200 * MS))
    });
    let (motions, dropped) = {
        let log = sim.sink.log(0);
        assert_eq!(log.motions_dropped.len(), 1, "{:?}", log.motions_dropped);
        (log.motions.clone(), log.motions_dropped.clone())
    };

    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    assert!(
        out.notices().is_empty(),
        "plain motion notified: {:?}",
        out.notices()
    );
    let stats = out.outputs.stats();
    assert!(stats.snapshots_unwanted >= 1, "{stats:?}");
    assert_eq!(stats.snapshots_dropped, 0, "{stats:?}");
    assert_published(&out, &motions, true);
    let reader = out.reader();
    let published = out.published();
    for id in dropped {
        assert!(reader.incident(id).unwrap().is_none());
        assert!(published.iter().all(|(p, _)| *p != id));
    }
}

/// Every motion incident in `motions` is stored as a motion incident with a snapshot and `detector_ran` as `ran`, and
/// published once, as ended, naming that snapshot (framed by the motion) and carrying the same marker.
fn assert_published(out: &outputs::SimOutputs, motions: &[sw_incident::IncidentState], ran: bool) {
    let reader = out.reader();
    let published = out.published();
    for m in motions {
        let row = stored_motion(&reader, m.id);
        assert_eq!(row.kind, "motion");
        assert_eq!(row.detector_ran, Some(ran), "motion incident {}", m.id);
        let snapshot = row
            .snapshot
            .unwrap_or_else(|| panic!("motion incident {} has no snapshot", m.id));
        let ends: Vec<_> = published
            .iter()
            .filter(|(id, _)| *id == m.id)
            .map(|(_, c)| c)
            .collect();
        assert_eq!(ends.len(), 1, "{ends:?}");
        match ends[0] {
            sw_control::AnalysisChange::IncidentEnd { incident, .. } => {
                let named = incident
                    .snapshot
                    .as_ref()
                    .expect("the end names a snapshot");
                assert_eq!(named.id.as_str(), snapshot.hyphenated().to_string());
                assert!(named.subject.is_some(), "framed by the motion");
                assert_eq!(incident.detector_ran, Some(ran));
            }
            other => panic!("{other:?}"),
        }
    }
}

/// One camera with the real outputs whose detector is down from the start (its load fails, or its runs do).
fn down_sim(load_fails: bool, workers: usize) -> Sim {
    Sim::new(SimOptions {
        cameras: 1,
        workers,
        load_fails,
        outputs: Some(Limits::default()),
        ..SimOptions::default()
    })
}

/// While the detector is down the camera stays `failed` and nothing runs, but its motion is watched: a 20 s sway is a
/// motion incident marked `detector_ran: false`, with a snapshot, and no recording or notice.
fn assert_motion_while_down(mut sim: Sim, what: &str) {
    let pictures = sim.counters(0).pictures;
    let runs = sim.detector.runs.load(Ordering::Acquire);
    // The motion's trail outlasts the box by a while: the interval closes well before 90 s.
    sim.run(T0 + 90 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 5 * SEC, 20 * SEC))
    });
    assert_eq!(sim.state(0), AnalysisState::Failed, "{what}");
    assert_eq!(
        sim.detector.runs.load(Ordering::Acquire),
        runs,
        "{what}: ran while down"
    );
    assert!(
        sim.counters(0).pictures > pictures + 500,
        "{what}: pictures not watched"
    );
    let motions = {
        let log = sim.sink.log(0);
        assert!(log.tracks.is_empty() && log.incidents.is_empty(), "{what}");
        assert!(log.cues.is_empty(), "{what}: {:?}", log.cues);
        assert_eq!(log.motions.len(), 1, "{what}: {:?}", log.motions);
        assert!(!log.motions[0].detector_ran, "{what}");
        log.motions.clone()
    };
    assert_tickets_accounted(&sim.counters(0));
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    assert!(out.notices().is_empty(), "{what}: {:?}", out.notices());
    assert_published(&out, &motions, false);
}

/// No model loads (none installed, or one that fails to load): motion is watched and published, marked.
#[test]
fn motion_is_published_while_the_detector_never_loads() {
    let sim = down_sim(true, 2);
    sim.wait_for("failed", |s| s.state(0) == AnalysisState::Failed);
    assert_motion_while_down(sim, "load fails");
}

/// Every run fails (a Core ML error at run time): three in a row fail the detector, and its retries fail the same way.
#[test]
fn motion_is_published_while_every_detector_run_fails() {
    let mut sim = down_sim(false, 2);
    sim.detector.fail_runs.store(u32::MAX, Ordering::Release);
    sim.run(T0 + 2 * SEC, 50 * MS, &|_, _| Ok(None));
    assert_eq!(sim.state(0), AnalysisState::Failed);
    assert_motion_while_down(sim, "runs fail");
}

/// A run that panics fails the detector at once, as a broken detector, instead of stopping its worker: motion goes on,
/// and the retry a minute later loads a detector that runs again.
#[test]
fn a_detector_that_panics_fails_and_motion_goes_on() {
    let mut sim = down_sim(false, 1);
    sim.detector.panic_runs.store(u32::MAX, Ordering::Release);
    sim.run(T0 + 2 * SEC, 50 * MS, &|_, _| Ok(None));
    assert_eq!(sim.state(0), AnalysisState::Failed);
    assert!(sim.counters(0).detector_errors >= 1);
    let mut sim = {
        let runs = sim.detector.runs.load(Ordering::Acquire);
        sim.run(T0 + 90 * SEC, 50 * MS, &|_, t| {
            Ok(sweep(t, T0 + 5 * SEC, 20 * SEC))
        });
        assert_eq!(sim.state(0), AnalysisState::Failed);
        assert_eq!(sim.detector.runs.load(Ordering::Acquire), runs);
        sim
    };
    let motions = sim.sink.log(0).motions.clone();
    assert_eq!(motions.len(), 1, "{motions:?}");
    assert!(!motions[0].detector_ran);
    // The worker lives on: a retry loads again (the one at about 60 s panicked at its first run too; the next is
    // at about 120 s), and the detector runs.
    sim.detector.panic_runs.store(0, Ordering::Release);
    sim.detector.blind.store(true, Ordering::Release);
    let runs = sim.detector.runs.load(Ordering::Acquire);
    sim.run(T0 + 130 * SEC, 50 * MS, &|_, _| Ok(None));
    assert_eq!(sim.state(0), AnalysisState::Running);
    assert!(sim.detector.runs.load(Ordering::Acquire) > runs);
    let motions = sim.sink.log(0).motions.clone();
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    assert_published(&out, &motions, false);
}

/// A detector that fails while motion runs ends what it found, not the motion: a 5 s sway with
/// `motion_records` on, the detector panicking 3 s in, is one motion incident across the failure, with its snapshot
/// and one recording, its end after the failure. Motion that starts after the failure is published too, marked.
#[test]
fn a_detector_failure_mid_motion_keeps_the_interval_its_snapshot_and_its_recording() {
    let mut sim = blind_sim();
    let mut on = incident_settings(10 * SEC);
    on.motion_records = true;
    sim.rt().set_incident_settings(&sim.ids[0], on).unwrap();
    let first = |_: usize, t: Us| Ok(sweep(t, T0 + 5 * SEC, 5 * SEC));
    sim.run(T0 + 8 * SEC, 50 * MS, &first);
    assert_eq!(sim.state(0), AnalysisState::Running);
    assert!(
        matches!(
            sim.sink.log(0).cues.as_slice(),
            [RecordingCue::Start { .. }]
        ),
        "recording before the failure: {:?}",
        sim.sink.log(0).cues
    );
    sim.detector.panic_runs.store(u32::MAX, Ordering::Release);
    sim.run(T0 + 40 * SEC, 50 * MS, &first);
    assert_eq!(sim.state(0), AnalysisState::Failed);
    let across = {
        let log = sim.sink.log(0);
        assert!(log.motions_dropped.is_empty(), "{:?}", log.motions_dropped);
        assert_eq!(
            log.motions.len(),
            1,
            "one incident across the failure: {:?}",
            log.motions
        );
        let m = &log.motions[0];
        assert!(
            m.activity_start_us <= T0 + 6 * SEC && m.activity_end_us >= T0 + 10 * SEC,
            "{m:?}"
        );
        assert!(m.detector_ran, "runs looked at it before the failure");
        assert!(
            matches!(
                log.cues.as_slice(),
                [RecordingCue::Start { .. }, RecordingCue::End { at_us, .. }] if *at_us >= T0 + 10 * SEC
            ),
            "one recording through the failure: {:?}",
            log.cues
        );
        log.motions.clone()
    };

    sim.run(T0 + 80 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 45 * SEC, 5 * SEC))
    });
    assert_eq!(sim.state(0), AnalysisState::Failed);
    let after = {
        let log = sim.sink.log(0);
        assert_eq!(log.motions.len(), 2, "{:?}", log.motions);
        assert!(!log.motions[1].detector_ran);
        assert_eq!(log.cues.len(), 4, "{:?}", log.cues);
        vec![log.motions[1].clone()]
    };
    assert_tickets_accounted(&sim.counters(0));
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    assert_published(&out, &across, true);
    assert_published(&out, &after, false);
}

/// Runs dropped under load: a detector so slow that no run looks at a picture of the interval while it lasts. The
/// camera is not failed (the detector runs, late), and the motion incident says no detector looked.
#[test]
fn motion_no_run_looked_at_is_marked_although_the_detector_runs() {
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        workers: 1,
        cost_us: 15 * SEC,
        outputs: Some(Limits::default()),
        ..SimOptions::default()
    });
    sim.detector.blind.store(true, Ordering::Release);
    sim.run(T0 + 40 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 3 * SEC, 5 * SEC))
    });
    assert_eq!(sim.state(0), AnalysisState::Running);
    let c = sim.counters(0);
    assert!(
        c.tickets_merged + c.tickets_discarded > 10,
        "runs were dropped: {c:?}"
    );
    let motions = {
        let log = sim.sink.log(0);
        assert_eq!(log.motions.len(), 1, "{:?}", log.motions);
        assert!(!log.motions[0].detector_ran);
        log.motions.clone()
    };
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    assert_published(&out, &motions, false);
}

/// A detector that comes back while motion runs: the decoder never stopped, so the camera is analysed from its next
/// picture, and the person it now sees opens an object incident by the usual rules; the motion interval it overlaps
/// is not published, and its held snapshot is let go.
#[test]
fn a_detector_that_comes_back_mid_motion_follows_the_object_after_motion_rule() {
    let mut sim = down_sim(true, 2);
    sim.wait_for("failed", |s| s.state(0) == AnalysisState::Failed);
    let walk = |_: usize, t: Us| Ok(walker(t, T0 + 50 * SEC, 30 * SEC, 1_000 * SEC));
    sim.run(T0 + 55 * SEC, 50 * MS, &walk);
    assert_eq!(sim.state(0), AnalysisState::Failed);
    sim.detector.load_fails.store(false, Ordering::Release);
    let waiting_key = sim.counters(0).waiting_key;
    sim.run(T0 + 61 * SEC, 50 * MS, &walk);
    // The retry loads on a worker thread in real time, after the clock passes it: the camera is analysed from the first
    // picture after the load, so the pictures go on until it has.
    sim.wait_for("the retry's load", |s| {
        s.shared.model_loaded.load(Ordering::Acquire)
    });
    sim.run(sim.now() + SEC, 50 * MS, &walk);
    assert_eq!(sim.state(0), AnalysisState::Running);
    assert_eq!(
        sim.counters(0).waiting_key,
        waiting_key,
        "the decoder kept going"
    );
    sim.run(T0 + 120 * SEC, 50 * MS, &walk);
    let (object, dropped) = {
        let log = sim.sink.log(0);
        assert!(log.motions.is_empty(), "{:?}", log.motions);
        assert_eq!(log.motions_dropped.len(), 1, "{:?}", log.motions_dropped);
        assert_eq!(log.incidents.len(), 1, "{:?}", log.incidents);
        let (&id, i) = log.incidents.iter().next().unwrap();
        assert_eq!((i.opened, i.closed), (1, 1));
        (id, log.motions_dropped[0])
    };
    sim.shutdown();
    let out = sim.out.take().unwrap();
    out.outputs.shutdown();
    let reader = out.reader();
    let row = reader.incident(object).unwrap().unwrap().row;
    assert_eq!(row.kind, "object");
    assert_eq!(row.detector_ran, Some(true));
    assert!(reader.incident(dropped).unwrap().is_none());
    assert!(out.outputs.stats().snapshots_unwanted >= 1);
}

/// Analysis paused for the camera by setting: nothing is watched, motion included (the owner turned the camera's
/// analysis off; health says `paused`).
#[test]
fn a_paused_camera_watches_no_motion() {
    let mut sim = blind_sim();
    sim.rt().set_enabled(&sim.ids[0], false).unwrap();
    sim.run(T0 + 40 * SEC, 50 * MS, &|_, t| {
        Ok(sweep(t, T0 + 5 * SEC, 20 * SEC))
    });
    assert_eq!(sim.state(0), AnalysisState::Paused);
    assert_eq!(sim.counters(0).pictures, 0);
    let log = sim.sink.log(0);
    assert!(log.motions.is_empty() && log.motions_dropped.is_empty());
}
