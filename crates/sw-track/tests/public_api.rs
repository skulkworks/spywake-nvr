use std::collections::HashSet;

use sw_geom::{PERSON, Rect, VEHICLE};

#[test]
fn root_and_module_reexports_are_identical() {
    let settings_root: sw_track::TrackerSettings = sw_track::TrackerSettings::default();
    let settings_mod: sw_track::tracker::TrackerSettings = settings_root;
    assert_eq!(settings_root, settings_mod);

    assert_eq!(settings_root.min_confidence, 0.15);
    assert_eq!(settings_root.strong, 0.35);
    assert_eq!(settings_root.min_iou, 0.15);
    assert_eq!(settings_root.established_bonus, 0.04);
    assert_eq!(settings_root.confirm_hits, 3);
    assert_eq!(settings_root.tentative_us, 1_500_000);
    assert_eq!(settings_root.steady_misses, 3);
    assert_eq!(settings_root.steady_lost_us, 1_000_000);
    assert_eq!(settings_root.boost_us, 1_000_000);
    assert_eq!(settings_root.boost_move, 0.25);
    assert_eq!(settings_root.park_after_us, 1_000_000);
    assert_eq!(settings_root.gate_misses, 2);
    assert_eq!(settings_root.duplicate_iou, 0.7);
    assert_eq!(settings_root.duplicate_contained, Some(0.9));

    let prototype = sw_track::TrackerSettings::prototype();
    assert_eq!(prototype.duplicate_iou, 0.85);
    assert_eq!(prototype.duplicate_contained, None);
    assert_eq!(prototype.min_confidence, settings_root.min_confidence);

    let det: sw_track::Detection = sw_track::tracker::Detection {
        rect: Rect::new(0.1, 0.2, 0.2, 0.3).unwrap(),
        confidence: 0.9,
        class: PERSON,
    };
    let det_copy = det;
    assert_eq!(det, det_copy);

    let life: sw_track::Lifetime = sw_track::tracker::Lifetime::Steady;
    assert_eq!(life, sw_track::Lifetime::Steady);
    assert_ne!(life, sw_track::Lifetime::Gate);

    let k1: sw_track::TrackKey = sw_track::tracker::TrackKey(1);
    let k2 = sw_track::TrackKey(2);
    assert!(k1 < k2);
    let mut keys = HashSet::new();
    keys.insert(k1);
    keys.insert(k2);
    assert_eq!(keys.len(), 2);

    let mut tr: sw_track::Tracker =
        sw_track::tracker::Tracker::new(sw_track::Lifetime::Steady, settings_root);
    assert_eq!(tr.lifetime(), sw_track::Lifetime::Steady);
    assert_eq!(tr.len(), 0);

    let upd: sw_track::TrackerUpdate = tr.update(100_000, vec![det], false);
    assert_eq!(upd.at_us, 100_000);
    assert_eq!(upd.matched.len(), 1);
    let matched: sw_track::Matched = upd.matched[0];
    assert_eq!(matched.key, k1);
    assert!(matched.strong);
    assert_eq!(matched.hits, 1);
    assert_eq!(tr.busy_class(100_000), Some(PERSON));
    assert!(tr.followup_needed(false, 100_000));
    assert!(tr.confirmed_at(100_000).is_empty());

    tr.pixel_motion(200_000, &[]);
    tr.settle(200_000);

    let reset_keys = tr.reset();
    assert_eq!(reset_keys, vec![k1]);
    assert_eq!(tr.len(), 0);

    let causes = [
        sw_track::EndCause::Lost,
        sw_track::tracker::EndCause::Expired,
        sw_track::EndCause::Reset,
    ];
    assert_eq!(causes[0], sw_track::EndCause::Lost);
    assert_ne!(causes[1], causes[2]);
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

#[test]
fn randomised_invariants_and_determinism() {
    for lifetime in [sw_track::Lifetime::Steady, sw_track::Lifetime::Gate] {
        let settings = sw_track::TrackerSettings::default();
        let mut tr_a = sw_track::Tracker::new(lifetime, settings);
        let mut tr_b = sw_track::Tracker::new(lifetime, settings);
        let mut rng = Rng(if lifetime == sw_track::Lifetime::Steady {
            0x57EA_D700_0000_0001
        } else {
            0x6A7E_0000_0000_0002
        });

        let classes = [PERSON, VEHICLE, 301, 302, 303];
        let mut t: i64 = 1_000_000;
        let mut seen_keys: HashSet<sw_track::TrackKey> = HashSet::new();
        let mut ended_keys: HashSet<sw_track::TrackKey> = HashSet::new();
        let mut live_keys: HashSet<sw_track::TrackKey> = HashSet::new();

        for step in 0..800 {
            // Mostly forward steps, with occasional same-time, big forward gap, or backwards jump.
            let mode = rng.next_u32() % 40;
            if mode == 0 && step > 0 {
                // Same timestamp.
            } else if mode == 1 {
                // Backwards jump.
                t -= 250_000;
            } else if mode == 2 {
                // Multi-second gap.
                t += 5_000_000;
            } else {
                t += 100_000;
            }

            // Optional motion update before the detector run.
            if rng.next_u32().is_multiple_of(3) {
                let mut regions = Vec::new();
                for _ in 0..(rng.next_u32() % 3) {
                    let x = rng.next_range(0.0, 0.8);
                    let y = rng.next_range(0.0, 0.8);
                    let w = rng.next_range(0.05, 0.2);
                    let h = rng.next_range(0.05, 0.2);
                    regions.push(Rect::new(x, y, w, h).unwrap());
                }
                tr_a.pixel_motion(t, &regions);
                tr_b.pixel_motion(t, &regions);
            } else if rng.next_u32().is_multiple_of(5) {
                tr_a.settle(t);
                tr_b.settle(t);
            }

            let count = (rng.next_u32() % 7) as usize;
            let mut dets = Vec::with_capacity(count);
            for _ in 0..count {
                let rect = if rng.next_u32().is_multiple_of(25) {
                    // Occasionally inject invalid boxes to confirm they never panic or corrupt state.
                    Rect {
                        x: f32::NAN,
                        y: 0.2,
                        w: 0.1,
                        h: 0.1,
                    }
                } else {
                    let x = rng.next_range(0.0, 0.75);
                    let y = rng.next_range(0.0, 0.75);
                    let w = rng.next_range(0.05, 0.25);
                    let h = rng.next_range(0.05, 0.25);
                    Rect::new(x, y, w, h).unwrap()
                };
                let confidence = if rng.next_u32().is_multiple_of(30) {
                    f32::NAN
                } else {
                    rng.next_range(0.05, 0.99)
                };
                let class = classes[(rng.next_u32() as usize) % classes.len()];
                dets.push(sw_track::Detection {
                    rect,
                    confidence,
                    class,
                });
            }
            let refresh = rng.next_u32().is_multiple_of(4);

            let upd_a = tr_a.update(t, dets.clone(), refresh);
            let upd_b = tr_b.update(t, dets, refresh);
            assert_eq!(upd_a, upd_b);
            assert_eq!(tr_a.busy_class(t), tr_b.busy_class(t));
            assert_eq!(
                tr_a.followup_needed(false, t),
                tr_b.followup_needed(false, t)
            );
            assert_eq!(tr_a.followup_needed(true, t), tr_b.followup_needed(true, t));
            assert_eq!(tr_a.confirmed_at(t), tr_b.confirmed_at(t));

            // Strictly ascending keys in ended; each ended key appears at most once ever.
            let mut prev_ended = None;
            for &(key, _cause) in &upd_a.ended {
                if let Some(p) = prev_ended {
                    assert!(p < key, "ended not strictly ordered by key");
                }
                prev_ended = Some(key);
                assert!(ended_keys.insert(key), "key ended more than once: {key:?}");
                assert!(live_keys.remove(&key), "ended key was not live: {key:?}");
            }

            // Strictly ascending keys in matched; no ended key reappears; no weak birth/tentative match.
            let mut prev_matched = None;
            for m in &upd_a.matched {
                if let Some(p) = prev_matched {
                    assert!(p < m.key, "matched not strictly ordered by key");
                }
                prev_matched = Some(m.key);
                assert!(
                    !ended_keys.contains(&m.key),
                    "ended key appeared in matched: {:?}",
                    m.key
                );
                if live_keys.insert(m.key) {
                    assert!(seen_keys.insert(m.key), "key was reused: {:?}", m.key);
                    assert!(m.strong, "weak detection started a track");
                    assert_eq!(m.hits, 1, "new track must have hits == 1");
                }
                if !m.strong {
                    assert!(
                        m.hits >= settings.confirm_hits,
                        "weak detection matched tentative track"
                    );
                }
            }

            // No two surviving detections of one parent class overlap at or above duplicate_iou.
            for i in 0..upd_a.matched.len() {
                for j in (i + 1)..upd_a.matched.len() {
                    let a = upd_a.matched[i].detection;
                    let b = upd_a.matched[j].detection;
                    if sw_geom::same_parent(a.class, b.class) {
                        assert!(
                            a.rect.iou(b.rect) < settings.duplicate_iou,
                            "same-parent duplicate survived: iou={}",
                            a.rect.iou(b.rect)
                        );
                    }
                }
            }

            assert_eq!(tr_a.len(), live_keys.len());

            for (key, rect) in tr_a.confirmed_at(t) {
                assert!(live_keys.contains(&key));
                assert!(rect.x.is_finite() && rect.y.is_finite());
                assert!(rect.w > 0.0 && rect.h > 0.0);
                assert!(rect.x >= 0.0 && rect.y >= 0.0);
                assert!(rect.right() <= 1.0 && rect.bottom() <= 1.0);
            }
        }
    }
}
