//! The burned-in overlay rectangles in health (`StreamHealth::osd_rects`): read from each camera with `sw-camera`
//! (through `sw_serve::Server::camera_overlays`, which logs in as a video plan's reads do) and kept per stream.
//!
//! A stream's overlays are read once it is live, again whenever it comes back live (a camera that restarted its
//! stream may have had its overlays moved), and every hour ([`REREAD`]) while it stays live. A failed read starts
//! a five-minute cooldown ([`COOLDOWN`]) for the whole camera, both streams, on the monotonic clock: no read of that
//! camera starts inside it, whether its streams stay live or go and come back, so a camera whose streams keep
//! reconnecting while its management interface does not answer is not logged in to on every reconnect. When both of
//! a camera's streams are due, the one read last waits for the other, so a main stream whose reads keep failing
//! never keeps the sub stream (the one analysis usually masks) from being read after each cooldown. One read
//! runs at a time, on its own task, so the engine's sample never waits for a camera; a read still running after
//! [`READ_LIMIT`] counts as failed and the next camera's read may start. A stream whose camera has no management
//! address or credential has no rectangles, as before.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_api::{Id, OsdRect, StreamHealth, StreamState};
use sw_media::StreamKind;
use sw_serve::OverlayRefreshes;

/// How often a live stream's overlays are read again.
const REREAD: Duration = Duration::from_secs(3_600);
/// How long no read of a camera starts after one of its reads failed.
const COOLDOWN: Duration = Duration::from_secs(300);
/// How long a read may run before it counts as failed and stops holding the queue. A read is bounded below this
/// (the vault's lock wait, the login reservation's wait and the camera work's own limit), so this is a last guard.
const READ_LIMIT: Duration = Duration::from_secs(120);

/// A stream: its camera, and whether it is the main stream (`StreamKind` has no order).
type Key = (Id, bool);
type Outcome = Result<Vec<OsdRect>, &'static str>;
/// Where a read's task leaves its outcome.
type Slot = Arc<Mutex<Option<Result<sw_serve::CameraOverlayRead, &'static str>>>>;

/// What is known of one stream's overlays.
#[derive(Default)]
struct Known {
    rects: Vec<OsdRect>,
    /// The last read that answered: when it started, and the start of the live interval it was for.
    read: Option<(Instant, i64)>,
}

/// Which read is due when, without the reads themselves.
#[derive(Default)]
struct Schedule {
    known: BTreeMap<Key, Known>,
    /// When each camera's cooldown after its last failed read ends; kept until a read of the camera answers, so a
    /// camera that keeps failing is logged once.
    cooling: BTreeMap<Id, Instant>,
    /// Whether each camera's last finished read was of its main stream.
    last: BTreeMap<Id, bool>,
}

impl Schedule {
    fn accept(
        &self,
        refresh: &mut OverlayRefreshes,
        key: &Key,
        started: Instant,
        read: Result<sw_serve::CameraOverlayRead, &'static str>,
    ) -> Option<Outcome> {
        if refresh.get(key).is_some_and(|after| started < *after) {
            return None;
        }
        Some(read.map(|mut read| {
            refresh.remove(key);
            if let Some(known) = self.known.get(key) {
                for old in &known.rects {
                    if !read.off.contains(&old.kind.as_str())
                        && !read.rects.iter().any(|new| new.kind == old.kind)
                    {
                        read.rects.push(old.clone());
                    }
                }
            }
            read.rects
        }))
    }

    /// Records the outcome of a read of `key` that started at `started` for the live interval `live_since`;
    /// returns whether it is the camera's first failure since its last answered read (so it is logged once).
    fn finish(&mut self, key: &Key, live_since: i64, started: Instant, outcome: Outcome) -> bool {
        self.last.insert(key.0.clone(), key.1);
        match outcome {
            Ok(rects) => {
                let known = self.known.entry(key.clone()).or_default();
                known.rects = rects;
                known.read = Some((started, live_since));
                self.cooling.remove(&key.0);
                false
            }
            Err(_) => self
                .cooling
                .insert(key.0.clone(), Instant::now().max(started) + COOLDOWN)
                .is_none(),
        }
    }

    /// Forgets streams no longer recorded and returns the first of `streams` (each with the start of its live
    /// interval, `None` when it is not live) whose read is due at `now`, with the start of its live interval. When
    /// that camera's other stream is due too and this one was read last, the other goes first.
    fn due<'a>(
        &mut self,
        refresh: &mut OverlayRefreshes,
        streams: impl IntoIterator<Item = (&'a Id, StreamKind, Option<i64>)>,
        now: Instant,
    ) -> Option<(Key, i64)> {
        let mut present = BTreeSet::new();
        let mut due: Vec<(Key, i64)> = Vec::new();
        for (camera, kind, live_since) in streams {
            let key = key(camera, kind);
            present.insert(key.clone());
            let Some(live_since) = live_since else {
                continue;
            };
            let stale = self
                .known
                .get(&key)
                .and_then(|k| k.read)
                .is_none_or(|(at, since)| {
                    since != live_since || now.saturating_duration_since(at) >= REREAD
                });
            let pending = refresh.get(&key);
            let cooling = self.cooling.get(camera).is_some_and(|until| {
                now < *until && pending.is_none_or(|after| *after <= *until - COOLDOWN)
            });
            if (stale || pending.is_some()) && !cooling {
                due.push((key, live_since));
            }
        }
        self.known.retain(|key, _| present.contains(key));
        refresh.retain(|key, _| present.contains(key));
        self.cooling
            .retain(|camera, _| present.iter().any(|(c, _)| c == camera));
        self.last
            .retain(|camera, _| present.iter().any(|(c, _)| c == camera));
        if due.iter().any(|(key, _)| refresh.contains_key(key)) {
            due.retain(|(key, _)| refresh.contains_key(key));
        }
        let first = due.first()?.0.clone();
        let other = due
            .iter()
            .position(|(k, _)| k.0 == first.0 && k.1 != first.1);
        let pick = match other {
            Some(i) if self.last.get(&first.0) == Some(&first.1) => i,
            _ => 0,
        };
        Some(due.swap_remove(pick))
    }
}

/// The overlay rectangles of the recorder's streams.
pub struct Overlays {
    api: Arc<sw_serve::Server>,
    schedule: Schedule,
    /// The read in flight: its stream, the live interval it is for, when it started, and its outcome's slot.
    reading: Option<(Key, i64, Instant, Slot)>,
}

impl Overlays {
    pub fn new(api: Arc<sw_serve::Server>) -> Self {
        Self {
            api,
            schedule: Schedule::default(),
            reading: None,
        }
    }

    /// The rectangles last read for a stream; none before the first read.
    pub fn rects(&self, camera: &Id, kind: StreamKind) -> Vec<OsdRect> {
        self.schedule
            .known
            .get(&key(camera, kind))
            .map(|k| k.rects.clone())
            .unwrap_or_default()
    }

    /// Whether a verified text change is waiting for a fresh hardware read.
    pub fn pending(&self, camera: &Id, kind: StreamKind) -> bool {
        self.api
            .overlay_refreshes()
            .contains_key(&key(camera, kind))
    }

    /// Every stream's rectangles as last read, by camera and whether it is the main stream: what analysis masks.
    pub fn all(&self) -> crate::analysis::OverlayRects {
        self.schedule
            .known
            .iter()
            .map(|((camera, main), k)| ((camera.as_str().to_owned(), *main), k.rects.clone()))
            .collect()
    }

    /// Takes a finished read, forgets streams no longer recorded, and starts the next read that is due among
    /// `streams` (each stream's health as just sampled). Must run inside the server's tokio runtime.
    pub fn sample<'a>(
        &mut self,
        streams: impl IntoIterator<Item = (&'a Id, StreamKind, &'a StreamHealth)>,
    ) {
        let now = Instant::now();
        let finished = self.reading.as_ref().and_then(|(_, _, started, slot)| {
            let outcome = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            outcome.or_else(|| {
                (now.saturating_duration_since(*started) >= READ_LIMIT).then_some(Err("timed_out"))
            })
        });
        // Hold the same lock as the writer until the result has been merged.
        let mut refresh = self.api.overlay_refreshes();
        if let Some(outcome) = finished
            && let Some((key, live_since, started, _)) = self.reading.take()
            && let Some(outcome) = self.schedule.accept(&mut refresh, &key, started, outcome)
        {
            let why = outcome.as_ref().err().copied();
            if self.schedule.finish(&key, live_since, started, outcome)
                && let Some(why) = why
            {
                eprintln!(
                    "camera {}: overlays not read ({why}) from its {} stream; no read of the camera for {} minutes",
                    key.0.as_str(),
                    if key.1 { "main" } else { "sub" },
                    COOLDOWN.as_secs() / 60
                );
            }
        }
        let due = self.schedule.due(
            &mut refresh,
            streams.into_iter().map(|(camera, kind, health)| {
                let live =
                    matches!(health.state, StreamState::Live).then(|| i64::from(health.since_us));
                (camera, kind, live)
            }),
            now,
        );
        drop(refresh);
        if self.reading.is_some() {
            return;
        }
        let Some((key, live_since)) = due else { return };
        let started = Instant::now();
        let slot: Slot = Arc::new(Mutex::new(None));
        let (api, out, (camera, main)) = (self.api.clone(), slot.clone(), key.clone());
        tokio::spawn(async move {
            let profile = if main {
                sw_api::Profile::Main
            } else {
                sw_api::Profile::Sub
            };
            let outcome = api.camera_overlays(&camera, profile).await;
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        });
        self.reading = Some((key, live_since, started, slot));
    }
}

fn key(camera: &Id, kind: StreamKind) -> Key {
    (camera.clone(), kind == StreamKind::Main)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        format!("c0000000-0000-4000-8000-0000000000{n:02x}")
            .try_into()
            .unwrap()
    }

    /// Both streams of `camera`, live since `since` (or not live).
    fn both(camera: &Id, since: Option<i64>) -> Vec<(&Id, StreamKind, Option<i64>)> {
        vec![
            (camera, StreamKind::Main, since),
            (camera, StreamKind::Sub, since),
        ]
    }

    #[test]
    fn a_failed_read_cools_the_whole_camera_down_however_its_streams_reconnect() {
        let (a, mut s) = (id(1), Schedule::default());
        let t0 = Instant::now();
        let (key, since) = s
            .due(&mut OverlayRefreshes::new(), both(&a, Some(1)), t0)
            .unwrap();
        assert_eq!(key, (a.clone(), true));
        assert!(s.finish(&key, since, t0, Err("camera_unavailable")));
        // The streams keep going away and coming back live, each time with a new live interval: no read of either
        // stream starts inside the cooldown.
        for step in 1..300u64 {
            let at = t0 + Duration::from_secs(step);
            let since = (step % 2 == 0).then_some(step as i64 * 1_000_000);
            assert_eq!(
                s.due(&mut OverlayRefreshes::new(), both(&a, since), at),
                None,
                "read due {step} s after the failure"
            );
        }
        // After it, the camera is read again; a second failure is not logged again and starts a new cooldown.
        let after = Instant::now() + COOLDOWN;
        let (key, since) = s
            .due(
                &mut OverlayRefreshes::new(),
                both(&a, Some(400_000_000)),
                after,
            )
            .unwrap();
        assert!(!s.finish(&key, since, after, Err("camera_unavailable")));
        let later = Instant::now() + COOLDOWN - Duration::from_secs(1);
        assert_eq!(
            s.due(
                &mut OverlayRefreshes::new(),
                both(&a, Some(401_000_000)),
                later
            ),
            None
        );
    }

    #[test]
    fn after_a_cooldown_the_stream_read_last_waits_for_the_other() {
        let (a, mut s) = (id(1), Schedule::default());
        let t0 = Instant::now();
        // The main stream goes first and fails.
        let (key, since) = s
            .due(&mut OverlayRefreshes::new(), both(&a, Some(1)), t0)
            .unwrap();
        assert_eq!(key, (a.clone(), true));
        s.finish(&key, since, t0, Err("camera_unavailable"));
        // When the cooldown ends both are due, and the sub stream goes first.
        let after = Instant::now() + COOLDOWN;
        let (key, since) = s
            .due(&mut OverlayRefreshes::new(), both(&a, Some(1)), after)
            .unwrap();
        assert_eq!(key, (a.clone(), false));
        s.finish(&key, since, after, Err("camera_unavailable"));
        // And after the next, the main stream again.
        let later = Instant::now() + 2 * COOLDOWN;
        let (key, since) = s
            .due(&mut OverlayRefreshes::new(), both(&a, Some(1)), later)
            .unwrap();
        assert_eq!(key, (a.clone(), true));
        // A main stream that keeps failing leaves the sub stream read: it answered once, so only main is due.
        s.finish(&key, since, later, Err("camera_unavailable"));
        let t = Instant::now() + 3 * COOLDOWN;
        let (key, since) = s
            .due(&mut OverlayRefreshes::new(), both(&a, Some(1)), t)
            .unwrap();
        assert_eq!(key, (a.clone(), false));
        s.finish(&key, since, t, Ok(vec![]));
        assert_eq!(
            s.due(&mut OverlayRefreshes::new(), both(&a, Some(1)), t)
                .unwrap()
                .0,
            (a, true)
        );
    }

    #[test]
    fn a_cooling_camera_does_not_hold_back_another() {
        let (a, b, mut s) = (id(1), id(2), Schedule::default());
        let t0 = Instant::now();
        let streams = || [both(&a, Some(1)), both(&b, Some(1))].concat();
        let (key, since) = s.due(&mut OverlayRefreshes::new(), streams(), t0).unwrap();
        assert_eq!(key.0, a);
        s.finish(&key, since, t0, Err("timed_out"));
        let (key, since) = s.due(&mut OverlayRefreshes::new(), streams(), t0).unwrap();
        assert_eq!(key, (b.clone(), true));
        assert!(!s.finish(&key, since, t0, Ok(vec![])));
        assert_eq!(
            s.due(&mut OverlayRefreshes::new(), streams(), t0)
                .unwrap()
                .0,
            (b, false)
        );
    }

    #[test]
    fn an_answered_read_is_repeated_when_the_stream_comes_back_live_or_after_an_hour() {
        let (a, mut s) = (id(1), Schedule::default());
        let t0 = Instant::now();
        let main = |since| vec![(&a, StreamKind::Main, since)];
        let (key, since) = s
            .due(&mut OverlayRefreshes::new(), main(Some(1)), t0)
            .unwrap();
        s.finish(&key, since, t0, Ok(vec![]));
        assert_eq!(
            s.due(
                &mut OverlayRefreshes::new(),
                main(Some(1)),
                t0 + Duration::from_secs(60)
            ),
            None
        );
        assert_eq!(
            s.due(
                &mut OverlayRefreshes::new(),
                main(None),
                t0 + Duration::from_secs(61)
            ),
            None
        );
        assert!(
            s.due(
                &mut OverlayRefreshes::new(),
                main(Some(2)),
                t0 + Duration::from_secs(62)
            )
            .is_some()
        );
        assert!(
            s.due(&mut OverlayRefreshes::new(), main(Some(1)), t0 + REREAD)
                .is_some()
        );
    }

    #[test]
    fn an_ordinary_read_keeps_the_title_when_only_the_clock_answers() {
        let (camera, mut schedule) = (id(1), Schedule::default());
        let started = Instant::now();
        let key = (camera, true);
        let title = OsdRect {
            kind: "title".into(),
            x: 0.,
            y: 0.,
            width: 0.1,
            height: 0.1,
        };
        schedule.finish(&key, 1, started, Ok(vec![title]));
        let next = started + REREAD;
        let outcome = schedule
            .accept(
                &mut OverlayRefreshes::new(),
                &key,
                next,
                Ok(sw_serve::CameraOverlayRead {
                    rects: vec![],
                    off: vec!["clock"],
                }),
            )
            .unwrap();
        schedule.finish(&key, 1, next, outcome);
        assert_eq!(schedule.known[&key].rects[0].kind, "title");
    }

    #[test]
    fn a_write_after_scheduling_invalidates_the_finished_read() {
        let (camera, mut schedule) = (id(1), Schedule::default());
        let mut refresh = OverlayRefreshes::new();
        let before = Instant::now();
        let (key, since) = schedule
            .due(&mut refresh, both(&camera, Some(1)), before)
            .unwrap();
        let title = OsdRect {
            kind: "title".into(),
            x: 0.,
            y: 0.,
            width: 0.1,
            height: 0.1,
        };
        schedule.finish(&key, since, before, Ok(vec![title]));
        let after = before + Duration::from_secs(1);
        refresh.insert(key.clone(), after);
        let off = || {
            Ok(sw_serve::CameraOverlayRead {
                rects: vec![],
                off: vec!["title"],
            })
        };
        assert!(schedule.accept(&mut refresh, &key, before, off()).is_none());
        assert_eq!(schedule.known[&key].rects.len(), 1);
        assert_eq!(
            schedule
                .due(&mut refresh, both(&camera, Some(1)), after)
                .unwrap()
                .0,
            key
        );
        let failed = schedule
            .accept(&mut refresh, &key, after, Err("camera_unavailable"))
            .unwrap();
        assert!(schedule.finish(&key, since, after, failed));
        assert!(refresh.contains_key(&key));
        assert_eq!(schedule.known[&key].rects[0].kind, "title");
        let later = after + COOLDOWN;
        let confirmed = schedule.accept(&mut refresh, &key, later, off()).unwrap();
        schedule.finish(&key, since, later, confirmed);
        assert!(!refresh.contains_key(&key));
        assert!(schedule.known[&key].rects.is_empty());
    }
}
