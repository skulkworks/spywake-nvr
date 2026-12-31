use std::collections::{HashMap, HashSet};

use sw_geom::{PERSON, Point, Polygon, Rect, VEHICLE};
use uuid::Uuid;

#[test]
fn report_root_and_module_reexports_are_identical() {
    let settings_root: sw_track::ReportSettings = sw_track::ReportSettings::default();
    let settings_mod: sw_track::report::ReportSettings = settings_root;
    assert_eq!(settings_root, settings_mod);
    let settings_copy = settings_root;
    assert_eq!(settings_copy.send_hits, 2);
    assert_eq!(settings_copy.confirm_hits, 3);
    assert_eq!(settings_copy.stationary_radius, 0.02);
    assert_eq!(settings_copy.stationary_after_us, 30_000_000);
    assert_eq!(settings_copy.moved_fraction, 0.5);
    assert_eq!(settings_copy.border, 0.005);
    assert_eq!(settings_copy.zone_entry_samples, 2);
    assert_eq!(settings_copy.stationary_store_every_us, 5_000_000);
    assert_eq!(settings_copy.stationary_store_delta, 0.005);

    let poly = Polygon::new(vec![
        Point { x: 0.2, y: 0.2 },
        Point { x: 0.8, y: 0.2 },
        Point { x: 0.8, y: 0.8 },
        Point { x: 0.2, y: 0.8 },
    ])
    .unwrap();
    let zone_root: sw_track::ZoneRule = sw_track::report::ZoneRule {
        id: Uuid::from_u128(42),
        polygon: poly,
        classes: vec![PERSON, VEHICLE],
    };
    assert_eq!(zone_root.clone(), zone_root);

    let reasons = [
        (sw_track::EndReason::Lost, "lost"),
        (sw_track::report::EndReason::Expired, "expired"),
        (sw_track::EndReason::SourceReset, "source_reset"),
        (sw_track::EndReason::Stalled, "stalled"),
        (sw_track::EndReason::SettingsChanged, "settings_changed"),
        (sw_track::EndReason::AnalysisFailed, "analysis_failed"),
        (sw_track::EndReason::ServerRestart, "server_restart"),
    ];
    for (r, s) in reasons {
        let r_copy = r;
        assert_eq!(r, r_copy);
        assert_eq!(r.as_str(), s);
    }
    assert_eq!(
        sw_track::EndReason::from(sw_track::EndCause::Lost),
        sw_track::EndReason::Lost
    );
    assert_eq!(
        sw_track::EndReason::from(sw_track::EndCause::Expired),
        sw_track::EndReason::Expired
    );
    assert_eq!(
        sw_track::EndReason::from(sw_track::EndCause::Reset),
        sw_track::EndReason::SourceReset
    );

    let empty_out: sw_track::ReportOut = sw_track::report::ReportOut::default();
    assert_eq!(empty_out.sample_us, 0);
    assert!(empty_out.ops.is_empty());
    assert!(empty_out.lifecycle.is_empty());
    assert!(empty_out.stored.is_empty());

    let mut report: sw_track::Report =
        sw_track::report::Report::new(settings_root, 16.0 / 9.0, vec![zone_root]);
    report.set_zones(vec![]);

    let b = Rect::new(0.4, 0.4, 0.1, 0.2).unwrap();
    let sample: sw_track::Sample = sw_track::report::Sample {
        at_us: 100_000,
        rect: b,
        confidence: 0.9,
        measured: true,
        still: false,
    };
    let sample_copy = sample;
    assert_eq!(sample, sample_copy);

    let op_m: sw_track::Op = sw_track::report::Op::Measured {
        id: Uuid::from_u128(1),
        class: PERSON,
        rect: b,
        confidence: 0.9,
    };
    let op_e: sw_track::Op = sw_track::report::Op::End {
        id: Uuid::from_u128(1),
    };
    let op_m_copy = op_m;
    assert_eq!(op_m, op_m_copy);
    assert_ne!(op_m, op_e);

    let mut next_id = 1_u128;
    let mut gen_id = || {
        let id = Uuid::from_u128(next_id);
        next_id += 1;
        id
    };
    let mut tr = sw_track::Tracker::new(
        sw_track::Lifetime::Steady,
        sw_track::TrackerSettings::default(),
    );
    let det = sw_track::Detection {
        rect: b,
        confidence: 0.9,
        class: PERSON,
    };
    let u1 = tr.update(0, vec![det], false);
    let o1 = report.step(&u1, &mut gen_id);
    assert!(o1.ops.is_empty());

    let u2 = tr.update(100_000, vec![det], false);
    let o2 = report.step(&u2, &mut gen_id);
    assert_eq!(o2.ops.len(), 1);
    let live_states: Vec<&sw_track::TrackState> = report.live();
    assert_eq!(live_states.len(), 1);
    let st: &sw_track::report::TrackState = live_states[0];
    let lc: sw_track::Lifecycle = sw_track::report::Lifecycle::Started(st.clone());
    assert_eq!(o2.lifecycle, vec![lc]);

    let end_out = report.end_all(200_000, sw_track::EndReason::Stalled);
    assert_eq!(end_out.ops, vec![op_e]);
    assert!(report.live().is_empty());
}

struct Rng(u64);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }

    fn next_unit(&mut self) -> f32 {
        let bits = self.next_u32() >> 8;
        (bits as f32) / ((1u32 << 24) as f32)
    }

    fn next_range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + self.next_unit() * (hi - lo)
    }
}

/// The invariants every report output keeps, checked run by run: ops ordering, stored samples, at most one lifecycle
/// event per track, ids never reused after their end, and `live()` ordering.
#[derive(Default)]
struct Invariants {
    seen_ids: HashSet<Uuid>,
    confirmed_ids: HashSet<Uuid>,
    ended_ids: HashSet<Uuid>,
    last_measured_us: HashMap<Uuid, i64>,
    first_stored_us: HashMap<Uuid, i64>,
    last_stored_us: HashMap<Uuid, i64>,
}

impl Invariants {
    fn check(&mut self, out: &sw_track::ReportOut, live: Vec<&sw_track::TrackState>) {
        // Verify ops ordering: all Measured (strictly ascending by id) before all End (strictly ascending by id).
        let mut saw_end = false;
        let mut prev_measured_id: Option<Uuid> = None;
        let mut prev_end_id: Option<Uuid> = None;
        for op in &out.ops {
            match *op {
                sw_track::Op::Measured { id, .. } => {
                    assert!(!saw_end, "Measured op after End op");
                    assert!(
                        !self.ended_ids.contains(&id),
                        "ended id reappeared in Measured"
                    );
                    if let Some(p) = prev_measured_id {
                        assert!(p < id, "Measured ops not strictly ordered by id");
                    }
                    prev_measured_id = Some(id);
                    self.last_measured_us.insert(id, out.sample_us);
                }
                sw_track::Op::End { id } => {
                    saw_end = true;
                    assert!(!self.ended_ids.contains(&id), "id ended twice");
                    if let Some(p) = prev_end_id {
                        assert!(p < id, "End ops not strictly ordered by id");
                    }
                    prev_end_id = Some(id);
                }
            }
        }

        // Verify stored ordering and sample invariants.
        let mut prev_stored_id: Option<Uuid> = None;
        for &(id, sample) in &out.stored {
            assert!(sample.measured);
            assert!(!self.ended_ids.contains(&id));
            if let Some(p) = prev_stored_id {
                assert!(p < id, "stored not strictly ordered by id");
            }
            prev_stored_id = Some(id);
            self.first_stored_us.entry(id).or_insert(sample.at_us);
            self.last_stored_us.insert(id, sample.at_us);
        }

        // Verify lifecycle invariants: at most one event per id, strictly ascending by id.
        let mut prev_lc_id: Option<Uuid> = None;
        for ev in &out.lifecycle {
            let st = match ev {
                sw_track::Lifecycle::Started(s)
                | sw_track::Lifecycle::Confirmed(s)
                | sw_track::Lifecycle::Changed(s)
                | sw_track::Lifecycle::Ended(s) => s,
            };
            if let Some(p) = prev_lc_id {
                assert!(p < st.id, "lifecycle not strictly ordered by id");
            }
            prev_lc_id = Some(st.id);

            match ev {
                sw_track::Lifecycle::Started(s) => {
                    assert!(self.seen_ids.insert(s.id), "track started twice");
                    assert_eq!(s.samples, 1);
                    assert_eq!(s.start_us, out.sample_us);
                    assert_eq!(s.confirmed_us, None);
                    assert_eq!(s.end, None);
                    assert_eq!(self.first_stored_us.get(&s.id), Some(&s.start_us));
                }
                sw_track::Lifecycle::Confirmed(s) => {
                    // A track first sent already confirmed (a tracker track that parts after its third hit) has
                    // `Confirmed` as its first event, with its first sample at this run.
                    if s.confirmed_us == Some(s.start_us) {
                        assert!(self.seen_ids.insert(s.id), "track started twice");
                        assert_eq!(s.samples, 1);
                        assert_eq!(s.start_us, out.sample_us);
                        assert_eq!(self.first_stored_us.get(&s.id), Some(&s.start_us));
                    } else {
                        assert!(self.seen_ids.contains(&s.id));
                    }
                    assert!(self.confirmed_ids.insert(s.id), "track confirmed twice");
                    assert_eq!(s.confirmed_us, Some(out.sample_us));
                    assert_eq!(s.end, None);
                }
                sw_track::Lifecycle::Changed(s) => {
                    assert!(self.seen_ids.contains(&s.id));
                    assert_eq!(s.end, None);
                }
                sw_track::Lifecycle::Ended(s) => {
                    assert!(self.seen_ids.contains(&s.id));
                    assert!(self.ended_ids.insert(s.id), "track ended twice");
                    assert!(s.end.is_some());
                    assert_eq!(self.last_measured_us.get(&s.id), Some(&s.last_us));
                    assert_eq!(self.last_stored_us.get(&s.id), Some(&s.last_us));
                    assert_eq!(self.first_stored_us.get(&s.id), Some(&s.start_us));
                }
            }
        }

        // Verify live() ordering and invariants.
        let mut prev_live_id: Option<Uuid> = None;
        for s in live {
            if let Some(p) = prev_live_id {
                assert!(p < s.id, "live() not strictly ordered by id");
            }
            prev_live_id = Some(s.id);
            assert!(s.end.is_none());
            assert!(s.samples >= 1);
            assert!(!self.ended_ids.contains(&s.id));
        }
    }

    /// `end_all` ends every live track with `reason`, flushing each one's last stored sample.
    fn check_end_all(&mut self, out: &sw_track::ReportOut, reason: sw_track::EndReason) {
        for &(id, sample) in &out.stored {
            self.last_stored_us.insert(id, sample.at_us);
        }
        for ev in &out.lifecycle {
            match ev {
                sw_track::Lifecycle::Ended(s) => {
                    assert_eq!(s.end, Some(reason));
                    assert_eq!(self.last_stored_us.get(&s.id), Some(&s.last_us));
                    assert_eq!(self.first_stored_us.get(&s.id), Some(&s.start_us));
                }
                other => panic!("expected Ended from end_all, got {other:?}"),
            }
        }
    }
}

#[test]
fn tracker_and_report_randomised_invariants_and_determinism() {
    let zone1 = sw_track::ZoneRule {
        id: Uuid::from_u128(1001),
        polygon: Polygon::new(vec![
            Point { x: 0.2, y: 0.2 },
            Point { x: 0.6, y: 0.2 },
            Point { x: 0.6, y: 0.6 },
            Point { x: 0.2, y: 0.6 },
        ])
        .unwrap(),
        classes: vec![],
    };
    let zone2 = sw_track::ZoneRule {
        id: Uuid::from_u128(1002),
        polygon: Polygon::new(vec![
            Point { x: 0.4, y: 0.4 },
            Point { x: 0.9, y: 0.4 },
            Point { x: 0.9, y: 0.9 },
            Point { x: 0.4, y: 0.9 },
        ])
        .unwrap(),
        classes: vec![VEHICLE, 3],
    };

    for lifetime in [sw_track::Lifetime::Steady, sw_track::Lifetime::Gate] {
        let tr_settings = sw_track::TrackerSettings::default();
        let rep_settings = sw_track::ReportSettings {
            stationary_after_us: 2_000_000,
            stationary_store_every_us: 500_000,
            ..sw_track::ReportSettings::default()
        };

        let mut tr_a = sw_track::Tracker::new(lifetime, tr_settings);
        let mut tr_b = sw_track::Tracker::new(lifetime, tr_settings);
        let mut rep_a =
            sw_track::Report::new(rep_settings, 16.0 / 9.0, vec![zone1.clone(), zone2.clone()]);
        let mut rep_b =
            sw_track::Report::new(rep_settings, 16.0 / 9.0, vec![zone1.clone(), zone2.clone()]);

        let mut next_a = 10_000_u128;
        let mut next_b = 10_000_u128;
        // Generate IDs in descending order to stress sorting by UUID.
        let mut gen_a = || {
            next_a -= 1;
            Uuid::from_u128(next_a)
        };
        let mut gen_b = || {
            next_b -= 1;
            Uuid::from_u128(next_b)
        };

        let mut rng = Rng(if lifetime == sw_track::Lifetime::Steady {
            0x04_57EA_D701
        } else {
            0x04_6A7E_0002
        });

        let classes = [PERSON, VEHICLE, 301, 302, 303];
        let mut t: i64 = 10_000_000;

        let mut inv = Invariants::default();

        for step in 0..500 {
            let mode = rng.next_u32() % 50;
            if mode == 0 && step > 0 {
                // Backwards jump triggers tracker reset.
                t -= 200_000;
            } else {
                t += 100_000;
            }

            let mut dets = Vec::new();
            // Stationary person inside zone1.
            if !rng.next_u32().is_multiple_of(10) {
                dets.push(sw_track::Detection {
                    rect: Rect::new(0.35, 0.30, 0.1, 0.2).unwrap(),
                    confidence: rng.next_range(0.2, 0.95),
                    class: PERSON,
                });
            }
            // Moving animal (species flips between 301/302/303).
            let anchor_x = 0.2 + ((step as f32) * 0.004) % 0.55;
            dets.push(sw_track::Detection {
                rect: Rect::new(anchor_x, 0.45, 0.12, 0.15).unwrap(),
                confidence: rng.next_range(0.2, 0.95),
                class: classes[2 + (rng.next_u32() as usize) % 3],
            });
            // Random extra detections.
            for _ in 0..(rng.next_u32() % 3) {
                let x = rng.next_range(0.0, 0.75);
                let y = rng.next_range(0.0, 0.75);
                let w = rng.next_range(0.05, 0.2);
                let h = rng.next_range(0.05, 0.2);
                dets.push(sw_track::Detection {
                    rect: Rect::new(x, y, w, h).unwrap(),
                    confidence: rng.next_range(0.15, 0.99),
                    class: classes[(rng.next_u32() as usize) % classes.len()],
                });
            }

            let refresh = rng.next_u32().is_multiple_of(5);
            let upd_a = tr_a.update(t, dets.clone(), refresh);
            let upd_b = tr_b.update(t, dets, refresh);
            let out_a = rep_a.step(&upd_a, &mut gen_a);
            let out_b = rep_b.step(&upd_b, &mut gen_b);

            assert_eq!(out_a, out_b);
            assert_eq!(out_a.sample_us, upd_a.at_us);

            inv.check(&out_a, rep_a.live());
        }

        // End remaining live tracks via end_all and verify flush of last stored samples.
        let end_a = rep_a.end_all(t + 100_000, sw_track::EndReason::Stalled);
        let end_b = rep_b.end_all(t + 100_000, sw_track::EndReason::Stalled);
        assert_eq!(end_a, end_b);
        assert!(rep_a.live().is_empty());
        inv.check_end_all(&end_a, sw_track::EndReason::Stalled);
    }
}

/// A tracker track that parts from a sent track after its third hit starts confirmed, so its first
/// lifecycle event is `Confirmed`; the invariants hold for it as for any track.
#[test]
fn a_tracker_track_parting_after_its_third_hit_starts_confirmed() {
    let truck = Rect::new(0.716, 0.11, 0.107, 0.096).unwrap();
    let left = Rect::new(0.717, 0.11, 0.06, 0.096).unwrap();
    let beside = Rect::new(0.6, 0.11, 0.06, 0.096).unwrap();
    let matched = |key: u64, rect: Rect, hits: u32| sw_track::Matched {
        key: sw_track::TrackKey(key),
        detection: sw_track::Detection {
            rect,
            confidence: 0.8,
            class: VEHICLE,
        },
        strong: true,
        hits,
    };
    let mut report = sw_track::Report::new(sw_track::ReportSettings::default(), 16.0 / 9.0, vec![]);
    let mut next = 0_u128;
    let mut ids = || {
        next += 1;
        Uuid::from_u128(next)
    };
    let mut inv = Invariants::default();
    let mut step = |report: &mut sw_track::Report, at_us: i64, matched: Vec<sw_track::Matched>| {
        let update = sw_track::TrackerUpdate {
            at_us,
            matched,
            ended: vec![],
        };
        let out = report.step(&update, &mut ids);
        inv.check(&out, report.live());
        out
    };
    // A truck parked for 40 s on tracker track 1.
    let mut hits = 0;
    for at_us in (0..=400).map(|i| i * 100_000) {
        hits += 1;
        step(&mut report, at_us, vec![matched(1, truck, hits)]);
    }
    // Tracker track 2 joins it on its left part and has three hits there; then its box is beside the truck.
    for (i, at_us) in [40_100_000, 40_200_000].into_iter().enumerate() {
        hits += 1;
        step(
            &mut report,
            at_us,
            vec![matched(1, truck, hits), matched(2, left, i as u32 + 2)],
        );
    }
    hits += 1;
    let out = step(
        &mut report,
        40_300_000,
        vec![matched(1, truck, hits), matched(2, beside, 4)],
    );
    let parted = report.track_of(sw_track::TrackKey(2)).unwrap();
    assert!(matches!(
        out.lifecycle.as_slice(),
        [sw_track::Lifecycle::Confirmed(s)] if s.id == parted && s.confirmed_us == Some(s.start_us)
    ));
}

/// The invariants hold when a tracker track joins, in the run it starts, a track started on a
/// remembered still period by a parted tracker track: one measured box and one stored sample for it.
#[test]
fn a_track_joined_in_the_run_it_starts_keeps_the_invariants() {
    let truck = Rect::new(0.716, 0.11, 0.107, 0.096).unwrap();
    let left = Rect::new(0.717, 0.11, 0.06, 0.096).unwrap();
    let car = Rect::new(0.3, 0.3, 0.12, 0.1).unwrap();
    let away = Rect::new(0.3, 0.6, 0.12, 0.1).unwrap();
    let matched = |key: u64, rect: Rect, hits: u32| sw_track::Matched {
        key: sw_track::TrackKey(key),
        detection: sw_track::Detection {
            rect,
            confidence: 0.8,
            class: VEHICLE,
        },
        strong: true,
        hits,
    };
    let mut report = sw_track::Report::new(sw_track::ReportSettings::default(), 16.0 / 9.0, vec![]);
    let mut next = 0_u128;
    let mut ids = || {
        next += 1;
        Uuid::from_u128(next)
    };
    let mut inv = Invariants::default();
    let mut step = |report: &mut sw_track::Report,
                    at_us: i64,
                    matched: Vec<sw_track::Matched>,
                    lost: &[u64]| {
        let update = sw_track::TrackerUpdate {
            at_us,
            matched,
            ended: lost
                .iter()
                .map(|&k| (sw_track::TrackKey(k), sw_track::EndCause::Lost))
                .collect(),
        };
        let out = report.step(&update, &mut ids);
        inv.check(&out, report.live());
        out
    };
    // A truck (tracker track 1) and a car (tracker track 10) parked for 40 s.
    for i in 0..=400_u32 {
        let at_us = i64::from(i) * 100_000;
        step(
            &mut report,
            at_us,
            vec![matched(1, truck, i + 1), matched(10, car, i + 1)],
            &[],
        );
    }
    // The truck's tracker track is lost; tracker track 2 joins the car and confirms there; the car drives off while
    // tracker track 2 is unmatched, so it parts.
    step(
        &mut report,
        41_000_000,
        vec![matched(10, car, 402), matched(2, car, 2)],
        &[1],
    );
    step(
        &mut report,
        41_100_000,
        vec![matched(10, car, 403), matched(2, car, 3)],
        &[],
    );
    step(&mut report, 42_000_000, vec![matched(10, away, 404)], &[]);
    // The kept truck ends; then tracker track 2 finds the truck and tracker track 3 is sent on its left part.
    step(&mut report, 51_000_000, vec![matched(10, away, 405)], &[]);
    let out = step(
        &mut report,
        52_000_000,
        vec![
            matched(2, truck, 4),
            matched(3, left, 2),
            matched(10, away, 406),
        ],
        &[],
    );
    let new = report.track_of(sw_track::TrackKey(2)).unwrap();
    assert_eq!(report.track_of(sw_track::TrackKey(3)), Some(new));
    assert_eq!(out.stored.iter().filter(|&&(id, _)| id == new).count(), 1);
}
