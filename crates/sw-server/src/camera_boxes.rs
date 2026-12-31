//! What cameras say they see themselves (`detected_by = camera`): one connection to each
//! such camera's metadata stream, its scenes brought onto the pictures' times and into Spywake's classes, and handed to
//! the analysis as [`CameraBoxes`].
//!
//! The engine keeps a [`CameraFeed`] for every camera that is reached ([`CameraFeeds::sync`]); it finds out whether the
//! camera offers this at all, and connects only while the analysis wants it ([`CameraFeed::want`]).
//!
//! **A camera that offers it needn't detect anything.** Many send only events, or in which cells something moved. Until a
//! camera has once sent something it detected, its analysis is `starting`: its movement isn't taken for looked at and found
//! empty, and its health says that nothing has come yet. Once it has, silence means that nothing is there.
//!
//! **Time.** A scene names the time of its picture by the camera's clock. The camera's reports on its picture stream say
//! what that clock was at a picture we have, so the scene can be placed on that picture's time to within a few
//! milliseconds, however wrong the clock is and however long the camera took to look. Where a camera sends no such
//! reports, or its scenes use another clock than its reports (a time zone, say), the scenes that arrived fastest are taken
//! to have taken no time, and the others are placed by the camera's clock from there: then boxes come late by what the
//! camera needs at the least. A scene without a time counts from its arrival.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sw_analysis::boxes::{CameraBoxes, Feed, HOLD_NEW_US, HOLD_US, Moment, SeenBox};
use sw_api::{CameraDetectionHealth, DetectorPlace, Id};
use sw_camera::detections::{self, Kind, Scene};
use sw_geom::{ClassCode, Rect};
use sw_ingest::{CameraAuth, Candidate, Endpoint, Message, MetadataEvent, MetadataState, Monitor};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const SEC: i64 = 1_000_000;
/// How long a connection may be broken before the camera counts as saying nothing any more: a short break costs no track.
const BROKEN_FOR: Duration = Duration::from_secs(10);
/// A scene placed by the camera's reports is believed when it arrived no earlier and no later than this after its picture.
const EARLY_US: i64 = SEC;
const LATE_US: i64 = 5 * SEC;
/// The fastest arrival is looked for among the scenes of this long, and of as long before.
const FASTEST_US: i64 = 60 * SEC;
/// The most objects remembered, and for how long after they were last listed; one that stands still is, for longer.
const MAX_REMEMBERED: usize = 256;
const REMEMBERED_US: i64 = 60 * SEC;
const STILL_US: i64 = 900 * SEC;
/// From this many scenes on that list it, a thing is taken to be there between them too.
const SURE_FROM: u32 = 3;
/// The most messages that wait to be read; one that comes when so many do is passed over.
const MAX_UNREAD: usize = 8;

/// One camera's own detection.
pub struct CameraFeed {
    boxes: Arc<CameraBoxes>,
    wanted: watch::Sender<bool>,
    status: Mutex<Status>,
    /// Things the camera saw that Spywake has no class for, and messages that couldn't be read, or came while too many were
    /// waiting.
    unknown: AtomicU64,
    unreadable: AtomicU64,
}

#[derive(Default)]
struct Status {
    offered: Option<bool>,
    state: MetadataState,
    /// Since when it is wanted, could be connected and isn't.
    broken: Option<Instant>,
    messages: u64,
    scenes: u64,
    /// When it last sent something it had detected, in this run or, by its published health, one before.
    last_detection_us: Option<i64>,
}

impl CameraFeed {
    /// `last_detection_us`: when it last sent something it had detected, as far as is known.
    fn new(last_detection_us: Option<i64>) -> Self {
        Self {
            boxes: Arc::default(),
            wanted: watch::Sender::new(false),
            status: Mutex::new(Status {
                last_detection_us,
                ..Status::default()
            }),
            unknown: AtomicU64::new(0),
            unreadable: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the camera's own detection is to be used: connects to it, or lets it go.
    pub fn want(&self, wanted: bool) {
        self.wanted
            .send_if_modified(|now| std::mem::replace(now, wanted) != wanted);
    }

    /// Whether the camera's own detection is used.
    pub fn wanted(&self) -> bool {
        *self.wanted.borrow()
    }

    /// Where the camera's detection is done, for its analysis health: by the camera, and why not when that fails.
    pub fn place(&self) -> DetectorPlace {
        let health = self.health();
        let reason = match health.state.as_str() {
            "not_offered" => "The camera doesn't send what it detects.",
            "refused" => "The camera turned down the connection for its detection.",
            "login_refused" => "The camera refused the login for its detection.",
            "lost" => "The connection for the camera's detection broke. It is being tried again.",
            "connected" if health.last_detection_us.is_none() => {
                "The camera hasn't sent any detections yet. Until it does, nothing is detected on it."
            }
            _ => "",
        };
        DetectorPlace {
            on: sw_api::BY_CAMERA.to_owned(),
            name: None,
            reason: (!reason.is_empty()).then(|| reason.to_owned()),
        }
    }

    /// What the camera says it sees, for the analysis.
    pub fn boxes(&self) -> Arc<CameraBoxes> {
        self.boxes.clone()
    }

    fn state(&self, state: MetadataState) {
        let mut status = self.lock();
        status.state = state;
        match state {
            MetadataState::Connected | MetadataState::Off | MetadataState::NoPictures => {
                status.broken = None;
            }
            _ => {
                status.broken.get_or_insert_with(Instant::now);
            }
        }
        self.boxes.set_feed(feed(&status, Instant::now()));
    }

    /// Health now. Read about every second, which also ends a break that has lasted too long.
    pub fn health(&self) -> CameraDetectionHealth {
        let status = self.lock();
        let now = feed(&status, Instant::now());
        if self.boxes.feed() != now {
            self.boxes.set_feed(now);
        }
        let state = match status.state {
            MetadataState::Off => "off",
            MetadataState::NoPictures => "no_video",
            // A connection being made again after a failure hasn't mended it.
            MetadataState::Connecting if now == Feed::Failed => "lost",
            MetadataState::Connecting => "connecting",
            MetadataState::Connected => "connected",
            MetadataState::NotOffered => "not_offered",
            MetadataState::Refused => "refused",
            MetadataState::LoginRefused => "login_refused",
            MetadataState::Lost => "lost",
        };
        CameraDetectionHealth {
            offered: status.offered,
            state: state.to_owned(),
            last_detection_us: (status.last_detection_us)
                .and_then(|at| sw_api::TimeUs::try_from(at).ok()),
            unknown: sw_api::Uint::try_from(self.unknown.load(Ordering::Relaxed))
                .unwrap_or(sw_api::Uint::exact(0)),
        }
    }

    fn diagnostics(&self) -> serde_json::Value {
        let status = self.lock();
        serde_json::json!({
            "messages": status.messages,
            "scenes": status.scenes,
            "unknown": self.unknown.load(Ordering::Relaxed),
            "unreadable": self.unreadable.load(Ordering::Relaxed),
        })
    }

    /// Takes what was read in a message: its scenes go to the analysis.
    fn message(
        &self,
        scenes: Option<Vec<Scene>>,
        arrival_us: i64,
        clock: Option<i64>,
        memory: &mut Memory,
    ) {
        if scenes.is_none() {
            self.unreadable.fetch_add(1, Ordering::Relaxed);
        }
        let scenes = scenes.unwrap_or_default();
        {
            let mut status = self.lock();
            status.messages = status.messages.saturating_add(1);
            status.scenes = status.scenes.saturating_add(scenes.len() as u64);
        }
        for scene in scenes {
            let (moment, unknown) = memory.take(scene, arrival_us, clock);
            self.unknown.fetch_add(unknown, Ordering::Relaxed);
            if !moment.boxes.is_empty() {
                let mut status = self.lock();
                status.last_detection_us = Some(arrival_us);
                self.boxes.set_feed(feed(&status, Instant::now()));
            }
            self.boxes.push(moment, sw_ingest::wall_clock_us());
        }
    }
}

/// What the analysis may expect of the camera.
fn feed(status: &Status, now: Instant) -> Feed {
    match status.state {
        MetadataState::Connected if status.last_detection_us.is_some() => Feed::Working,
        MetadataState::Connected => Feed::Starting,
        MetadataState::Off | MetadataState::NoPictures => Feed::Starting,
        MetadataState::NotOffered | MetadataState::Refused | MetadataState::LoginRefused => {
            Feed::Failed
        }
        MetadataState::Connecting | MetadataState::Lost => {
            let broken = status
                .broken
                .is_some_and(|since| now.saturating_duration_since(since) >= BROKEN_FOR);
            if broken { Feed::Failed } else { Feed::Starting }
        }
    }
}

/// What has to be known of earlier scenes to understand the next.
#[derive(Default)]
struct Memory {
    objects: HashMap<i64, Remembered>,
    fastest: Fastest,
}

#[derive(Clone, Copy)]
struct Remembered {
    /// `None` for something we have no class for.
    class: Option<(ClassCode, f32)>,
    rect: Option<Rect>,
    idle: bool,
    seen_us: i64,
    /// In how many scenes, up to [`SURE_FROM`].
    times: u32,
}

impl Memory {
    /// The scene as the analysis takes it, and how many things in it are new and unknown to us.
    ///
    /// An object is named once by some cameras and only placed from then on, and one that has stopped isn't listed until it
    /// changes, so both are remembered by the camera's numbers.
    fn take(&mut self, scene: Scene, arrival_us: i64, clock: Option<i64>) -> (Moment, u64) {
        let at_us = self.fastest.place(scene.camera_us, arrival_us, clock);
        let mut unknown = 0;
        let mut boxes = Vec::with_capacity(scene.objects.len());
        let mut listed = Vec::with_capacity(scene.objects.len());
        // First, for a number that is given to another thing in the same scene.
        for id in &scene.deleted {
            self.objects.remove(id);
        }
        for object in scene.objects {
            let before = object.id.and_then(|id| self.objects.get(&id)).copied();
            let class = match object.kind {
                Kind::Known(class, sure) => Some((class, sure)),
                Kind::Unknown => {
                    unknown += u64::from(before.is_none());
                    None
                }
                Kind::Unsaid => before.and_then(|b| b.class),
            };
            let rect = object.rect.or(before.and_then(|b| b.rect));
            let times = before
                .map_or(0, |b| b.times)
                .saturating_add(1)
                .min(SURE_FROM);
            if let Some(id) = object.id {
                listed.push(id);
                self.objects.insert(
                    id,
                    Remembered {
                        class,
                        rect,
                        idle: object.idle,
                        seen_us: arrival_us,
                        times,
                    },
                );
            }
            if let (Some((class, confidence)), Some(rect)) = (class, rect) {
                boxes.push(SeenBox {
                    id: object.id,
                    rect,
                    confidence,
                    class,
                    holds_us: if object.idle {
                        STILL_US
                    } else if object.id.is_some() && times < SURE_FROM {
                        HOLD_NEW_US
                    } else {
                        HOLD_US
                    },
                });
            }
        }
        self.objects.retain(|_, o| {
            // The server's clock was put back: from now on, then.
            o.seen_us = o.seen_us.min(arrival_us);
            let kept = if o.idle { STILL_US } else { REMEMBERED_US };
            arrival_us - o.seen_us <= kept
        });
        while self.objects.len() > MAX_REMEMBERED {
            let oldest = self.objects.iter().min_by_key(|(_, o)| o.seen_us);
            let Some(id) = oldest.map(|(id, _)| *id) else {
                break;
            };
            self.objects.remove(&id);
        }
        // What stands still is there though it isn't listed.
        boxes.extend(
            self.objects
                .iter()
                .filter(|(id, o)| o.idle && !listed.contains(id))
                .filter_map(|(id, o)| {
                    let ((class, confidence), rect) = (o.class?, o.rect?);
                    Some(SeenBox {
                        id: Some(*id),
                        rect,
                        confidence,
                        class,
                        holds_us: STILL_US - (arrival_us - o.seen_us),
                    })
                }),
        );
        (Moment { at_us, boxes }, unknown)
    }
}

/// Places scenes in time ([the module's own words](self)).
#[derive(Default)]
struct Fastest {
    /// The least that scenes arrived after the time they name, by minute of their arrival: the last two.
    least: VecDeque<(i64, i64)>,
}

impl Fastest {
    fn place(&mut self, camera_us: Option<i64>, arrival_us: i64, clock: Option<i64>) -> i64 {
        let Some(camera_us) = camera_us else {
            return arrival_us;
        };
        let late = arrival_us.saturating_sub(camera_us);
        let minute = arrival_us.div_euclid(FASTEST_US);
        match self.least.back_mut() {
            Some((at, least)) if *at == minute => *least = late.min(*least),
            _ => self.least.push_back((minute, late)),
        }
        while self.least.len() > 2 {
            self.least.pop_front();
        }
        if let Some(placed) = clock.and_then(|offset| camera_us.checked_add(offset))
            && (-EARLY_US..=LATE_US).contains(&arrival_us.saturating_sub(placed))
        {
            return placed;
        }
        let least = self.least.iter().map(|(_, l)| *l).min().unwrap_or(late);
        // A clock that was put right meanwhile makes the least one of another clock.
        if late.saturating_sub(least) > LATE_US {
            self.least.clear();
            self.least.push_back((minute, late));
            return arrival_us;
        }
        camera_us.saturating_add(least)
    }
}

/// One of a camera's streams that is being received.
#[derive(Clone)]
pub struct Stream {
    /// Its address and login.
    pub endpoint: Endpoint,
    /// Its connection's state. Another address or login is another connection, and so another one of these.
    pub monitor: Arc<Monitor>,
    /// The camera's shared login gate.
    pub auth: Arc<CameraAuth>,
}

struct Running {
    /// The camera's host: another one is another camera, of which nothing is known.
    host: Option<String>,
    monitors: Vec<Arc<Monitor>>,
    feed: Arc<CameraFeed>,
    /// `None` for a camera none of whose streams is received.
    task: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Every camera's feed.
#[derive(Default)]
pub struct CameraFeeds(BTreeMap<Id, Running>);

impl CameraFeeds {
    /// Brings the feeds to the cameras there are now, each with its streams, the main one first. A camera whose streams
    /// are the same keeps its own. `last_detection_us` tells when a camera last sent something it had detected, as it was
    /// published before this run.
    pub fn sync(
        &mut self,
        cameras: BTreeMap<Id, Vec<Stream>>,
        mut last_detection_us: impl FnMut(&Id) -> Option<i64>,
    ) {
        self.0.retain(|id, _| cameras.contains_key(id));
        for (id, streams) in cameras {
            let old = self.0.get(&id);
            let same = |old: &Running| {
                old.monitors.len() == streams.len()
                    && (old.monitors.iter().zip(&streams)).all(|(a, b)| Arc::ptr_eq(a, &b.monitor))
            };
            if old.is_some_and(same) {
                continue;
            }
            let host = (streams.first()).and_then(|s| s.endpoint.url.host_str().map(str::to_owned));
            let known = match old {
                Some(old) if host.is_none() || old.host.is_none() || old.host == host => {
                    old.feed.lock().last_detection_us
                }
                Some(_) => None,
                None => last_detection_us(&id),
            };
            let feed = Arc::new(CameraFeed::new(known));
            // Wanted as the last one was, until the analysis says so itself.
            feed.want(old.is_some_and(|old| old.feed.wanted()));
            let monitors = streams.iter().map(|s| s.monitor.clone()).collect();
            let task = (!streams.is_empty()).then(|| tokio::spawn(run(feed.clone(), streams)));
            let running = Running {
                host: host.or_else(|| old.and_then(|old| old.host.clone())),
                monitors,
                feed,
                task,
            };
            self.0.insert(id, running);
        }
    }

    /// A camera's feed.
    pub fn get(&self, camera: &Id) -> Option<&Arc<CameraFeed>> {
        self.0.get(camera).map(|r| &r.feed)
    }

    /// Counts of those in use, for the local status.
    pub fn diagnostics(&self) -> serde_json::Value {
        let used = self.0.iter().filter(|(_, r)| r.feed.wanted());
        used.map(|(id, r)| (id.as_str().to_owned(), r.feed.diagnostics()))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    /// Ends every connection.
    pub fn finish(&mut self) {
        self.0.clear();
    }
}

async fn run(feed: Arc<CameraFeed>, streams: Vec<Stream>) {
    let Some(auth) = streams.first().map(|s| s.auth.clone()) else {
        return;
    };
    let pictures: Vec<_> = streams.iter().map(|s| s.monitor.clone()).collect();
    let recorded = streams.iter().map(|s| Candidate {
        endpoint: s.endpoint.clone(),
        recorded: Some(s.monitor.clone()),
    });
    let others = streams.iter().filter_map(|s| {
        Some(Candidate {
            endpoint: Endpoint {
                url: sw_ingest::metadata_address(&s.endpoint.url)?,
                login: s.endpoint.login.clone(),
            },
            recorded: None,
        })
    });
    let candidates: Vec<_> = recorded.chain(others).collect();
    let wanted = feed.wanted.subscribe();
    // Counts the connections and their ends, so that no message of one is taken once it is over.
    let connection = AtomicU64::new(0);
    let (tell, mut unread) = mpsc::channel(MAX_UNREAD);
    let emit = |event| match event {
        MetadataEvent::Offered(offered) => feed.lock().offered = offered,
        MetadataEvent::State(state) => {
            connection.fetch_add(1, Ordering::Relaxed);
            feed.state(state);
        }
        MetadataEvent::Message(message) => {
            let of = connection.load(Ordering::Relaxed);
            if tell.try_send((of, message)).is_err() {
                feed.unreadable.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
    // One message after the other, off the threads that carry the video: what a camera sends may take long to read.
    let read = async {
        let mut memory = (0, Memory::default());
        while let Some((of, Message { arrival_us, data })) = unread.recv().await {
            let scenes = tokio::task::spawn_blocking(move || detections::parse(&data).ok()).await;
            if of != connection.load(Ordering::Relaxed) {
                continue;
            }
            if memory.0 != of {
                memory = (of, Memory::default());
            }
            // Every stream of a camera goes by the camera's one clock.
            let clock = pictures.iter().find_map(|m| m.camera_clock());
            feed.message(scenes.ok().flatten(), arrival_us, clock, &mut memory.1);
        }
    };
    let receive = sw_ingest::supervise_metadata(&candidates, &pictures, &auth, wanted, emit);
    tokio::select! {
        () = receive => {}
        () = read => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_camera::detections::Object;

    const T: i64 = 1_800_000_000 * SEC;

    fn object(id: i64, kind: Kind, x: Option<f32>, idle: bool) -> Object {
        Object {
            id: Some(id),
            rect: x.map(|x| Rect::new(x, 0.5, 0.25, 0.25).unwrap()),
            kind,
            idle,
        }
    }

    fn scene(objects: Vec<Object>) -> Scene {
        Scene {
            objects,
            ..Scene::default()
        }
    }

    fn seen(memory: &mut Memory, s: i64, scene: Scene) -> (Vec<(i64, ClassCode, f32, bool)>, u64) {
        let (moment, unknown) = memory.take(scene, T + s * SEC, None);
        let mut boxes: Vec<_> = moment
            .boxes
            .iter()
            .map(|b| (b.id.unwrap(), b.class, b.rect.x, b.holds_us == STILL_US))
            .collect();
        boxes.sort_by_key(|b| b.0);
        (boxes, unknown)
    }

    /// A camera names an object once, places it from then on, stops listing it when it stands still, and forgets it.
    #[test]
    fn objects_are_remembered_by_the_cameras_numbers() {
        let mut m = Memory::default();
        let car = Kind::Known(201, 0.9);
        let named = scene(vec![
            object(1, car, Some(0.25), false),
            object(2, Kind::Unknown, Some(0.0), false),
            object(3, Kind::Unsaid, Some(0.0), false),
        ]);
        assert_eq!(seen(&mut m, 0, named), (vec![(1, 201, 0.25, false)], 1));
        let placed = scene(vec![
            object(1, Kind::Unsaid, Some(0.5), true),
            object(2, Kind::Unknown, Some(0.0), false),
        ]);
        assert_eq!(seen(&mut m, 1, placed), (vec![(1, 201, 0.5, true)], 0));
        // Not listed, and there all the same; still there without a place of its own.
        let (moment, _) = m.take(scene(vec![]), T + 300 * SEC, None);
        assert_eq!(moment.boxes.len(), 1);
        assert_eq!(moment.boxes[0].holds_us, STILL_US - 299 * SEC);
        // The clock put back by a second forgets nothing.
        assert_eq!(m.take(scene(vec![]), T, None).0.boxes.len(), 1);
        let moves = scene(vec![object(1, Kind::Unsaid, None, false)]);
        assert_eq!(seen(&mut m, 301, moves).0, [(1, 201, 0.5, false)]);
        assert!(seen(&mut m, 302, scene(vec![])).0.is_empty());
        let parks = scene(vec![object(1, car, Some(0.5), true)]);
        assert_eq!(seen(&mut m, 303, parks).0.len(), 1);
        let gone = Scene {
            deleted: vec![1],
            ..Scene::default()
        };
        assert!(seen(&mut m, 304, gone).0.is_empty());
        // A number given to another thing in the scene that lets go of the first: nothing of the first is left on it.
        seen(&mut m, 304, scene(vec![object(1, car, Some(0.5), true)]));
        let another = Scene {
            objects: vec![object(1, Kind::Unsaid, Some(0.0), false)],
            deleted: vec![1],
            ..Scene::default()
        };
        assert!(seen(&mut m, 304, another).0.is_empty());
        assert!(m.objects.contains_key(&1));
        // Listed for the third time, it is there between the scenes too.
        let holds: Vec<_> = (305..308)
            .map(|s| {
                let walks = scene(vec![object(9, car, Some(0.5), false)]);
                m.take(walks, T + s * SEC, None).0.boxes[0].holds_us
            })
            .collect();
        assert_eq!(holds, [HOLD_NEW_US, HOLD_NEW_US, HOLD_US]);
        // However many a camera makes up, only so many are remembered.
        for n in 0..1_000 {
            seen(&mut m, 305, scene(vec![object(n, car, Some(0.5), true)]));
        }
        assert_eq!(m.objects.len(), MAX_REMEMBERED);
    }

    /// By the camera's reports, a scene that took the camera 400 ms is placed on its picture, an hour's wrong clock and all;
    /// without them, on the fastest one's; and scenes that go by another clock than the reports do too.
    #[test]
    fn scenes_are_placed_on_their_pictures() {
        let hour = 3_600 * SEC;
        let clock = Some(hour);
        let mut f = Fastest::default();
        assert_eq!(f.place(Some(T - hour), T + 400_000, clock), T);
        assert_eq!(
            f.place(Some(T - hour + SEC), T + SEC + 600_000, clock),
            T + SEC
        );
        let mut f = Fastest::default();
        assert_eq!(f.place(Some(T - hour), T + 400_000, None), T + 400_000);
        let later = f.place(Some(T - hour + SEC), T + SEC + 900_000, None);
        assert_eq!(later, T + SEC + 400_000);
        assert_eq!(f.place(Some(T + SEC), T + 2 * SEC, clock), T + 2 * SEC);
        assert_eq!(f.place(None, T, clock), T);
        // The clock is put right by a day: from there on by the new one.
        let mut f = Fastest::default();
        f.place(Some(T), T, None);
        assert_eq!(f.place(Some(T - 24 * hour), T + SEC, None), T + SEC);
        assert_eq!(
            f.place(Some(T - 24 * hour + SEC), T + 2 * SEC + 50_000, None),
            T + 2 * SEC
        );
    }

    /// A break is counted from when a connection was wanted and could be made, not from long before.
    #[test]
    fn a_camera_chosen_only_now_isnt_broken() {
        for idle in [MetadataState::Off, MetadataState::NoPictures] {
            let f = CameraFeed::new(Some(T));
            f.state(MetadataState::Lost);
            f.lock().broken = Instant::now().checked_sub(BROKEN_FOR);
            f.state(idle);
            f.state(MetadataState::Connecting);
            assert_eq!(
                (f.health().state.as_str(), f.boxes.feed()),
                ("connecting", Feed::Starting)
            );
        }
    }

    /// A short break costs nothing; a longer one, or a camera that offers nothing, is a failure to be shown.
    #[test]
    fn a_break_counts_once_it_lasts() {
        let f = CameraFeed::new(Some(T));
        f.state(MetadataState::Connected);
        assert_eq!(
            (f.health().state.as_str(), f.boxes.feed()),
            ("connected", Feed::Working)
        );
        f.state(MetadataState::Lost);
        assert_eq!(f.boxes.feed(), Feed::Starting);
        f.lock().broken = Instant::now().checked_sub(BROKEN_FOR);
        f.state(MetadataState::Connecting);
        assert_eq!(
            (f.health().state.as_str(), f.boxes.feed()),
            ("lost", Feed::Failed)
        );
        f.state(MetadataState::Connected);
        assert_eq!(f.boxes.feed(), Feed::Working);
        f.state(MetadataState::NotOffered);
        assert_eq!(
            (f.health().state.as_str(), f.boxes.feed()),
            ("not_offered", Feed::Failed)
        );
    }

    /// A message in, boxes out; one that can't be read is counted; and until something was detected the camera counts as one
    /// that may never do so.
    #[test]
    fn a_message_becomes_boxes() {
        let f = CameraFeed::new(None);
        f.state(MetadataState::Connected);
        let mut memory = Memory::default();
        let now = sw_ingest::wall_clock_us();
        let mut say = |text: &str| {
            let scenes = detections::parse(text.as_bytes()).ok();
            f.message(scenes, now, None, &mut memory);
        };
        // Events and scenes with nothing in them don't say that this camera detects anything.
        say("<MetadataStream><Event/></MetadataStream>");
        say("<MetadataStream><VideoAnalytics><Frame/></VideoAnalytics></MetadataStream>");
        assert_eq!(
            (f.health().last_detection_us, f.boxes.feed()),
            (None, Feed::Starting)
        );
        assert!(
            f.place()
                .reason
                .unwrap()
                .contains("hasn't sent any detections yet")
        );
        say("nonsense");
        say(
            r#"<MetadataStream><VideoAnalytics><Frame><Object ObjectId="4"><Appearance><Shape><BoundingBox left="-1" top="1" right="0" bottom="0"/></Shape><Class><Type Likelihood="0.75">Human</Type></Class></Appearance></Object></Frame></VideoAnalytics></MetadataStream>"#,
        );
        assert_eq!(f.health().last_detection_us.map(i64::from), Some(now));
        assert_eq!((f.boxes.feed(), f.place().reason), (Feed::Working, None));
        assert_eq!(f.unreadable.load(Ordering::Relaxed), 1);
        let rect = Rect::new(0.0, 0.0, 0.5, 0.5).unwrap();
        assert_eq!(f.boxes.at(now, 0.5), [(rect, 0.75, 1)]);
    }
}
