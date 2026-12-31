//! A small recorded day: scripted people and cars through the live analysis step ([`CameraStep`]), stored as the server
//! stores it, then worked out again. When the grouping changes and what is stored doesn't, the first test fails.

use std::collections::{BTreeMap, BTreeSet};

use sw_analysis::{CameraConfig, CameraStep, StepOut};
use sw_analysis_store::{IncidentRow, RunId, SampleRow, TrackRow};
use sw_cadence::Schedule;
use sw_geom::{CellMask, PERSON, Point, Polygon, Rect, Us, VEHICLE, parent, quantise};
use sw_incident::{IncidentEvent, IncidentSettings, RecordClasses, SnapshotPolicy};
use sw_motion::{GRID_H, GRID_W, Luma, MotionParams};
use sw_replay::{Day, Event, How, Track, Unknown, Verdict, alerts, place, regroup, verdicts};
use sw_rules::{HouseMode, Rule};
use sw_track::report::{EndReason, Lifecycle, ReportSettings, TrackState, ZoneRule};
use sw_track::rider::RiderSettings;
use sw_track::tracker::TrackerSettings;
use uuid::Uuid;

const SEC: Us = 1_000_000;
const T0: Us = 1_800_000_000 * SEC;
const W: usize = 160;
const H: usize = 90;

/// Something that crosses the picture from `from` to `to` (left edges) in `[start, end)` seconds, its box's lower edge at
/// `bottom`.
#[derive(Clone, Copy)]
struct Walk {
    class: u16,
    start: f64,
    end: f64,
    from: (f32, f32),
    to: (f32, f32),
    confidence: f32,
}

impl Walk {
    fn at(&self, t: Us) -> Option<Rect> {
        let s = (t - T0) as f64 / 1e6;
        if !(self.start..self.end).contains(&s) {
            return None;
        }
        let f = ((s - self.start) / (self.end - self.start)) as f32;
        let x = self.from.0 + (self.to.0 - self.from.0) * f;
        let bottom = self.from.1 + (self.to.1 - self.from.1) * f;
        Rect::new(x, bottom - 0.2, 0.08, 0.2).ok()
    }
}

/// Along the street at the top, from left to right.
fn street(class: u16, start: f64, confidence: f32) -> Walk {
    Walk {
        class,
        start,
        end: start + 8.0,
        from: (0.05, 0.3),
        to: (0.85, 0.3),
        confidence,
    }
}

/// From the street down to the drive.
fn to_the_drive(start: f64) -> Walk {
    Walk {
        class: PERSON,
        start,
        end: start + 12.0,
        from: (0.3, 0.3),
        to: (0.5, 0.95),
        confidence: 0.8,
    }
}

fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Polygon {
    let p = |x, y| Point { x, y };
    Polygon::new(vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)]).unwrap()
}

fn zone(id: u128, polygon: Polygon) -> ZoneRule {
    ZoneRule {
        id: Uuid::from_u128(id),
        polygon,
        classes: vec![],
    }
}

fn drive() -> ZoneRule {
    zone(1, square(0.2, 0.7, 0.8, 1.0))
}

fn incidents() -> IncidentSettings {
    IncidentSettings {
        pre_roll_us: 5 * SEC,
        post_roll_us: 10 * SEC,
        max_len_us: 1_800 * SEC,
        motion_gap_us: 3 * SEC,
        motion_min_us: 2 * SEC,
        motion_max_us: 600 * SEC,
        activity_hold_us: 2 * SEC,
        motion_records: false,
        record_classes: RecordClasses::ANY,
    }
}

fn step(zones: Vec<ZoneRule>) -> CameraStep {
    CameraStep::new(CameraConfig {
        camera_index: 0,
        cameras: 1,
        schedule: Schedule::named("always-10").unwrap(),
        aspect: 16.0 / 9.0,
        motion: MotionParams::default(),
        motion_mask: CellMask::empty(GRID_W, GRID_H),
        detection_masks: vec![],
        zones,
        tiles: 0,
        tracker: TrackerSettings::default(),
        riders: RiderSettings::default(),
        report: ReportSettings::default(),
        incidents: incidents(),
        snapshot: SnapshotPolicy::default(),
        preview: None,
        left_zones: vec![],
        left_params: Default::default(),
        saved_left_states: vec![],
    })
    .unwrap()
}

/// What the server would have stored.
#[derive(Default)]
struct Stored {
    tracks: BTreeMap<Uuid, (TrackState, Vec<SampleRow>)>,
    events: Vec<IncidentRow>,
}

impl Stored {
    fn take(&mut self, out: StepOut) {
        for l in out.report.lifecycle {
            let (Lifecycle::Started(s)
            | Lifecycle::Confirmed(s)
            | Lifecycle::Changed(s)
            | Lifecycle::Ended(s)) = l;
            let samples = self.tracks.remove(&s.id).map_or(vec![], |t| t.1);
            self.tracks.insert(s.id, (s, samples));
        }
        for (id, s) in out.report.stored {
            let row = SampleRow::from_box(s.at_us, s.rect, s.confidence, s.measured, s.still);
            self.tracks.get_mut(&id).unwrap().1.push(row);
        }
        for e in out.incidents {
            let IncidentEvent::Closed(s) = e else {
                continue;
            };
            self.events.push(IncidentRow {
                uuid: s.id,
                run: RunId(1),
                camera: "front".into(),
                kind: "object".into(),
                start_us: s.start_us,
                end_us: s.end_us,
                activity_start_us: s.activity_start_us,
                activity_end_us: s.activity_end_us,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: s.tracks,
                classes: s.classes.iter().map(|&c| (c, parent(c))).collect(),
                zones: s.zones.iter().map(|z| z.to_string()).collect(),
                region: None,
                with_person: None,
            });
        }
    }

    fn day(self, breaks: Vec<Us>) -> Day {
        let tracks = self.tracks.into_values().map(|(s, samples)| Track {
            row: TrackRow {
                uuid: s.id,
                run: RunId(1),
                camera: "front".into(),
                class: s.class,
                start_us: s.start_us,
                last_us: s.last_us,
                end_us: Some(s.last_us),
                end_reason: None,
                confirmed_us: s.confirmed_us,
                moved_us: s.moved_us,
                counted_us: s.counted_us,
                stationary_since_us: s.stationary_since_us,
                max_confidence: quantise(s.max_confidence),
                samples: 0,
            },
            samples,
            zones: s.zones,
        });
        Day {
            tracks: tracks.collect(),
            stored: self.events,
            breaks,
            strong: 0.35,
        }
    }
}

/// `seconds` of `walks`, live, the server restarted at `restart`.
fn live(walks: &[Walk], zones: Vec<ZoneRule>, seconds: i64, restart: Option<i64>) -> Day {
    let mut stored = Stored::default();
    let mut camera = step(zones.clone());
    let mut breaks = vec![];
    for n in 0..seconds * 10 {
        let t = T0 + n * SEC / 10;
        if restart.is_some_and(|s| n == s * 10) {
            stored.take(camera.end(t, EndReason::ServerRestart));
            camera = step(zones.clone());
            breaks.push(t);
        }
        let mut luma = vec![40_u8; W * H];
        for r in walks.iter().filter_map(|w| w.at(t)) {
            let (x0, x1) = ((r.x * W as f32) as usize, (r.right() * W as f32) as usize);
            for y in (r.y * H as f32) as usize..(r.bottom() * H as f32) as usize {
                luma[y * W + x0..y * W + x1.min(W)].fill(220);
            }
        }
        let luma = Luma {
            data: &luma,
            width: W,
            height: H,
            stride: W,
        };
        let out = camera.picture(t, luma, &mut Uuid::new_v4).unwrap();
        stored.take(out.step);
        if let Some(ticket) = out.ticket {
            let seen = walks
                .iter()
                .filter_map(|w| Some((w.at(ticket.at_us)?, w.confidence, w.class)))
                .collect();
            stored.take(camera.detections(&ticket, seen, &mut Uuid::new_v4));
        }
    }
    stored.take(camera.end(T0 + seconds * SEC, EndReason::ServerRestart));
    stored.day(breaks)
}

type Row = (
    Us,
    Us,
    Us,
    Option<Us>,
    BTreeSet<Uuid>,
    Vec<u16>,
    Vec<String>,
);

fn stored(day: &Day) -> Vec<Row> {
    let row = |s: &IncidentRow| {
        let classes = s.classes.iter().map(|c| c.0).collect();
        let tracks = s.tracks.iter().copied().collect();
        let (from, to) = (s.activity_start_us, s.activity_end_us);
        (
            s.start_us,
            from,
            to,
            s.end_us,
            tracks,
            classes,
            s.zones.clone(),
        )
    };
    day.stored.iter().map(row).collect()
}

fn again(events: &[Event]) -> Vec<Row> {
    let row = |e: &Event| {
        let s = &e.state;
        let zones = s.zones.iter().map(|z| z.to_string()).collect();
        let tracks = s.tracks.iter().copied().collect();
        let (from, to) = (s.activity_start_us, s.activity_end_us);
        (
            s.start_us,
            from,
            to,
            s.end_us,
            tracks,
            s.classes.clone(),
            zones,
        )
    };
    events.iter().map(row).collect()
}

fn as_it_was() -> How {
    How::as_it_was(incidents())
}

/// The plan's first test: with nothing changed the day gives exactly its events, those a restart cut in two included.
#[test]
fn an_unchanged_day_gives_exactly_its_events() {
    let walks = [
        street(VEHICLE, 1.0, 0.8),
        to_the_drive(40.0),
        street(PERSON, 45.0, 0.6),
        // One event but for the restart at 84 s.
        street(PERSON, 80.0, 0.7),
        // Too faint to start a box.
        street(PERSON, 110.0, 0.3),
    ];
    let day = live(&walks, vec![drive()], 130, Some(84));
    assert_eq!(day.stored.len(), 4);
    assert_eq!(day.stored[1].zones.len(), 1);
    let got = regroup(&day, &as_it_was(), Unknown::Passes);
    assert_eq!(again(&got), stored(&day));
    // The same with the zones worked out from their outlines in place of the stored entries.
    let how = How {
        zones: Some(vec![drive()]),
        ..as_it_was()
    };
    assert_eq!(again(&regroup(&day, &how, Unknown::Passes)), stored(&day));
    // Without the restart's time it would be one event.
    let day = Day {
        breaks: vec![],
        ..day
    };
    assert_eq!(regroup(&day, &as_it_was(), Unknown::Passes).len(), 3);
}

/// A zone moved from the street to the drive takes in other events, and the same ones are found.
#[test]
fn a_moved_zone_has_other_events_in_it() {
    let walks = [street(VEHICLE, 1.0, 0.8), to_the_drive(40.0)];
    let day = live(&walks, vec![], 70, None);
    let on_the_street = zone(2, square(0.6, 0.1, 1.0, 0.4));
    let how = How {
        zones: Some(vec![on_the_street, drive()]),
        ..as_it_was()
    };
    let got = regroup(&day, &how, Unknown::Passes);
    let zones: Vec<_> = got.iter().map(|e| e.state.zones.clone()).collect();
    assert_eq!(zones, [[Uuid::from_u128(2)], [Uuid::from_u128(1)]]);
    // Marked inside the zone it was in.
    let inside = drive().polygon;
    let at = place(&day, &got[1].state, Some(&inside)).unwrap();
    assert!(inside.contains(at));
}

/// A mask over the street: the car goes, whoever walks on to the drive can't be told to go, and someone on the drive all
/// along stays.
#[test]
fn a_mask_takes_away_what_is_under_it() {
    let beside = Walk {
        from: (0.2, 0.9),
        to: (0.8, 0.9),
        ..street(PERSON, 80.0, 0.8)
    };
    let walks = [street(VEHICLE, 1.0, 0.8), to_the_drive(40.0), beside];
    let day = live(&walks, vec![], 100, None);
    let before = regroup(&day, &as_it_was(), Unknown::Passes);
    let how = How {
        masks: vec![square(0.0, 0.0, 1.0, 0.8)],
        less_movement: true,
        ..as_it_was()
    };
    let after = |unknown| regroup(&day, &how, unknown);
    let got = verdicts(&before, &after(Unknown::Passes), &after(Unknown::Fails));
    assert_eq!(got[0], Verdict::Goes);
    assert_ne!(got[1], Verdict::Goes);
    assert_eq!(got[2], Verdict::Stays);
}

/// A higher confidence: a faint one goes, a sure one stays, and one that was only just seen often enough might go.
#[test]
fn a_higher_confidence_takes_away_the_faint_ones() {
    let walks = [
        street(PERSON, 1.0, 0.5),
        street(PERSON, 40.0, 0.8),
        street(PERSON, 80.0, 0.5),
    ];
    let mut day = live(&walks, vec![], 110, None);
    // Two sightings over the new confidence: with the first one, which isn't stored, there may have been three.
    let last = day.stored[2].tracks[0];
    let track = day.tracks.iter_mut().find(|t| t.row.uuid == last).unwrap();
    for s in &mut track.samples[5..7] {
        s.confidence = quantise(0.7);
    }
    let before = regroup(&day, &as_it_was(), Unknown::Passes);
    let how = How {
        strong_confidence: Some(0.6),
        ..as_it_was()
    };
    let after = |unknown| regroup(&day, &how, unknown);
    assert_eq!(
        verdicts(&before, &after(Unknown::Passes), &after(Unknown::Fails)),
        [Verdict::Goes, Verdict::Stays, Verdict::Unsure]
    );
}

/// Someone seen well only where the mask is, and faintly after it: faint sightings never begin anything, so the event goes.
#[test]
fn what_is_left_beside_a_mask_must_be_sure_enough_to_begin_with() {
    let mut day = live(&[street(PERSON, 1.0, 0.8)], vec![], 30, None);
    for s in &mut day.tracks[0].samples {
        if s.x >= quantise(0.4) {
            s.confidence = quantise(0.2);
        }
    }
    let before = regroup(&day, &as_it_was(), Unknown::Passes);
    let how = How {
        masks: vec![square(0.0, 0.0, 0.5, 1.0)],
        ..as_it_was()
    };
    let after = |unknown| regroup(&day, &how, unknown);
    assert_eq!(
        verdicts(&before, &after(Unknown::Passes), &after(Unknown::Fails)),
        [Verdict::Goes]
    );
}

fn rule(zones: &[&ZoneRule], cooldown_us: Us) -> Rule {
    Rule {
        id: "rule".into(),
        enabled: true,
        cameras: vec![],
        classes: vec![PERSON],
        zones: zones.iter().map(|z| z.id.to_string()).collect(),
        kinds: vec![],
        left_objects: false,
        modes: vec![],
        schedule: None,
        cooldown_us,
    }
}

/// A rule's wait holds back the second person, and a zone reached well after the event began still sends its alert, at that
/// moment.
#[test]
fn a_rule_sends_its_alerts_with_its_wait_and_when_its_zone_is_reached() {
    let walks = [
        street(VEHICLE, 1.0, 0.8),
        street(PERSON, 30.0, 0.8),
        to_the_drive(60.0),
        street(PERSON, 110.0, 0.8),
    ];
    let day = live(&walks, vec![drive()], 140, None);
    let events = regroup(&day, &as_it_was(), Unknown::Passes);
    assert_eq!(events.len(), 4);
    let sent = |rule: &Rule| -> Vec<(Uuid, Us)> {
        alerts(rule, "front", &events, &[], false, |_| None)
            .unwrap()
            .iter()
            .map(|a| (a.event, a.at_us))
            .collect()
    };
    let start = |n: usize| (events[n].state.id, events[n].state.activity_start_us);
    assert_eq!(sent(&rule(&[], 0)), [start(1), start(2), start(3)]);
    assert_eq!(sent(&rule(&[], 60 * SEC)), [start(1), start(3)]);
    let reached = sent(&rule(&[&drive()], 0));
    assert_eq!(reached.len(), 1);
    assert_eq!(reached[0].0, events[2].state.id);
    assert!(reached[0].1 > events[2].state.activity_start_us + 4 * SEC);
    // At the run that saw it, also when nothing was active by then and the event's last activity stood still.
    let mut still = events[2].clone();
    for (_, state) in &mut still.history {
        state.activity_end_us = state.activity_start_us;
    }
    let again = alerts(&rule(&[&drive()], 0), "front", &[still], &[], false, |_| {
        None
    })
    .unwrap();
    assert_eq!(again[0].at_us, reached[0].1);
}

/// A rule for Away sends what began while it was Away, and everything of a time when it isn't known.
#[test]
fn a_rule_for_away_goes_by_the_mode_of_that_day() {
    let walks = [street(PERSON, 1.0, 0.8), street(PERSON, 40.0, 0.8)];
    let day = live(&walks, vec![], 70, None);
    let events = regroup(&day, &as_it_was(), Unknown::Passes);
    assert_eq!(events.len(), 2);
    let second = events[1].state.activity_start_us;
    let away = Rule {
        modes: vec![HouseMode::Away],
        ..rule(&[], 0)
    };
    let sent = |mode: &dyn Fn(Us) -> Option<HouseMode>| {
        alerts(&away, "front", &events, &[], false, mode)
            .unwrap()
            .len()
    };
    let switched = |before: Option<HouseMode>| {
        move |at| {
            if at < second {
                before
            } else {
                Some(HouseMode::Away)
            }
        }
    };
    assert_eq!(sent(&switched(Some(HouseMode::Home))), 1);
    assert_eq!(sent(&switched(None)), 2);
    assert_eq!(sent(&|_| Some(HouseMode::Home)), 0);
}
