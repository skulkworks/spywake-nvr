//! A camera that detects by itself.

use super::*;
use crate::boxes::{Feed, HOLD_US, Moment, SeenBox};

/// What the camera says goes the detector's way: a track, an incident and its snapshot; no detector is loaded for it, and
/// one is once another camera needs it. When the camera stops saying what it sees, its track ends and its health says so,
/// and it goes on from where it speaks again.
#[test]
fn a_camera_that_detects_by_itself_needs_no_detector() {
    let boxes = Arc::new(CameraBoxes::default());
    let mut sim = Sim::new(SimOptions {
        cameras: 1,
        schedules: vec!["always-10"],
        boxes: Some(Arc::clone(&boxes)),
        ..SimOptions::default()
    });
    assert_eq!(sim.state(0), AnalysisState::Starting);
    boxes.set_feed(Feed::Working);
    let said = Arc::clone(&boxes);
    let scene = move |_: usize, t: Us| {
        let there = walker(t, T0 + 2 * SEC, 8 * SEC, 1_000 * SEC);
        let seen = there.map(|rect| SeenBox {
            id: Some(1),
            rect,
            confidence: 0.9,
            class: sw_geom::PERSON,
            holds_us: HOLD_US,
        });
        let moment = Moment {
            at_us: t,
            boxes: seen.into_iter().collect(),
        };
        said.push(moment, t);
        Ok(there)
    };
    sim.run(T0 + 30 * SEC, 10 * MS, &scene);
    sim.wait_for("the last picture", |sim| sim.counters(0).pictures >= 599);
    let h = sim.health(0);
    assert_eq!(
        (h.state, h.model, h.runs_per_s),
        (AnalysisState::Running, None, 0.0)
    );
    assert!(!sim.rt().detector_ready());
    assert_eq!(sim.rt().spare(), Ok(()), "nobody waits for a detector");
    {
        let log = sim.sink.log(0);
        assert_eq!((log.confirmed.len(), log.incidents.len()), (1, 1));
        assert!(log.snapshot_asks > 0);
        assert_eq!((log.open_tracks(), log.open_incidents()), (0, 0));
    }
    let c = sim.counters(0);
    assert_eq!(c.tickets_completed, c.tickets_issued);

    // Somebody is there when the camera falls silent.
    let start = sim.now();
    let said = Arc::clone(&boxes);
    let again = move |_: usize, t: Us| {
        let there = walker(t, start, 60 * SEC, 1_000 * SEC);
        let seen = there.map(|rect| SeenBox {
            id: Some(2),
            rect,
            confidence: 0.9,
            class: sw_geom::PERSON,
            holds_us: HOLD_US,
        });
        said.push(
            Moment {
                at_us: t,
                boxes: seen.into_iter().collect(),
            },
            t,
        );
        Ok(there)
    };
    sim.run(start + 5 * SEC, 10 * MS, &again);
    sim.wait_for("a track", |sim| sim.sink.log(0).open_tracks() == 1);
    boxes.set_feed(Feed::Failed);
    sim.run(start + 6 * SEC, 10 * MS, &again);
    sim.wait_for("the end of the track", |sim| {
        sim.sink.log(0).ended_with(EndReason::AnalysisFailed) == 1
    });
    assert_eq!(sim.state(0), AnalysisState::Failed);
    boxes.set_feed(Feed::Working);
    sim.run(start + 9 * SEC, 10 * MS, &again);
    sim.wait_for("another track", |sim| sim.sink.log(0).open_tracks() == 1);
    assert_eq!(sim.state(0), AnalysisState::Running);

    sim.add_camera("another");
    sim.wait_for("the detector", |sim| sim.rt().detector_ready());
    assert_eq!(sim.health(0).model, None);
    sim.shutdown();
    assert_lifecycle_complete(&sim);
}
