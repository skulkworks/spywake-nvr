//! Gathering the events of a look at kept video whole, as live analysis stores them: with their tracks, the tracks' samples
//! and a picture.
//!
//! Live, a track is stored once and belongs to every event it was in. Here each event gets a copy of its own of the part of
//! the track that lies in it, under an id nothing else has: events are added one by one, some of them never, and each can
//! be taken away without a look at the others.

use std::collections::HashMap;

use sw_analysis_store::{
    FoundEvent, FoundTrack, Image, NewSnapshot, NewSubject, RunId, SampleRow, TrackRow,
};
use sw_geom::{Rect, Us};
use sw_incident::{CloseReason, IncidentState, Kind};
use sw_track::report::{EndReason, Lifecycle, ReportOut, Sample, TrackState};
use sw_vision::{Picture, Still, StillEncoder};
use uuid::Uuid;

use super::check::subject_of;
use crate::camera::{SnapshotAsk, SnapshotBox};
use crate::outputs::{SNAPSHOT_QUALITY, SNAPSHOT_WIDTHS, convert, subject};

struct Track {
    state: TrackState,
    samples: Vec<Sample>,
}

/// An event's picture in the sizes it is stored in.
struct Snapshot {
    at_us: Us,
    boxes: Vec<SnapshotBox>,
    stills: Vec<Still>,
    subject: Option<(Rect, Still)>,
}

/// What one side of a [`check`](super::check::check) finds, kept until it is taken.
#[derive(Default)]
pub struct Gather {
    tracks: HashMap<Uuid, Track>,
    snapshots: HashMap<Uuid, Snapshot>,
    /// Since when an event with something recognised has been under way.
    open: Option<Us>,
    over: Vec<Gathered>,
}

/// An event that is over, with something recognised in it.
pub struct Gathered {
    state: IncidentState,
    /// The part of its tracks in it, in the order they joined.
    tracks: Vec<FoundTrack>,
    snapshot: Option<Snapshot>,
}

impl Gather {
    /// Notes what became of the tracks.
    pub fn told(&mut self, report: &ReportOut) {
        for told in &report.lifecycle {
            let (Lifecycle::Started(state)
            | Lifecycle::Confirmed(state)
            | Lifecycle::Changed(state)
            | Lifecycle::Ended(state)) = told;
            let track = self.tracks.entry(state.id).or_insert_with(|| Track {
                state: state.clone(),
                samples: Vec::new(),
            });
            track.state = state.clone();
        }
        for (id, sample) in &report.stored {
            if let Some(track) = self.tracks.get_mut(id) {
                track.samples.push(*sample);
            }
        }
    }

    /// Keeps `picture` for the event `ask` names, in place of one before it.
    pub fn picture(
        &mut self,
        ask: &SnapshotAsk,
        picture: &Picture,
        encoder: &mut dyn StillEncoder,
    ) {
        if ask.motion.is_some() {
            return;
        }
        let mut widths: Vec<u16> = SNAPSHOT_WIDTHS
            .iter()
            .map(|w| (*w).min(picture.width()))
            .collect();
        widths.dedup();
        let stills = widths
            .into_iter()
            .map(|width| encoder.encode(picture, width, SNAPSHOT_QUALITY));
        let Ok(stills) = stills.collect::<Result<Vec<_>, _>>() else {
            return;
        };
        // One that can't be cut leaves the picture without, as live.
        let subject = subject_of(ask, picture).and_then(|crop| {
            let cut = subject::cut(picture, crop)?;
            let still = encoder.encode(&cut, crop.encode_width(), SNAPSHOT_QUALITY);
            Some((crop.region(picture.width(), picture.height()), still.ok()?))
        });
        let snapshot = Snapshot {
            at_us: ask.at_us,
            boxes: ask.boxes.clone(),
            stills,
            subject,
        };
        self.snapshots.insert(ask.incident, snapshot);
    }

    /// An event with something recognised began.
    pub fn opened(&mut self, start_us: Us) {
        self.open = Some(start_us);
    }

    /// An event is over. One with only motion is not gathered.
    pub fn found(&mut self, state: IncidentState) {
        if state.kind != Kind::Object {
            return;
        }
        self.open = None;
        let snapshot = self.snapshots.remove(&state.id);
        let ids = state.tracks.iter();
        let tracks = ids
            .filter_map(|id| self.tracks.get(id).and_then(|t| part(t, &state)))
            .collect();
        self.over.push(Gathered {
            state,
            tracks,
            snapshot,
        });
    }

    /// Up to when everything is known once `at_us` has been looked at: before the event under way, and `slack_us` before
    /// what could still turn out to be one.
    pub fn settled_us(&self, at_us: Us, slack_us: Us) -> Us {
        let open = self.open.map_or(at_us, |open| open.min(at_us));
        open.saturating_sub(slack_us)
    }

    /// The events that are over, and forgets what lies before `settled_us`.
    pub fn take(&mut self, settled_us: Us) -> Vec<Gathered> {
        // An event starts some seconds before what is seen in it, and has no samples there.
        self.tracks.retain(|_, track| {
            track.samples.retain(|s| s.at_us >= settled_us);
            track.state.end.is_none() || !track.samples.is_empty()
        });
        std::mem::take(&mut self.over)
    }
}

/// The part of a track that lies in an event, `None` when it was never seen there.
fn part(track: &Track, event: &IncidentState) -> Option<FoundTrack> {
    let end_us = event.end_us.unwrap_or(event.activity_end_us);
    let within = |at: Us| (event.start_us..=end_us).contains(&at);
    let samples: Vec<&Sample> = track.samples.iter().filter(|s| within(s.at_us)).collect();
    let (first_us, last_us) = (samples.first()?.at_us, samples.last()?.at_us);
    let here = |at: Option<Us>| at.filter(|at| *at <= last_us).map(|at| at.max(first_us));
    let state = &track.state;
    let confidence = samples.iter().map(|s| s.confidence).fold(0.0, f32::max);
    Some(FoundTrack {
        row: TrackRow {
            start_us: first_us,
            last_us,
            end_us: Some(last_us),
            end_reason: Some(state.end.unwrap_or(EndReason::Lost).as_str().to_owned()),
            confirmed_us: here(state.confirmed_us),
            moved_us: here(state.moved_us),
            counted_us: here(state.counted_us),
            stationary_since_us: here(state.stationary_since_us),
            max_confidence: sw_geom::quantise(confidence),
            ..convert::track_row("", RunId(0), state)
        },
        zones: state
            .zones
            .iter()
            .filter(|(_, at)| *at <= last_us)
            .map(|(zone, at)| (zone.hyphenated().to_string(), (*at).max(first_us)))
            .collect(),
        samples: samples
            .into_iter()
            .map(|s| SampleRow::from_box(s.at_us, s.rect, s.confidence, s.measured, s.still))
            .collect(),
    })
}

impl Gathered {
    /// When the event was going on: its activity.
    pub fn span(&self) -> (Us, Us) {
        (self.state.activity_start_us, self.state.activity_end_us)
    }

    /// When the event starts, with what is kept before the activity.
    pub fn start_us(&self) -> Us {
        self.state.start_us
    }

    /// Its tracks.
    pub fn tracks(&self) -> &[FoundTrack] {
        &self.tracks
    }

    /// The event of `camera` to store, with only the tracks that `keep` says, in their order. `None` without any.
    pub fn event(self, camera: &str, keep: &[bool]) -> Option<FoundEvent> {
        let Gathered {
            mut state,
            tracks,
            snapshot,
        } = self;
        let mut ids: HashMap<Uuid, Uuid> = HashMap::new();
        let mut kept = Vec::with_capacity(tracks.len());
        for (mut track, _) in tracks.into_iter().zip(keep).filter(|(_, keep)| **keep) {
            let id = Uuid::new_v4();
            ids.insert(track.row.uuid, id);
            track.row.uuid = id;
            track.row.camera = camera.to_owned();
            kept.push(track);
        }
        if kept.is_empty() {
            return None;
        }
        state.id = Uuid::new_v4();
        // Where the video that was looked at ends, not a server that stopped.
        if state.close == Some(CloseReason::ServerRestart) {
            state.close = Some(CloseReason::Ended);
        }
        state.tracks = kept.iter().map(|t| t.row.uuid).collect();
        state.classes = kept.iter().map(|t| t.row.class).collect();
        state.classes.sort_unstable();
        state.classes.dedup();
        let entered = |zone: &Uuid| {
            let zone = zone.hyphenated().to_string();
            kept.iter().any(|t| t.zones.iter().any(|(z, _)| *z == zone))
        };
        state.zones.retain(entered);
        state.snapshot = snapshot.is_some().then(Uuid::new_v4);
        let snapshot = snapshot.zip(state.snapshot).map(|(snapshot, id)| {
            let boxes: Vec<SnapshotBox> = snapshot
                .boxes
                .iter()
                .filter_map(|b| {
                    let track = *ids.get(&b.track)?;
                    // An animal may have got its name, or lost one, since the picture was taken.
                    let class = kept.iter().find(|t| t.row.uuid == track)?.row.class;
                    Some(SnapshotBox { track, class, ..*b })
                })
                .collect();
            let image = |still: Still| Image {
                width: still.width,
                height: still.height,
                bytes: still.bytes,
            };
            let media_type = snapshot
                .stills
                .first()
                .map_or("image/webp", |s| s.media_type);
            let new = NewSnapshot {
                uuid: id,
                incident: state.id,
                camera: camera.to_owned(),
                at_us: snapshot.at_us,
                media_type: media_type.to_owned(),
                boxes_json: convert::boxes_json(&boxes),
                subject: snapshot.subject.map(|(region, still)| NewSubject {
                    region,
                    image: image(still),
                }),
            };
            (new, snapshot.stills.into_iter().map(image).collect())
        });
        Some(FoundEvent {
            incident: convert::incident_row(camera, RunId(0), &state),
            tracks: kept,
            snapshot,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_track::report::{Op, Sample};

    const SEC: Us = 1_000_000;

    fn track(id: Uuid, class: u16, end: Option<EndReason>) -> TrackState {
        TrackState {
            id,
            class,
            start_us: 0,
            last_us: 100 * SEC,
            last_rect: Rect::new(0.1, 0.1, 0.2, 0.2).unwrap(),
            max_confidence: 0.99,
            confirmed_us: Some(SEC),
            moved_us: Some(2 * SEC),
            counted_us: Some(2 * SEC),
            stationary_since_us: Some(90 * SEC),
            zones: vec![
                (Uuid::from_u128(7), 3 * SEC),
                (Uuid::from_u128(8), 80 * SEC),
            ],
            samples: 101,
            end,
        }
    }

    fn event(tracks: Vec<Uuid>, from: Us, to: Us) -> IncidentState {
        IncidentState {
            id: Uuid::from_u128(99),
            kind: Kind::Object,
            start_us: (from - 5) * SEC,
            end_us: Some((to + 10) * SEC),
            activity_start_us: from * SEC,
            activity_end_us: to * SEC,
            tracks,
            classes: vec![1, 201],
            zones: vec![Uuid::from_u128(7)],
            entered: vec![],
            turned: Vec::new(),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: true,
            close: Some(CloseReason::ServerRestart),
            region: None,
            with_person: None,
        }
    }

    #[test]
    fn an_event_has_its_own_part_of_each_track_and_no_other() {
        let (walker, car) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut gather = Gather::default();
        let rect = Rect::new(0.1, 0.1, 0.2, 0.2).unwrap();
        let seen = |id: Uuid, from: Us, to: Us| {
            (from..=to).map(move |s| {
                let sample = Sample {
                    at_us: s * SEC,
                    rect,
                    confidence: if s < 60 { 0.5 } else { 0.9 },
                    measured: true,
                    still: false,
                };
                (id, sample)
            })
        };
        gather.told(&ReportOut {
            sample_us: 0,
            ops: Vec::<Op>::new(),
            lifecycle: vec![
                Lifecycle::Ended(track(walker, 1, Some(EndReason::Lost))),
                Lifecycle::Confirmed(track(car, 201, None)),
            ],
            stored: seen(walker, 0, 100).chain(seen(car, 0, 100)).collect(),
        });
        gather.opened(40 * SEC);
        assert_eq!(gather.settled_us(100 * SEC, 10 * SEC), 30 * SEC);
        gather.found(event(vec![walker, car], 40, 45));
        assert_eq!(gather.settled_us(100 * SEC, 10 * SEC), 90 * SEC);
        // Both tracks go on in the next event, which has a part of its own.
        gather.found(event(vec![walker, car], 70, 75));

        let mut over = gather.take(90 * SEC).into_iter();
        let (first, second) = (over.next().unwrap(), over.next().unwrap());
        assert_eq!(first.span(), (40 * SEC, 45 * SEC));
        let first = first.event("cam", &[true, true]).unwrap();
        let second = second.event("cam", &[true, false]).unwrap();
        let row = &first.tracks[0].row;
        // From five seconds before what happened to ten after it.
        assert_eq!((row.start_us, row.last_us), (35 * SEC, 55 * SEC));
        assert_eq!(first.tracks[0].samples.len(), 21);
        assert_eq!(
            (row.confirmed_us, row.stationary_since_us),
            (Some(35 * SEC), None)
        );
        assert_eq!(row.max_confidence, sw_geom::quantise(0.5));
        assert_eq!(
            first.tracks[0].zones,
            [(Uuid::from_u128(7).to_string(), 35 * SEC)]
        );
        assert_eq!(first.incident.end_reason.as_deref(), Some("ended"));
        // The one left out takes its class with it, and no id is anywhere twice.
        assert_eq!(second.incident.classes, [(1, 1)]);
        assert_eq!(second.incident.tracks, [second.tracks[0].row.uuid]);
        let tracks = first.tracks.iter().chain(&second.tracks);
        let mut ids: Vec<Uuid> = tracks.map(|t| t.row.uuid).collect();
        ids.extend([walker, car, first.incident.uuid, second.incident.uuid]);
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all);
        // What lies before is forgotten, the car that is still there isn't.
        assert!(gather.take(200 * SEC).is_empty());
        assert_eq!(gather.tracks.len(), 1);
        assert!(gather.tracks[&car].samples.is_empty());
    }
}
