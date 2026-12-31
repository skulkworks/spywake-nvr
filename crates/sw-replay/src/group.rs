//! A day's tracks grouped into events again.

use std::collections::BTreeMap;

use sw_analysis_store::{IncidentRow, SampleRow, StoredDay, TrackRow};
use sw_geom::{Polygon, Rect, Us, dequantise, quantise};
use sw_incident::{CloseReason, IncidentEvent, IncidentSettings, IncidentState, Incidents, Member};
use sw_track::report::{ReportSettings, ZoneRule, zones_entered};
use sw_track::tracker::TrackerSettings;
use uuid::Uuid;

/// The time a mask's cautious pass leaves between two sightings: without movement the detector looks once a second.
const STEADY_US: Us = 1_000_000;

/// A stored track, its samples and the zones it was stored with.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// The stored row.
    pub row: TrackRow,
    /// Every stored sample, in time order.
    pub samples: Vec<SampleRow>,
    /// The zones it entered live, with when.
    pub zones: Vec<(Uuid, Us)>,
}

/// One camera's stored tracks and events.
#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    /// Every track that could be part of the day's events.
    pub tracks: Vec<Track>,
    /// The stored events that began in the day, of every kind, in start order.
    pub stored: Vec<IncidentRow>,
    /// After each of these, live analysis started again with nothing.
    pub breaks: Vec<Us>,
    /// The confidence that was enough to start a box that day.
    pub strong: f32,
}

impl Day {
    /// The day as the store gives it. `strong`: the confidence that was enough to start a box that day.
    pub fn new(stored: StoredDay, strong: f32) -> Day {
        Day {
            tracks: stored
                .tracks
                .into_iter()
                .map(|(record, samples)| Track {
                    row: record.row,
                    samples,
                    zones: record
                        .zones
                        .iter()
                        .filter_map(|(zone, at)| Some((Uuid::parse_str(zone).ok()?, *at)))
                        .collect(),
                })
                .collect(),
            stored: stored.incidents.into_iter().map(|i| i.row).collect(),
            breaks: stored.breaks,
            strong,
        }
    }

    /// Whether `masks` hide anything seen that day that `than` don't.
    pub fn hides_more(&self, masks: &[Polygon], than: &[Polygon]) -> bool {
        self.tracks
            .iter()
            .flat_map(|t| &t.samples)
            .any(|s| hidden(masks, s) && !hidden(than, s))
    }
}

/// How the day is worked out: everything as it was, unless said otherwise.
#[derive(Clone, Debug)]
pub struct How {
    /// The timing of events.
    pub incidents: IncidentSettings,
    /// The zones, all of them, in place of the stored entries; `None` keeps what is stored.
    pub zones: Option<Vec<ZoneRule>>,
    /// Masks that also hide things from the detector. One that was there that day changes nothing.
    pub masks: Vec<Polygon>,
    /// Movement is hidden that wasn't that day, so the detector would have looked less often.
    pub less_movement: bool,
    /// The confidence below which nothing is used, when it is higher than that day's.
    pub min_confidence: Option<f32>,
    /// The confidence that is enough to start a box, when it is higher than that day's.
    pub strong_confidence: Option<f32>,
}

impl How {
    /// Everything as it was.
    pub fn as_it_was(incidents: IncidentSettings) -> How {
        How {
            incidents,
            zones: None,
            masks: Vec::new(),
            less_movement: false,
            min_confidence: None,
            strong_confidence: None,
        }
    }
}

/// How to take what the store doesn't say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unknown {
    /// It would have passed the change.
    Passes,
    /// It would not have, and a gap the change opens in a track ends it.
    Fails,
}

/// An event of the day worked out again.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// The event once it was over.
    pub state: IncidentState,
    /// The event at each run that changed it, with the time of the run: what was known by then.
    pub history: Vec<(Us, IncidentState)>,
}

/// A stored sample's box.
pub(crate) fn rect(s: &SampleRow) -> Rect {
    Rect {
        x: dequantise(s.x),
        y: dequantise(s.y),
        w: dequantise(s.w),
        h: dequantise(s.h),
    }
}

/// Whether a mask hides the sample from the detector.
fn hidden(masks: &[Polygon], s: &SampleRow) -> bool {
    let at = rect(s).bottom_centre();
    masks.iter().any(|m| m.contains(at))
}

/// A track as the grouping is told of it.
struct Ready {
    id: Uuid,
    class: u16,
    samples: Vec<SampleRow>,
    /// From when it counts, `None` if never.
    counts_from: Option<Us>,
    /// Spans in which it doesn't count after all: from a gap the change opened until it has been seen enough again.
    lost: Vec<(Us, Us)>,
    zones: Vec<(Uuid, Us)>,
}

/// The run from which the track counted. A row from before the store kept it (schema 11) has only `moved_us`, which is
/// put back to the first of the two sightings it takes when they are weak or the track was standing still, while an event
/// begins at the second.
fn counted(track: &Track, strong: f32) -> Option<Us> {
    if track.row.counted_us.is_some() {
        return track.row.counted_us;
    }
    let (confirmed, moved) = (track.row.confirmed_us?, track.row.moved_us?);
    let settings = ReportSettings::default();
    let decided = track
        .samples
        .iter()
        .position(|s| s.at_us == moved)
        .and_then(|at| {
            let strong = track.samples[at].confidence >= quantise(strong);
            let still = at.checked_sub(1).is_some_and(|n| track.samples[n].still);
            let need = if !strong {
                settings.moved_weak_samples
            } else if still {
                settings.stationary_leave_samples
            } else {
                1
            };
            track
                .samples
                .get(at + usize::from(need.saturating_sub(1)))
                .map(|s| s.at_us)
        })
        .unwrap_or(moved);
    Some(confirmed.max(decided))
}

fn ready(track: &Track, how: &How, unknown: Unknown, strong: f32) -> Option<Ready> {
    let keep = |s: &&SampleRow| {
        how.min_confidence
            .is_none_or(|m| s.confidence >= quantise(m))
            && !hidden(&how.masks, s)
    };
    let mut samples: Vec<SampleRow> = track.samples.iter().filter(keep).copied().collect();
    if how.less_movement && unknown == Unknown::Fails {
        // Movement is what makes the detector look ten times a second: of what is left, only one sighting a second is
        // certain.
        let mut last = Us::MIN;
        samples.retain(|s| {
            let keep = s.at_us.saturating_sub(last) >= STEADY_US;
            if keep {
                last = s.at_us;
            }
            keep
        });
    }
    let first = samples.first()?.at_us;
    let mut counts_from = counted(track, strong);
    let mut lost = Vec::new();
    if samples.len() < track.samples.len() || how.strong_confidence.is_some() {
        // Sightings can only have been taken away, so a track never counts earlier than it did.
        // Only a strong sighting counts towards it, also where nothing but a mask or the lowest confidence changed.
        let enough = quantise(how.strong_confidence.unwrap_or(strong));
        let sighting = |from: Us, nth: usize| {
            samples
                .iter()
                .filter(|s| s.at_us >= from && s.confidence >= enough)
                .nth(nth.saturating_sub(1))
                .map(|s| s.at_us)
        };
        // Confirmed at the third strong sighting; the first one stored is the second.
        let need = match unknown {
            Unknown::Passes => 2,
            Unknown::Fails => 3,
        };
        counts_from = counts_from
            .zip(sighting(first, need))
            .map(|(was, now)| was.max(now));
        if unknown == Unknown::Fails {
            let limit = TrackerSettings::default().steady_lost_us.max(1_500_000);
            for pair in samples.windows(2) {
                let (a, b) = (pair[0].at_us, pair[1].at_us);
                // The samples are in time order, and a thing parked all day has very many.
                let next = track.samples.partition_point(|s| s.at_us <= a);
                let opened = track.samples.get(next).is_some_and(|s| s.at_us < b);
                if opened && b - a > limit {
                    lost.push((a + 1, sighting(b, 3).unwrap_or(Us::MAX)));
                }
            }
        }
    }
    let zones = match &how.zones {
        Some(zones) => zones_entered(
            track.row.class,
            samples.iter().map(|s| (s.at_us, rect(s))),
            zones,
            &ReportSettings::default(),
        ),
        None => track.zones.clone(),
    };
    Some(Ready {
        id: track.row.uuid,
        class: track.row.class,
        samples,
        counts_from,
        lost,
        zones,
    })
}

/// Collects the events the grouping gives.
#[derive(Default)]
struct Taken {
    open: Vec<(Us, IncidentState)>,
    out: Vec<Event>,
}

impl Taken {
    fn take(&mut self, at: Us, events: Vec<IncidentEvent>) {
        for e in events {
            match e {
                // One event is open at a time, and each closes before the next opens.
                IncidentEvent::Opened(s) => self.open = vec![(at, s)],
                IncidentEvent::Changed(s) => self.open.push((at, s)),
                IncidentEvent::Closed(state) => self.out.push(Event {
                    state,
                    history: std::mem::take(&mut self.open),
                }),
                _ => {}
            }
        }
    }
}

/// The day's object events with its tracks grouped again as `how` says, in time order.
pub fn regroup(day: &Day, how: &How, unknown: Unknown) -> Vec<Event> {
    let tracks: Vec<Ready> = day
        .tracks
        .iter()
        .filter_map(|t| ready(t, how, unknown, day.strong))
        .collect();
    // The detector runs that gave something, with the tracks seen at each.
    let mut runs: BTreeMap<Us, Vec<usize>> = BTreeMap::new();
    for (i, t) in tracks.iter().enumerate() {
        for s in &t.samples {
            runs.entry(s.at_us).or_default().push(i);
        }
    }
    let hold = how.incidents.activity_hold_us;
    let mut incidents = Incidents::new(how.incidents);
    let mut taken = Taken::default();
    let mut breaks = day.breaks.iter().copied().peekable();
    // The tracks there now, with the place of their newest sample.
    let mut live: BTreeMap<usize, usize> = BTreeMap::new();
    let mut at_last = 0;
    for (&at, seen) in &runs {
        while let Some(b) = breaks.next_if(|&b| b <= at) {
            taken.take(b, incidents.tick(b));
            taken.take(b, incidents.close_all(CloseReason::ServerRestart));
            live.clear();
        }
        // The pictures since the last run would have closed an event whose time was up.
        taken.take(at, incidents.tick(at - 1));
        for &i in seen {
            let newest = tracks[i].samples.partition_point(|s| s.at_us <= at) - 1;
            live.insert(i, newest);
        }
        live.retain(|&i, n| {
            // An ended track is gone; one that ends later is still there, seen or not.
            *n + 1 < tracks[i].samples.len() || at - tracks[i].samples[*n].at_us <= hold
        });
        let members: Vec<Member> = live
            .iter()
            .map(|(&i, &n)| {
                let (t, s) = (&tracks[i], &tracks[i].samples[n]);
                Member {
                    id: t.id,
                    class: t.class,
                    last_us: s.at_us,
                    active: !s.still
                        && t.counts_from.is_some_and(|from| from <= s.at_us)
                        && !t.lost.iter().any(|&(a, b)| a <= s.at_us && s.at_us < b),
                    zones: t
                        .zones
                        .iter()
                        .filter(|(_, entered)| *entered <= at)
                        .map(|&(zone, _)| zone)
                        .collect(),
                    seen: Vec::new(),
                }
            })
            .collect();
        taken.take(at, incidents.observe(at, &members, &mut Uuid::new_v4));
        at_last = at;
    }
    let after = at_last.saturating_add(3_600_000_000);
    taken.take(after, incidents.tick(after));
    taken.out
}
