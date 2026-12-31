//! Tests for camera-side incident grouping (open, multi-source, duplicate end, extend at exact
//! 10 s boundary, close on end or 60 s timeout, stop reasons).
use sw_incident::camera::{CameraCloseReason, CameraIncidentEvent, CameraIncidents, CameraSignal};
use uuid::Uuid;

const SEC: i64 = 1_000_000;

fn ids() -> impl FnMut() -> Uuid {
    let mut n = 1u128;
    move || {
        let id = Uuid::from_u128(0x9000_0000_0000_4000_8000_0000_0000_0000 | n);
        n += 1;
        id
    }
}

fn src(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn opens_on_start_and_closes_after_matching_end_and_merge_gap() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let opened = g.event(
        10 * SEC,
        "person",
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::Start,
        &mut next_id,
    );
    assert_eq!(opened.len(), 1);
    let id = match &opened[0] {
        CameraIncidentEvent::Opened(s) => {
            assert_eq!(s.camera_kind, "person");
            assert_eq!(s.topic, "tns1:RuleEngine/MyRuleDetector/PeopleDetect");
            assert_eq!(s.start_us, 10 * SEC);
            assert_eq!(s.activity_start_us, 10 * SEC);
            assert_eq!(s.activity_end_us, 10 * SEC);
            assert_eq!(s.end_us, None);
            s.id
        }
        other => panic!("expected Opened, got {other:?}"),
    };

    // Matching end at 15 s updates activity_end_us and starts the 10 s merge grace.
    let ended = g.event(
        15 * SEC,
        "person",
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::End,
        &mut next_id,
    );
    assert_eq!(ended.len(), 1);
    assert!(matches!(
        &ended[0],
        CameraIncidentEvent::Changed(s) if s.id == id && s.activity_end_us == 15 * SEC && s.end_us.is_none()
    ));

    // At 25 s (exact end of 10 s grace), still open.
    assert!(g.tick(25 * SEC).is_empty());

    // Just past 25 s, closes cleanly with end_us = 15 s.
    let closed = g.tick(25 * SEC + 1);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.start_us, 10 * SEC);
            assert_eq!(s.activity_end_us, 15 * SEC);
            assert_eq!(s.end_us, Some(15 * SEC));
            assert_eq!(s.close, Some(CameraCloseReason::Ended));
        }
        other => panic!("expected Closed, got {other:?}"),
    }
}

#[test]
fn same_camera_kind_within_ten_seconds_of_last_end_extends_same_incident() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let ev1 = g.event(
        10 * SEC,
        "motion",
        "tns1:VideoSource/MotionAlarm",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    let id = match &ev1[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        _ => panic!("expected Opened"),
    };
    g.event(
        15 * SEC,
        "motion",
        "tns1:VideoSource/MotionAlarm",
        &[],
        CameraSignal::End,
        &mut next_id,
    );

    // 10 s later (25 s, exactly at the end of grace): extends the SAME incident!
    let ext = g.event(
        25 * SEC,
        "motion",
        "tns1:VideoSource/MotionAlarm",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    assert_eq!(ext.len(), 1);
    match &ext[0] {
        CameraIncidentEvent::Changed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.start_us, 10 * SEC);
            assert_eq!(s.activity_end_us, 25 * SEC);
            assert_eq!(s.end_us, None);
        }
        other => panic!("expected Changed (extended), got {other:?}"),
    }

    // Matching end at 30 s, then quiet past 40 s -> closes with original id and end_us = 30 s.
    g.event(
        30 * SEC,
        "motion",
        "tns1:VideoSource/MotionAlarm",
        &[],
        CameraSignal::End,
        &mut next_id,
    );
    let closed = g.tick(40 * SEC + 1);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.start_us, 10 * SEC);
            assert_eq!(s.end_us, Some(30 * SEC));
        }
        other => panic!("expected Closed, got {other:?}"),
    }

    // Another event > 10 s later opens a brand new incident.
    let ev2 = g.event(
        41 * SEC,
        "motion",
        "tns1:VideoSource/MotionAlarm",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    match &ev2[0] {
        CameraIncidentEvent::Opened(s) => assert_ne!(s.id, id),
        other => panic!("expected new Opened, got {other:?}"),
    }
}

#[test]
fn closes_after_sixty_seconds_without_an_end() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let opened = g.event(
        10 * SEC,
        "line_crossing",
        "tns1:RuleEngine/LineDetector/Crossed",
        &[],
        CameraSignal::Pulse,
        &mut next_id,
    );
    let id = match &opened[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        _ => panic!("expected Opened"),
    };
    assert!(g.tick(69 * SEC).is_empty());
    let closed = g.tick(70 * SEC);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.start_us, 10 * SEC);
            assert_eq!(s.end_us, Some(70 * SEC));
            assert_eq!(s.close, Some(CameraCloseReason::Ended));
        }
        other => panic!("expected Closed after 60 s timeout, got {other:?}"),
    }
}

#[test]
fn distinct_camera_kinds_track_independently_and_close_all_ends_them() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let p = g.event(
        10 * SEC,
        "person",
        "t/person",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    let v = g.event(
        12 * SEC,
        "vehicle",
        "t/vehicle",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    assert_eq!(p.len(), 1);
    assert_eq!(v.len(), 1);
    let pid = match &p[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        _ => panic!(),
    };
    let vid = match &v[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        _ => panic!(),
    };
    assert_ne!(pid, vid);
    let all = g.close_all(CameraCloseReason::CameraEventsStopped);
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|e| matches!(
        e,
        CameraIncidentEvent::Closed(s) if s.close == Some(CameraCloseReason::CameraEventsStopped) && s.end_us == Some(s.activity_end_us)
    )));
}

#[test]
fn duplicate_end_is_ignored_and_preserves_grace_window() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let opened = g.event(
        10 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::Start,
        &mut next_id,
    );
    let id = match &opened[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        _ => panic!(),
    };
    g.event(
        15 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::End,
        &mut next_id,
    );
    // Duplicate end while in grace MUST be ignored and MUST NOT drop the open incident.
    let dup = g.event(
        16 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::End,
        &mut next_id,
    );
    assert!(
        dup.is_empty(),
        "duplicate end must produce no events: {dup:?}"
    );
    assert!(g.has_open(), "duplicate end must not drop grace slot");
    let closed = g.tick(25 * SEC + 1);
    assert_eq!(closed.len(), 1, "incident must still close after grace");
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.end_us, Some(15 * SEC));
        }
        other => panic!("expected Closed, got {other:?}"),
    }
}

#[test]
fn two_sources_on_one_topic_keep_incident_open_until_every_source_ends() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let topic = "tns1:RuleEngine/CellMotionDetector/Motion";

    // Names that the sanitized form would alias (hyphens, IPs, secrets) MUST stay distinct internally.
    let zone_east = src(&[("Zone-East", "1"), ("Sub-Cam", "a")]);
    let zone_east_reordered = src(&[("Sub-Cam", "a"), ("Zone-East", "1")]);
    let zone_west = src(&[("Zone-West", "1"), ("Sub-Cam", "a")]);
    let zone_unknown = src(&[("Zone-North", "1")]);

    // End for unopened source before anything opens is ignored.
    assert!(
        g.event(
            5 * SEC,
            "motion",
            topic,
            &zone_unknown,
            CameraSignal::End,
            &mut next_id
        )
        .is_empty()
    );
    assert!(!g.has_open());

    let opened = g.event(
        10 * SEC,
        "motion",
        topic,
        &zone_east,
        CameraSignal::Start,
        &mut next_id,
    );
    let id = match &opened[0] {
        CameraIncidentEvent::Opened(s) => {
            let dbg = format!("{s:?}");
            assert!(
                !dbg.contains("Zone-East"),
                "raw source must stay internal: {dbg}"
            );
            s.id
        }
        _ => panic!(),
    };
    // Second source on the same topic (`Zone-West`) joins the same incident.
    let joined = g.event(
        12 * SEC,
        "motion",
        topic,
        &zone_west,
        CameraSignal::Start,
        &mut next_id,
    );
    assert!(matches!(joined.as_slice(), [CameraIncidentEvent::Changed(s)] if s.id == id));

    // Ending Zone-East (even with pairs in a different order!) leaves Zone-West active;
    // grace must NOT start yet!
    g.event(
        15 * SEC,
        "motion",
        topic,
        &zone_east_reordered,
        CameraSignal::End,
        &mut next_id,
    );
    // Duplicate end for Zone-East and end for unopened Zone-North are ignored.
    assert!(
        g.event(
            16 * SEC,
            "motion",
            topic,
            &zone_east,
            CameraSignal::End,
            &mut next_id
        )
        .is_empty()
    );
    assert!(
        g.event(
            17 * SEC,
            "motion",
            topic,
            &zone_unknown,
            CameraSignal::End,
            &mut next_id
        )
        .is_empty()
    );
    // Even 15 s after Zone-East ended (30 s), Zone-West is still active so it does NOT close on grace!
    assert!(g.tick(30 * SEC).is_empty());
    assert!(g.has_open());

    // Now Zone-West ends at 32 s -> grace starts ONLY now, expires after 42 s.
    g.event(
        32 * SEC,
        "motion",
        topic,
        &zone_west,
        CameraSignal::End,
        &mut next_id,
    );
    assert!(g.tick(42 * SEC).is_empty());
    let closed = g.tick(42 * SEC + 1);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.end_us, Some(32 * SEC));
        }
        other => panic!("expected Closed after both sources ended, got {other:?}"),
    }
}

#[test]
fn exact_boundary_instant_counts_as_inside_grace_window() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let opened = g.event(
        10 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::Start,
        &mut next_id,
    );
    let id = match &opened[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        _ => panic!(),
    };
    g.event(
        15 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::End,
        &mut next_id,
    );
    // At exactly ended_at + 10 s (25 s), tick must NOT close it; an event at 25 s extends it.
    assert!(
        g.tick(25 * SEC).is_empty(),
        "tick at exact grace boundary must not close"
    );
    let ext = g.event(
        25 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &src(&[("Rule", "Zone1")]),
        CameraSignal::Start,
        &mut next_id,
    );
    assert!(
        matches!(ext.as_slice(), [CameraIncidentEvent::Changed(s)] if s.id == id),
        "event at exact grace boundary must extend same incident, got {ext:?}"
    );
}

#[test]
fn stop_close_all_uses_last_event_time_not_wall_clock() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    g.event(
        10 * SEC,
        "person",
        "t/person",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    let closed = g.close_all(CameraCloseReason::ServerRestart);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.end_us, Some(10 * SEC));
            assert_eq!(s.close, Some(CameraCloseReason::ServerRestart));
        }
        other => panic!("expected Closed, got {other:?}"),
    }
}

#[test]
fn liveness_runs_on_receive_time_while_display_time_uses_clamped_event_time() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    // Event received at 100 s whose clamped display time is 40 s (60 s before receipt, e.g. dated
    // 1 hour behind): MUST NOT close at 100 s; closes at 100 + 60 = 160 s of receive time!
    let opened = g.event_with_display(
        100 * SEC,
        40 * SEC,
        "motion",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    match &opened[0] {
        CameraIncidentEvent::Opened(s) => assert_eq!(s.start_us, 40 * SEC),
        other => panic!("expected Opened, got {other:?}"),
    }
    assert!(
        g.tick(159 * SEC).is_empty(),
        "must stay open until 60 s after receive_us"
    );
    let closed = g.tick(160 * SEC);
    assert_eq!(closed.len(), 1, "must close at receive_us + 60 s");

    // End received at 210 s with display time 150 s: grace runs on receive_us (210..220 s)!
    g.event_with_display(
        200 * SEC,
        140 * SEC,
        "person",
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        &[],
        CameraSignal::Start,
        &mut next_id,
    );
    g.event_with_display(
        210 * SEC,
        150 * SEC,
        "person",
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        &[],
        CameraSignal::End,
        &mut next_id,
    );
    assert!(
        g.tick(220 * SEC).is_empty(),
        "10 s grace runs on receive_us"
    );
    let closed = g.tick(220 * SEC + 1);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => assert_eq!(s.end_us, Some(150 * SEC)),
        other => panic!("expected Closed, got {other:?}"),
    }
}

#[test]
fn whitespace_source_pairs_stay_distinct_and_untrimmed() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let topic = "tns1:RuleEngine/CellMotionDetector/Motion";
    let east = src(&[("Zone", "East")]);
    let east_trailing = src(&[("Zone", "East ")]);

    let opened = g.event(
        10 * SEC,
        "motion",
        topic,
        &east,
        CameraSignal::Start,
        &mut next_id,
    );
    assert_eq!(opened.len(), 1);
    g.event(
        11 * SEC,
        "motion",
        topic,
        &east_trailing,
        CameraSignal::Start,
        &mut next_id,
    );

    // Ending "East" must NOT close "East " or start the grace window!
    g.event(
        15 * SEC,
        "motion",
        topic,
        &east,
        CameraSignal::End,
        &mut next_id,
    );
    assert!(
        g.tick(30 * SEC).is_empty(),
        "\"East\" and \"East \" are distinct untrimmed sources; ending one must not start grace"
    );
    assert!(g.has_open());

    // Ending "East " starts the 10 s grace window.
    g.event(
        35 * SEC,
        "motion",
        topic,
        &east_trailing,
        CameraSignal::End,
        &mut next_id,
    );
    assert!(g.tick(45 * SEC).is_empty());
    let closed = g.tick(45 * SEC + 1);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => assert_eq!(s.end_us, Some(35 * SEC)),
        other => panic!("expected Closed after both untrimmed sources ended, got {other:?}"),
    }
}

#[test]
fn end_after_sixty_second_deadline_without_tick_closes_on_timeout_not_grace() {
    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let topic = "tns1:RuleEngine/CellMotionDetector/Motion";
    let src_a = src(&[("Rule", "ZoneA")]);

    let opened = g.event(
        10 * SEC,
        "motion",
        topic,
        &src_a,
        CameraSignal::Start,
        &mut next_id,
    );
    let id = match &opened[0] {
        CameraIncidentEvent::Opened(s) => s.id,
        other => panic!("expected Opened, got {other:?}"),
    };

    // No tick between 60 s and 60.2 s: End arrives at 70.2 s (60.2 s after Start at 10 s).
    let ev = g.event(
        70 * SEC + 200_000,
        "motion",
        topic,
        &src_a,
        CameraSignal::End,
        &mut next_id,
    );
    assert_eq!(
        ev.len(),
        1,
        "End after 60 s deadline must emit only the timeout Close, got {ev:?}"
    );
    match &ev[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.id, id);
            assert_eq!(s.start_us, 10 * SEC);
            assert_eq!(
                s.end_us,
                Some(70 * SEC),
                "timeout close must end at start + 60 s, not 70.2 s"
            );
            assert_eq!(s.close, Some(CameraCloseReason::Ended));
        }
        other => panic!("expected timeout Closed, got {other:?}"),
    }
    assert!(
        !g.has_open(),
        "stale End after 60 s timeout must start no grace window"
    );
    assert!(
        g.tick(85 * SEC).is_empty(),
        "nothing left open to close after grace"
    );
}

#[test]
fn tracks_at_most_sixty_four_sources_and_closes_by_sixty_second_rule() {
    use sw_incident::camera::MAX_TRACKED_SOURCES;

    let mut g = CameraIncidents::new();
    let mut next_id = ids();
    let topic = "tns1:RuleEngine/CellMotionDetector/Motion";

    // Start 100 distinct sources 1 second apart (t = 1..=100 s) with no ends.
    for i in 1..=100usize {
        let s = vec![("Zone".to_owned(), format!("z{i}"))];
        g.event(
            (i as i64) * SEC,
            "motion",
            topic,
            &s,
            CameraSignal::Start,
            &mut next_id,
        );
    }
    assert_eq!(
        g.tracked_source_count("motion"),
        MAX_TRACKED_SOURCES,
        "an incident must track at most 64 distinct sources"
    );

    // An End for an untracked source (#65..#100) must close nothing and must not affect tracked sources.
    let untracked = vec![("Zone".to_owned(), "z99".to_owned())];
    let ev = g.event(
        105 * SEC,
        "motion",
        topic,
        &untracked,
        CameraSignal::End,
        &mut next_id,
    );
    assert!(ev.is_empty(), "end for untracked source must do nothing");
    assert_eq!(g.tracked_source_count("motion"), MAX_TRACKED_SOURCES);

    // Incident stays open at 159 s (59 s after last Start at 100 s) and closes at 160 s by the 60 s rule.
    assert!(g.tick(159 * SEC).is_empty());
    let closed = g.tick(160 * SEC);
    assert_eq!(closed.len(), 1);
    match &closed[0] {
        CameraIncidentEvent::Closed(s) => {
            assert_eq!(s.start_us, SEC);
            assert_eq!(s.activity_end_us, 100 * SEC);
            assert_eq!(s.end_us, Some(160 * SEC));
            assert_eq!(s.close, Some(CameraCloseReason::Ended));
        }
        other => panic!("expected timeout Closed at 160 s, got {other:?}"),
    }

    // Also verify: ending every tracked source (1..=64) starts grace and closes after 10 s,
    // even when untracked sources (#65..#70) started and never sent End!
    let mut g2 = CameraIncidents::new();
    for i in 1..=70usize {
        let s = vec![("Zone".to_owned(), format!("z{i}"))];
        g2.event(
            10 * SEC,
            "motion",
            topic,
            &s,
            CameraSignal::Start,
            &mut next_id,
        );
    }
    assert_eq!(g2.tracked_source_count("motion"), MAX_TRACKED_SOURCES);
    for i in 1..=MAX_TRACKED_SOURCES {
        let s = vec![("Zone".to_owned(), format!("z{i}"))];
        g2.event(
            20 * SEC,
            "motion",
            topic,
            &s,
            CameraSignal::End,
            &mut next_id,
        );
    }
    assert_eq!(g2.tracked_source_count("motion"), 0);
    assert!(g2.tick(30 * SEC).is_empty());
    assert_eq!(g2.tick(30 * SEC + 1).len(), 1);
}
