//! A recent frame of each camera (`GET /v0/cameras/{id}/frame`, capability `cameras.frame`): a picture decoded from
//! the newest key picture the server holds of the camera's sub stream (its main stream when it has no sub), so a
//! thumbnail proves the camera is sending now, whatever analysis is doing.
//!
//! - **Nothing new is asked of the camera.** The key picture comes from the stream's packet bus, which the recorder
//!   keeps for live viewers and pre-roll anyway; nothing is decoded while nobody asks.
//! - **Never an old picture.** Every request looks at the bus first: no bus, no key picture, or no picture arrived in
//!   the last [`SENDING_US`] (counting pictures the bus didn't keep, [`PacketBus::newest_arrival_us`]), and there is
//!   no frame, whatever was made before. The key picture itself may be as old as the camera's key interval: a fresh
//!   arrival is what proves the camera is sending.
//! - **One decode per key picture.** A frame is kept for the key picture it was made from, on the bus it came from
//!   (a bus replacing it may number its pictures from zero again), at the aspect it was made at; a failed decode is
//!   kept the same way, so a stream that cannot be decoded is not tried again until its next key picture. A decode is
//!   a job of its own that every request for that key picture waits on, so many viewers asking at once, or a viewer
//!   that gives up, cost one decode; at most [`DECODERS`] decode at a time. Each stream has one current job: one
//!   replaced (by a newer key picture, another aspect, or its slot let go) before it has a permit gives the permit
//!   back without decoding, and its callers follow the job that replaced it; one replaced while decoding keeps
//!   nothing. So work waiting for a permit is at most one job a stream, and a superseded job holds its picture no
//!   longer than its wait for a permit.
//! - **Bounded waits.** A request waits at most [`WAIT`] in all; past it, it has no frame, and the decode carries on,
//!   holding its permit, for whoever asks next.
//! - **Let go when idle.** A sweep every [`SWEEP_EVERY`] drops the streams nobody has asked for in [`KEPT`], a decode
//!   under way or not, so a frame goes between [`KEPT`] and [`KEPT`] + [`SWEEP_EVERY`] after its last request; the
//!   sweep stops when none are left.
//!
//! The handler checks the caller's grant and the camera's lifecycle again after the wait, and that the stream is
//! still sending on the same bus, before it answers; answers are never stored by HTTP caches (`no-store`).
//!
//! The decoding and encoding live in the server binary ([`FrameMaker`], installed with
//! [`crate::Server::set_frame_maker`]), which already links the analysis decoder and the stills' encoder.

use crate::{Shared, http::Proof};
use axum::{
    body::Body,
    http::{HeaderName, HeaderValue, header},
    response::Response,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use sw_api::Id;
use sw_control::{Error, Result};
use sw_ingest::PacketBus;
use sw_media::{AccessUnit, StreamKey};
use tokio::{
    sync::{Semaphore, watch},
    time::Instant,
};

/// A stream whose newest picture arrived longer ago than this, in µs, is not sending: it has no frame.
pub const SENDING_US: i64 = 5_000_000;
/// Key pictures being decoded at once.
pub const DECODERS: usize = 2;
/// The longest a request waits for its frame, in all.
pub const WAIT: Duration = Duration::from_secs(5);
/// A stream's frame that nobody has asked for in this long is let go.
pub const KEPT: Duration = Duration::from_secs(60);
/// How often the sweep looks for streams nobody has asked for in [`KEPT`].
pub const SWEEP_EVERY: Duration = Duration::from_secs(15);
/// The error code of a request with no frame to give (409).
pub const NO_FRAME: &str = "no_frame";
const X_FRAME_US: HeaderName = HeaderName::from_static("x-frame-us");

/// An encoded frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameImage {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// Media type of `bytes`, such as `image/webp`.
    pub media_type: &'static str,
    /// The encoded image.
    pub bytes: Vec<u8>,
}

/// Turns one key picture of a camera into an image. Installed by the server binary where a decoder exists.
pub trait FrameMaker: Send + Sync {
    /// Decodes `key` (an independently decodable picture) and encodes it, at `display_aspect` (`W:H`, or `None` for
    /// the 16:9 default) as the camera's analysis pictures are. Blocks: called on a blocking thread. `Err` says why
    /// it failed, for the log.
    fn make(
        &self,
        key: &AccessUnit,
        display_aspect: Option<&str>,
    ) -> std::result::Result<FrameImage, String>;

    /// Makes a snapshot's main-stream rendition ([`crate::renditions`]): decodes `units` (a key picture and the
    /// pictures after it, in decode order) up to `units[target]`, and encodes that picture at most
    /// [`crate::renditions::WIDTH`] wide, never wider or taller than the decoded picture, its height from `aspect`
    /// (width over height: the snapshot's own proportions), giving up once `deadline` passes. Blocks: called on a
    /// blocking thread, which the maker may lower in priority for the call. `Err` says why it failed, for the log.
    fn rendition(
        &self,
        units: &[AccessUnit],
        target: usize,
        aspect: f32,
        deadline: std::time::Instant,
    ) -> std::result::Result<FrameImage, String>;
}

/// The clock a frame request reads: the runtime's monotonic now, and the wall clock (Unix µs) pictures' arrivals are
/// kept in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Now {
    pub(crate) instant: Instant,
    pub(crate) wall_us: i64,
}

impl Now {
    pub(crate) fn current() -> Now {
        Now {
            instant: Instant::now(),
            wall_us: sw_ingest::wall_clock_us(),
        }
    }
}

/// What a frame is made from: a key picture of one bus, at one aspect.
#[derive(Clone, Debug, PartialEq)]
struct Source {
    bus: u64,
    sequence: u64,
    arrival_us: i64,
    aspect: Option<String>,
    coded: (u16, u16),
}

/// A decode's outcome: the frame, or `None` when the key picture could not be decoded.
type Outcome = Option<Arc<FrameImage>>;

/// What came of a stream's newest key picture, and that picture's time.
struct Made {
    source: Source,
    image: Outcome,
    at_us: i64,
}

/// A stream's current decode job: its identity (which no other job shares), what it makes, the key picture's time,
/// and where its outcome is told. Its sender closes without an outcome when it is replaced before it decodes.
struct Pending {
    job: u64,
    source: Source,
    at_us: i64,
    done: watch::Receiver<Option<Outcome>>,
}

/// One stream's frame, the decode under way for it, and when it was last asked for.
struct Slot {
    made: Option<Made>,
    pending: Option<Pending>,
    asked: Instant,
}

/// Every stream's slot, and whether the sweep runs.
#[derive(Default)]
struct Table {
    slots: HashMap<StreamKey, Slot>,
    sweeping: bool,
}

/// A frame to serve: the image, its key picture's time, and the bus it came from.
#[derive(Clone, Debug)]
pub(crate) struct Served {
    pub(crate) image: Arc<FrameImage>,
    pub(crate) at_us: i64,
    pub(crate) bus: u64,
    coded: (u16, u16),
    stream: sw_media::StreamKind,
}

/// A low-priority decoder permit shared by background snapshot renditions and timed stills.
///
/// Acquires a single-slot low-priority gate before taking one of the shared [`DECODERS`] permits, so at most one
/// low-priority decode runs at a time across the server and at least one decoder permit always remains free for
/// on-demand camera thumbnails (`GET /v0/cameras/{id}/frame`).
pub struct LowPriorityPermit {
    _decoder: tokio::sync::OwnedSemaphorePermit,
    _low: tokio::sync::OwnedSemaphorePermit,
}

/// The frames of every camera asked for lately, and the decoder permits.
pub(crate) struct Frames {
    maker: RwLock<Option<Arc<dyn FrameMaker>>>,
    table: Arc<Mutex<Table>>,
    decoders: Arc<Semaphore>,
    /// Single-slot gate shared by low-priority decodes (snapshot renditions and timed stills).
    low_priority: Arc<Semaphore>,
    /// The last decode job's identity.
    jobs: AtomicU64,
    /// The longest a request waits: [`WAIT`], or in a test build `SW_TEST_FRAME_WAIT_MS` (so a test can hold a
    /// decode past the stream's sending window while a request waits).
    wait: Duration,
}

impl Default for Frames {
    fn default() -> Self {
        let wait = crate::TEST_HOOKS
            .then(|| std::env::var("SW_TEST_FRAME_WAIT_MS").ok()?.parse().ok())
            .flatten()
            .map_or(WAIT, Duration::from_millis);
        Frames {
            maker: RwLock::new(None),
            table: Arc::default(),
            decoders: Arc::new(Semaphore::new(DECODERS)),
            low_priority: Arc::new(Semaphore::new(1)),
            jobs: AtomicU64::new(0),
            wait,
        }
    }
}

impl Frames {
    pub(crate) fn set_maker(&self, maker: Arc<dyn FrameMaker>) {
        *self.maker.write().unwrap_or_else(|e| e.into_inner()) = Some(maker);
    }

    /// Whether a maker is installed, so `/info` lists `cameras.frame`.
    pub(crate) fn available(&self) -> bool {
        self.maker
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn maker(&self) -> Option<Arc<dyn FrameMaker>> {
        self.maker.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Acquires the single low-priority gate and then one shared decoder permit.
    ///
    /// Because [`DECODERS`] is 2 and the low-priority gate holds 1 permit, background decodes (snapshot renditions and
    /// timed stills) serialize against each other and always leave a decoder permit available for preview frames.
    pub(crate) async fn acquire_low_priority(&self) -> Option<LowPriorityPermit> {
        let low = self.low_priority.clone().acquire_owned().await.ok()?;
        let decoder = self.decoders.clone().acquire_owned().await.ok()?;
        Some(LowPriorityPermit {
            _decoder: decoder,
            _low: low,
        })
    }

    /// The frame of the stream `key`, whose packet bus is `bus` (`None` when the recorder runs no such stream), at
    /// `aspect`; `None` when there is none to give, or none within [`WAIT`] of `now`.
    pub(crate) async fn frame(
        &self,
        key: &StreamKey,
        bus: Option<&PacketBus>,
        aspect: Option<String>,
        now: Now,
    ) -> Option<Served> {
        let maker = self.maker()?;
        let deadline = now.instant + self.wait;
        let found = bus.and_then(|bus| sending_key(bus, now.wall_us).map(|unit| (bus.id(), unit)));
        let (mut done, mut at_us, mut coded, bus, aspect) = {
            let mut table = self.table.lock().unwrap_or_else(|e| e.into_inner());
            let Some((bus, unit)) = found else {
                // Not sending: nothing made before is served again.
                if let Some(slot) = table.slots.get_mut(key) {
                    slot.made = None;
                }
                return None;
            };
            let source = Source {
                bus,
                sequence: unit.sequence,
                arrival_us: unit.arrival_us,
                aspect: aspect.clone(),
                coded: (unit.parameters.width, unit.parameters.height),
            };
            let at_us = unit.wall_us;
            let coded = source.coded;
            let slot = table.slots.entry(key.clone()).or_insert_with(|| Slot {
                made: None,
                pending: None,
                asked: now.instant,
            });
            slot.asked = now.instant;
            if let Some(made) = slot.made.as_ref().filter(|m| m.source == source) {
                let image = made.image.clone()?;
                return Some(Served {
                    image,
                    at_us,
                    bus,
                    coded,
                    stream: key.kind(),
                });
            }
            let done = match &slot.pending {
                Some(pending) if pending.source == source => pending.done.clone(),
                _ => {
                    // A new current job: any job before it is superseded.
                    let job = self.jobs.fetch_add(1, Ordering::Relaxed) + 1;
                    let done = self.decode(maker, key.clone(), job, source.clone(), unit);
                    slot.pending = Some(Pending {
                        job,
                        source,
                        at_us,
                        done: done.clone(),
                    });
                    done
                }
            };
            if !table.sweeping {
                table.sweeping = true;
                tokio::spawn(sweep(Arc::downgrade(&self.table)));
            }
            (done, at_us, coded, bus, aspect)
        };
        loop {
            let told = tokio::time::timeout_at(deadline, done.wait_for(Option::is_some))
                .await
                .ok()?
                .map(|outcome| outcome.clone().flatten());
            match told {
                Ok(image) => {
                    return Some(Served {
                        image: image?,
                        at_us,
                        bus,
                        coded,
                        stream: key.kind(),
                    });
                }
                // The job was replaced before it decoded: follow the stream's current job or frame, when it is of the
                // same bus at the same aspect (a newer key picture's), within the same bound.
                Err(_) => {
                    let table = self.table.lock().unwrap_or_else(|e| e.into_inner());
                    let slot = table.slots.get(key)?;
                    let same = |source: &Source| source.bus == bus && source.aspect == aspect;
                    if let Some(pending) = slot.pending.as_ref().filter(|p| same(&p.source)) {
                        (done, at_us, coded) =
                            (pending.done.clone(), pending.at_us, pending.source.coded);
                        continue;
                    }
                    let made = slot.made.as_ref().filter(|m| same(&m.source))?;
                    let image = made.image.clone()?;
                    return Some(Served {
                        image,
                        at_us: made.at_us,
                        bus,
                        coded: made.source.coded,
                        stream: key.kind(),
                    });
                }
            }
        }
    }

    /// Starts decode job `job` for `unit` as a task of its own. Once it has a decoder permit it decodes only if it is
    /// still the stream's current job (otherwise it gives the permit back and closes its channel with nothing told);
    /// it holds the permit until the decode ends, keeps its outcome in the stream's slot only if it is still the
    /// current job, and tells everyone waiting on it.
    fn decode(
        &self,
        maker: Arc<dyn FrameMaker>,
        key: StreamKey,
        job: u64,
        made_from: Source,
        unit: AccessUnit,
    ) -> watch::Receiver<Option<Outcome>> {
        let (tell, done) = watch::channel(None);
        let (table, decoders) = (self.table.clone(), self.decoders.clone());
        tokio::spawn(async move {
            let current = |table: &Table| {
                table
                    .slots
                    .get(&key)
                    .and_then(|slot| slot.pending.as_ref())
                    .is_some_and(|pending| pending.job == job)
            };
            let outcome = match decoders.acquire_owned().await {
                Ok(permit) => {
                    // Replaced while it waited for the permit: no decode, the permit back at once, and nothing told
                    // (its callers follow the job that replaced it).
                    if !current(&table.lock().unwrap_or_else(|e| e.into_inner())) {
                        return;
                    }
                    let at_us = unit.wall_us;
                    let aspect = made_from.aspect.clone();
                    let decoded = tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        maker.make(&unit, aspect.as_deref())
                    })
                    .await;
                    let image = match decoded {
                        Ok(Ok(image)) => Some(Arc::new(image)),
                        Ok(Err(reason)) => {
                            // Said once a key picture at most: the failure is kept until the next one.
                            eprintln!("camera frame: stream {key} could not be decoded: {reason}");
                            None
                        }
                        Err(_) => {
                            eprintln!("camera frame: stream {key}: the decode ended abnormally");
                            None
                        }
                    };
                    (image, at_us)
                }
                Err(_) => return,
            };
            {
                let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
                // Kept only by the stream's current job: one replaced while it decoded keeps nothing.
                if current(&table)
                    && let Some(slot) = table.slots.get_mut(&key)
                {
                    slot.pending = None;
                    slot.made = Some(Made {
                        source: made_from,
                        image: outcome.0.clone(),
                        at_us: outcome.1,
                    });
                }
            }
            let _ = tell.send(Some(outcome.0));
        });
        done
    }
}

/// Every [`SWEEP_EVERY`], drops the streams nobody has asked for in [`KEPT`], whether or not a decode is under way for
/// them (a job that finds its stream gone keeps nothing, and its permit is its own); stops when none are left (the
/// next request starts it again) or the frames are gone.
async fn sweep(table: Weak<Mutex<Table>>) {
    loop {
        tokio::time::sleep(SWEEP_EVERY).await;
        let Some(table) = table.upgrade() else {
            return;
        };
        let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        table
            .slots
            .retain(|_, slot| now.saturating_duration_since(slot.asked) < KEPT);
        if table.slots.is_empty() {
            table.sweeping = false;
            return;
        }
    }
}

/// The bus's newest key picture, when a picture arrived on it within [`SENDING_US`] of `wall_us`: the newest arrival,
/// counting pictures the bus didn't keep, read with the key under one lock without cloning the rest of the group.
fn sending_key(bus: &PacketBus, wall_us: i64) -> Option<AccessUnit> {
    let (key, newest) = bus.newest_key();
    let newest = newest?;
    if wall_us.saturating_sub(newest) > SENDING_US {
        return None;
    }
    key
}

/// Whether `bus` is still the bus `served` came from, and still sending at `wall_us`.
fn still_sending(bus: Option<&PacketBus>, served: &Served, wall_us: i64) -> bool {
    bus.is_some_and(|bus| bus.id() == served.bus && sending_key(bus, wall_us).is_some())
}

/// `GET /v0/cameras/{id}/frame`: the live grant and lifecycle checks of a live lane on the frame's stream, then the
/// frame, or 409 `no_frame`; and, before answering, the same checks again with the stream still sending on the same
/// bus, since the frame may have been waited for.
pub(crate) async fn frame(s: Arc<Shared>, proof: Proof, raw_camera: &str) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let (camera, auth) = (parsed.clone(), proof.clone());
    // A malformed camera ID is told only to a caller whose credential holds.
    let source = s
        .read(move |c| {
            auth.read_only(c, |a| match &camera {
                Some(id) => a.frame_source(id).map(Some),
                None => Ok(None),
            })
        })
        .await?;
    let (Some(source), Some(id)) = (source, parsed) else {
        return Err(Error::Rule("malformed"));
    };
    let name = source.stream.to_string();
    let bus = s.recorder.live(&name)?;
    let served = s
        .frames
        .frame(
            &source.stream,
            bus.as_ref(),
            source.aspect.clone(),
            Now::current(),
        )
        .await
        .ok_or(Error::Rule(NO_FRAME))?;
    // Again after the wait: the grant, the lifecycle (a camera disabled meanwhile, even if active again since, has no
    // frame from before), the same stream, and the stream still sending on the same bus.
    let generation = source.generation;
    let again = s
        .read(move |c| {
            proof.read_only(c, |a| {
                let now = a.frame_source(&id)?;
                a.camera_video_since(&id, generation)?;
                Ok(now)
            })
        })
        .await?;
    let bus = s.recorder.live(&name)?;
    if again.stream != source.stream
        || !still_sending(bus.as_ref(), &served, Now::current().wall_us)
    {
        return Err(Error::Rule(NO_FRAME));
    }
    response(served)
}

fn response(served: Served) -> Result<Response> {
    let content_type =
        HeaderValue::from_str(served.image.media_type).map_err(|_| Error::Unavailable)?;
    let len = served.image.bytes.len();
    let mut response = Response::new(Body::from(served.image.bytes.clone()));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    // Never kept by an HTTP cache: every read passes the grant and lifecycle checks (the server keeps the decode).
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_FRAME_US, HeaderValue::from(served.at_us));
    headers.insert(
        "x-frame-stream",
        HeaderValue::from_static(match served.stream {
            sw_media::StreamKind::Main => "main",
            sw_media::StreamKind::Sub => "sub",
        }),
    );
    headers.insert("x-frame-source-width", HeaderValue::from(served.coded.0));
    headers.insert("x-frame-source-height", HeaderValue::from(served.coded.1));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use sw_media::{Codec, Parameters};

    /// Told when a call starts, and waited on before it goes on.
    type Hold = (Mutex<Sender<()>>, Mutex<Receiver<()>>);

    /// Makes a frame naming the key picture's sequence, time and the aspect, and counts its calls; `hold` makes each
    /// call wait until the test lets it go.
    struct Counting {
        made: AtomicUsize,
        fail: bool,
        hold: Option<Hold>,
    }

    impl Counting {
        fn new() -> Arc<Counting> {
            Arc::new(Counting {
                made: AtomicUsize::new(0),
                fail: false,
                hold: None,
            })
        }
        /// A maker whose calls each say they started on the first channel and wait for a release on the second.
        fn held() -> (Arc<Counting>, Receiver<()>, Sender<()>) {
            let (release, held) = channel();
            let (started, starts) = channel();
            let maker = Arc::new(Counting {
                made: AtomicUsize::new(0),
                fail: false,
                hold: Some((Mutex::new(started), Mutex::new(held))),
            });
            (maker, starts, release)
        }
        fn made(&self) -> usize {
            self.made.load(Ordering::SeqCst)
        }
    }

    impl FrameMaker for Counting {
        fn make(
            &self,
            key: &AccessUnit,
            aspect: Option<&str>,
        ) -> std::result::Result<FrameImage, String> {
            self.made.fetch_add(1, Ordering::SeqCst);
            if let Some((started, release)) = &self.hold {
                let _ = started.lock().unwrap().send(());
                let _ = release.lock().unwrap().recv();
            }
            if self.fail {
                return Err("refused".into());
            }
            Ok(FrameImage {
                width: 640,
                height: 360,
                media_type: "image/webp",
                bytes: format!(
                    "{}@{}@{}",
                    key.sequence,
                    key.wall_us - T0,
                    aspect.unwrap_or("-")
                )
                .into_bytes(),
            })
        }

        fn rendition(
            &self,
            _units: &[AccessUnit],
            _target: usize,
            _aspect: f32,
            _deadline: std::time::Instant,
        ) -> std::result::Result<FrameImage, String> {
            Err("frames only".into())
        }
    }

    const T0: i64 = 1_800_000_000_000_000;
    const S: i64 = 1_000_000;

    fn unit(sequence: u64, key: bool, wall_us: i64) -> AccessUnit {
        AccessUnit {
            data: axum::body::Bytes::from_static(b"picture"),
            parameters: Arc::new(Parameters {
                codec: Codec::H264,
                sample_entry: Default::default(),
                width: 640,
                height: 360,
            }),
            key,
            wall_us,
            arrival_us: wall_us,
            camera_tick: 0,
            sequence,
            nominal_ticks: 4500,
        }
    }

    fn stream(name: &str) -> StreamKey {
        StreamKey::new(name, sw_media::StreamKind::Sub).unwrap()
    }

    fn frames(maker: Arc<Counting>) -> Frames {
        let frames = Frames::default();
        frames.set_maker(maker);
        frames
    }

    /// The runtime's clock now, with the wall clock at `wall_us`.
    fn at(wall_us: i64) -> Now {
        Now {
            instant: Instant::now(),
            wall_us,
        }
    }

    async fn ask(frames: &Frames, bus: &PacketBus, wall_us: i64) -> Option<String> {
        frames
            .frame(&stream("front"), Some(bus), None, at(wall_us))
            .await
            .map(|served| text(&served))
    }

    fn text(served: &Served) -> String {
        String::from_utf8(served.image.bytes.clone()).unwrap()
    }

    /// Waits on a blocking thread until a held decode says it started.
    async fn started(starts: Receiver<()>) -> Receiver<()> {
        tokio::task::spawn_blocking(move || {
            starts.recv().unwrap();
            starts
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_frame_is_made_from_the_newest_key_and_kept_for_that_key() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        bus.publish(unit(2, false, T0 + S / 10));
        bus.publish(unit(3, true, T0 + S));
        bus.publish(unit(4, false, T0 + S + S / 10));
        let first = frames
            .frame(&stream("front"), Some(&bus), None, at(T0 + S + S / 5))
            .await
            .unwrap();
        assert_eq!(
            (text(&first), first.at_us, first.bus, maker.made()),
            (format!("3@{S}@-"), T0 + S, bus.id(), 1)
        );
        // The same key picture: the same frame, and no decode.
        assert_eq!(
            ask(&frames, &bus, T0 + 2 * S).await.unwrap(),
            format!("3@{S}@-")
        );
        assert_eq!(maker.made(), 1);
        // A newer key picture is decoded as soon as it is the newest.
        bus.publish(unit(5, true, T0 + 2 * S));
        assert_eq!(
            ask(&frames, &bus, T0 + 2 * S + 1).await.unwrap(),
            format!("5@{}@-", 2 * S)
        );
        assert_eq!(maker.made(), 2);
    }

    #[tokio::test]
    async fn fresh_pictures_after_an_old_key_serve_that_key_with_its_own_time() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        // Pictures keep arriving for twelve seconds with no new key picture: the camera is sending, and its frame is
        // the newest key picture, which says when it was taken.
        for (n, after) in [0i64, 4, 8, 12].into_iter().enumerate() {
            bus.publish(unit(2 + n as u64, false, T0 + after * S));
            let served = frames
                .frame(&stream("front"), Some(&bus), None, at(T0 + after * S + 1))
                .await
                .unwrap();
            assert_eq!((text(&served), served.at_us), ("1@0@-".into(), T0));
        }
        assert_eq!(maker.made(), 1);
    }

    #[tokio::test]
    async fn every_request_checks_the_stream_is_sending_first() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        // Four seconds after the last picture: served. Six: none, though a frame was made a moment ago.
        assert!(ask(&frames, &bus, T0 + 4 * S).await.is_some());
        assert!(ask(&frames, &bus, T0 + 6 * S).await.is_none());
        // Nor is it served once the camera sends again with its key picture still the same, until a picture arrives.
        assert!(ask(&frames, &bus, T0 + 4 * S).await.is_some());
        assert_eq!(
            maker.made(),
            2,
            "the stale frame was let go, so the key picture was decoded again"
        );
    }

    #[tokio::test]
    async fn another_aspect_makes_the_frame_again() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        frames
            .frame(&stream("front"), Some(&bus), None, at(T0))
            .await
            .unwrap();
        let wide = frames
            .frame(&stream("front"), Some(&bus), Some("4:3".into()), at(T0))
            .await
            .unwrap();
        assert_eq!((text(&wide), maker.made()), ("1@0@4:3".into(), 2));
    }

    #[tokio::test]
    async fn a_disconnect_that_keeps_a_key_serves_it_only_while_the_stream_is_fresh() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        bus.publish(unit(2, false, T0 + S));
        assert!(ask(&frames, &bus, T0 + S).await.is_some());
        // A disconnect keeps only the last key on the bus: once the last picture that arrived is more than SENDING_US
        // old, no frame.
        bus.reset();
        assert!(ask(&frames, &bus, T0 + 2 * S).await.is_some());
        assert!(ask(&frames, &bus, T0 + S + SENDING_US).await.is_some());
        assert!(ask(&frames, &bus, T0 + S + SENDING_US + 1).await.is_none());
        assert_eq!(maker.made(), 1);
    }

    #[tokio::test]
    async fn a_frame_belongs_to_its_bus() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let old = PacketBus::new(0);
        old.publish(unit(1, true, T0));
        assert_eq!(ask(&frames, &old, T0).await.unwrap(), "1@0@-");
        // The bus is gone (the stream stopped): nothing.
        assert!(
            frames
                .frame(&stream("front"), None, None, at(T0 + S))
                .await
                .is_none()
        );
        // A bus replacing it, with no key picture yet: nothing, though the old frame's key was fresh.
        let replacement = PacketBus::new(0);
        assert!(ask(&frames, &replacement, T0 + S).await.is_none());
        replacement.publish(unit(1, false, T0 + S));
        assert!(ask(&frames, &replacement, T0 + S).await.is_none());
        // A new bus numbering from where the old one started: its own key picture is decoded, never the old frame
        // (made again just before, since the stream's frame was let go while the replacement had none).
        let renewed = PacketBus::new(0);
        assert_eq!(ask(&frames, &old, T0 + S).await.unwrap(), "1@0@-");
        assert_eq!(maker.made(), 2);
        // Its key picture has the old one's sequence and time: only the bus tells them apart.
        renewed.publish(unit(1, true, T0));
        assert_eq!(ask(&frames, &renewed, T0 + S).await.unwrap(), "1@0@-");
        assert_eq!(maker.made(), 3, "the new bus's key picture was decoded");
    }

    #[tokio::test]
    async fn no_bus_no_key_or_no_maker_gives_no_frame() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        assert!(
            frames
                .frame(&stream("front"), None, None, at(T0))
                .await
                .is_none()
        );
        let bus = PacketBus::new(0);
        assert!(ask(&frames, &bus, T0).await.is_none());
        // Pictures before the first key are not kept by the bus, so there is still nothing to decode.
        bus.publish(unit(1, false, T0));
        assert!(ask(&frames, &bus, T0).await.is_none());
        assert_eq!(maker.made(), 0);
        let without = Frames::default();
        bus.publish(unit(2, true, T0));
        assert!(!without.available());
        assert!(
            without
                .frame(&stream("front"), Some(&bus), None, at(T0))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_failed_decode_is_kept_until_the_next_key() {
        let maker = Arc::new(Counting {
            made: AtomicUsize::new(0),
            fail: true,
            hold: None,
        });
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        assert!(ask(&frames, &bus, T0).await.is_none());
        assert!(ask(&frames, &bus, T0 + 1).await.is_none());
        assert_eq!(maker.made(), 1);
        bus.publish(unit(2, true, T0 + 2 * S));
        assert!(ask(&frames, &bus, T0 + 2 * S + 1).await.is_none());
        assert_eq!(maker.made(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn many_asking_at_once_cost_one_decode() {
        let (maker, starts, release) = Counting::held();
        let frames = Arc::new(frames(maker.clone()));
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        let asks: Vec<_> = (0..8)
            .map(|_| {
                let (frames, bus) = (frames.clone(), bus.clone());
                tokio::spawn(async move { ask(&frames, &bus, T0).await })
            })
            .collect();
        // One decode runs; every ask waits on it.
        let _starts = started(starts).await;
        release.send(()).unwrap();
        for ask in asks {
            assert_eq!(ask.await.unwrap().unwrap(), "1@0@-");
        }
        assert_eq!(maker.made(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waits_are_bounded_and_a_decode_outlives_its_callers() {
        let (maker, starts, release) = Counting::held();
        let frames = Arc::new(frames(maker.clone()));
        let buses: Vec<PacketBus> = (0..3).map(|_| PacketBus::new(0)).collect();
        for bus in &buses {
            bus.publish(unit(1, true, T0));
        }
        let names = ["front", "back", "side"];
        // Two cameras' decodes hold both permits.
        let held: Vec<_> = (0..2)
            .map(|i| {
                let (frames, bus) = (frames.clone(), buses[i].clone());
                tokio::spawn(async move {
                    frames
                        .frame(&stream(names[i]), Some(&bus), None, at(T0))
                        .await
                })
            })
            .collect();
        let starts = started(started(starts).await).await;
        // A third camera's caller gets no frame once its wait is up, though its decode is still waiting for a permit.
        // Its clock says the request began WAIT ago less a moment, so the bound is reached at once.
        let late = Now {
            instant: Instant::now() - WAIT + Duration::from_millis(50),
            wall_us: T0,
        };
        let third = frames
            .frame(&stream(names[2]), Some(&buses[2]), None, late)
            .await;
        assert!(third.is_none());
        assert_eq!(maker.made(), 2);
        // The two held decodes' callers are still within their bound. Once released, their decodes end, and the third
        // camera's decode, still waiting, runs with a freed permit.
        release.send(()).unwrap();
        release.send(()).unwrap();
        for ask in held {
            assert!(ask.await.unwrap().is_some());
        }
        let _ = started(starts).await;
        release.send(()).unwrap();
        let third = frames
            .frame(&stream(names[2]), Some(&buses[2]), None, at(T0))
            .await
            .unwrap();
        assert_eq!(text(&third), "1@0@-");
        assert_eq!(
            maker.made(),
            3,
            "the third camera's key picture was decoded once"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_caller_that_gives_up_leaves_the_decode_to_the_next() {
        let (maker, starts, release) = Counting::held();
        let frames = Arc::new(frames(maker.clone()));
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        let first = {
            let (frames, bus) = (frames.clone(), bus.clone());
            tokio::spawn(async move { ask(&frames, &bus, T0).await })
        };
        let _starts = started(starts).await;
        // The first caller goes away mid-decode; a second asks for the same key picture and waits on the same decode.
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = {
            let (frames, bus) = (frames.clone(), bus.clone());
            tokio::spawn(async move { ask(&frames, &bus, T0).await })
        };
        release.send(()).unwrap();
        assert_eq!(second.await.unwrap().unwrap(), "1@0@-");
        assert_eq!(maker.made(), 1);
        // The permit came back when the decode ended.
        assert_eq!(frames.decoders.available_permits(), DECODERS);
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_nobody_asks_for_is_let_go_with_no_further_requests() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        assert!(ask(&frames, &bus, T0).await.is_some());
        assert_eq!(frames.table.lock().unwrap().slots.len(), 1);
        // No request after it: the sweep lets it go, and stops.
        tokio::time::sleep(KEPT * 2 + Duration::from_secs(1)).await;
        {
            let table = frames.table.lock().unwrap();
            assert!(table.slots.is_empty());
            assert!(!table.sweeping);
        }
        // A later request keeps its frame again, and starts the sweep again.
        assert!(ask(&frames, &bus, T0 + 1).await.is_some());
        assert!(frames.table.lock().unwrap().sweeping);
        assert_eq!(maker.made(), 2);
    }

    #[tokio::test]
    async fn a_group_that_outgrows_the_ring_is_sending_while_its_pictures_arrive() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        // Twelve seconds of large pictures after one key picture, past the ring's 56 MiB bound: it keeps only the key.
        let big = axum::body::Bytes::from(vec![0u8; 128 * 1024]);
        for n in 1..=600u64 {
            let mut delta = unit(1 + n, false, T0 + n as i64 * 20_000);
            delta.data = big.clone();
            bus.publish(delta);
        }
        assert_eq!(bus.since(i64::MAX).frames.len(), 1);
        let served = frames
            .frame(&stream("front"), Some(&bus), None, at(T0 + 12 * S + 1))
            .await
            .unwrap();
        assert_eq!((text(&served), served.at_us), ("1@0@-".into(), T0));
        // The pictures stop: no frame once the last one is older than the sending window.
        assert!(
            ask(&frames, &bus, T0 + 12 * S + SENDING_US + 1)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn still_from_3600_picture_group_clones_only_the_key() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(15 * S);
        let key_params = Arc::new(Parameters {
            codec: Codec::H265,
            sample_entry: Default::default(),
            width: 3840,
            height: 2160,
        });
        let delta_params = Arc::new(Parameters {
            codec: Codec::H265,
            sample_entry: Default::default(),
            width: 3840,
            height: 2160,
        });
        let key_data = axum::body::Bytes::from(vec![0u8; 2_000_000]);
        let delta_data = axum::body::Bytes::from(vec![0u8; 12_000]);
        let mut key_unit = unit(1, true, T0);
        key_unit.parameters = key_params.clone();
        key_unit.data = key_data;
        bus.publish(key_unit);
        for n in 1..=3600u64 {
            let mut delta = unit(1 + n, false, T0 + n as i64 * 50_000);
            delta.parameters = delta_params.clone();
            delta.data = delta_data.clone();
            bus.publish(delta);
        }
        let last_wall = T0 + 3600 * 50_000;
        let key_before = Arc::strong_count(&key_params);
        let delta_before = Arc::strong_count(&delta_params);
        let clones_before = sw_media::access_unit_clones();
        let picked = sending_key(&bus, last_wall + 1).expect("key must be returned");
        let clones_during = sw_media::access_unit_clones() - clones_before;
        assert_eq!(picked.sequence, 1);
        assert_eq!(
            clones_during, 1,
            "sending_key must clone only the single key picture (no temporary whole-group snapshot)"
        );
        assert_eq!(Arc::strong_count(&key_params), key_before + 1);
        assert_eq!(
            Arc::strong_count(&delta_params),
            delta_before,
            "camera still lookup must not clone deltas"
        );
        drop(picked);
        let frame_clones_before = sw_media::access_unit_clones();
        let served = frames
            .frame(&stream("front"), Some(&bus), None, at(last_wall + 1))
            .await
            .unwrap();
        let frame_clones = sw_media::access_unit_clones() - frame_clones_before;
        assert_eq!(
            frame_clones, 1,
            "serving a still must clone only the single key picture during the lookup"
        );
        assert_eq!((text(&served), served.at_us), ("1@0@-".into(), T0));
    }

    /// Waits until `frames` has started `jobs` decode jobs in all, looking every millisecond.
    async fn jobs_started(frames: &Frames, jobs: u64) {
        while frames.jobs.load(Ordering::SeqCst) < jobs {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_the_newest_key_is_decoded_after_a_wait_for_a_permit() {
        let (maker, starts, release) = Counting::held();
        let frames = Arc::new(frames(maker.clone()));
        let names = ["front", "back", "side"];
        let buses: Vec<PacketBus> = (0..3).map(|_| PacketBus::new(0)).collect();
        // Two cameras' decodes hold both permits.
        let mut held = Vec::new();
        for i in 0..2 {
            buses[i].publish(unit(1, true, T0));
            let (frames, bus) = (frames.clone(), buses[i].clone());
            held.push(tokio::spawn(async move {
                frames
                    .frame(&stream(names[i]), Some(&bus), None, at(T0))
                    .await
            }));
        }
        let starts = started(started(starts).await).await;
        // Meanwhile the third camera sends three key pictures, each asked for while no permit is free.
        let side = &buses[2];
        let mut asks = Vec::new();
        for k in 0..3u64 {
            let wall = T0 + k as i64 * S;
            side.publish(unit(10 + k, true, wall));
            let (mine, bus) = (frames.clone(), side.clone());
            asks.push(tokio::spawn(async move {
                mine.frame(&stream("side"), Some(&bus), None, at(wall))
                    .await
            }));
            jobs_started(&frames, 3 + k).await;
        }
        release.send(()).unwrap();
        release.send(()).unwrap();
        for ask in held {
            assert!(ask.await.unwrap().is_some());
        }
        // The two older jobs end at their permits without decoding; the newest decodes once, and every caller gets
        // it, with its own key picture's time.
        let _ = started(starts).await;
        release.send(()).unwrap();
        for ask in asks {
            let served = ask.await.unwrap().unwrap();
            assert_eq!(
                (text(&served), served.at_us),
                (format!("12@{}@-", 2 * S), T0 + 2 * S)
            );
        }
        assert_eq!(
            maker.made(),
            3,
            "only the newest of the three key pictures was decoded"
        );
        let table = frames.table.lock().unwrap();
        let slot = &table.slots[&stream("side")];
        assert!(slot.pending.is_none());
        assert_eq!(slot.made.as_ref().unwrap().source.sequence, 12);
        assert_eq!(frames.decoders.available_permits(), DECODERS);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replaced_job_never_fills_the_slot_of_the_job_that_replaced_it() {
        let (maker, starts, release) = Counting::held();
        let frames = Arc::new(frames(maker.clone()));
        let (back, front) = (PacketBus::new(0), PacketBus::new(0));
        back.publish(unit(1, true, T0));
        front.publish(unit(1, true, T0));
        let ask = |name: &'static str, bus: &PacketBus, aspect: Option<&str>| {
            let (frames, bus, aspect) = (frames.clone(), bus.clone(), aspect.map(str::to_owned));
            tokio::spawn(async move {
                frames
                    .frame(&stream(name), Some(&bus), aspect, at(T0))
                    .await
            })
        };
        // Another camera's decode holds one permit; the front camera's first job, at 4:3, holds the other.
        let other = ask("back", &back, None);
        let starts = started(starts).await;
        let first = ask("front", &front, Some("4:3"));
        let starts = started(starts).await;
        // Its aspect changes to 16:9 and back to 4:3: two more jobs, waiting for a permit, the last one current.
        let wide = ask("front", &front, Some("16:9"));
        jobs_started(&frames, 3).await;
        let again = ask("front", &front, Some("4:3"));
        jobs_started(&frames, 4).await;
        // The other camera's decode ends: the 16:9 job, replaced, gives its permit to the current 4:3 job unused.
        release.send(()).unwrap();
        assert!(other.await.unwrap().is_some());
        let starts = started(starts).await;
        assert!(wide.await.unwrap().is_none(), "nothing at 16:9 any more");
        // The first job ends: its caller has its picture, but the slot still waits for the current job.
        release.send(()).unwrap();
        assert_eq!(text(&first.await.unwrap().unwrap()), "1@0@4:3");
        {
            let table = frames.table.lock().unwrap();
            let slot = &table.slots[&stream("front")];
            assert!(slot.made.is_none(), "the replaced job kept nothing");
            assert_eq!(slot.pending.as_ref().unwrap().job, 4);
        }
        release.send(()).unwrap();
        assert_eq!(text(&again.await.unwrap().unwrap()), "1@0@4:3");
        assert_eq!(maker.made(), 3, "the 16:9 job never decoded");
        drop(starts);
        let table = frames.table.lock().unwrap();
        assert!(table.slots[&stream("front")].made.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_asked_for_just_after_a_sweep_goes_within_kept_and_one_sweep() {
        let maker = Counting::new();
        let frames = frames(maker.clone());
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        let start = Instant::now();
        assert!(ask(&frames, &bus, T0).await.is_some());
        // Asked again just after the first sweep.
        tokio::time::sleep_until(start + SWEEP_EVERY + Duration::from_millis(1)).await;
        assert!(ask(&frames, &bus, T0 + 1).await.is_some());
        let last = Instant::now();
        // Still kept just short of KEPT after that request; gone by KEPT and one sweep after it.
        tokio::time::sleep_until(last + KEPT - Duration::from_millis(10)).await;
        assert_eq!(frames.table.lock().unwrap().slots.len(), 1);
        tokio::time::sleep_until(last + KEPT + SWEEP_EVERY + Duration::from_millis(10)).await;
        let table = frames.table.lock().unwrap();
        assert!(table.slots.is_empty());
        assert!(!table.sweeping);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_stream_is_let_go_while_its_decode_is_held() {
        let (maker, starts, release) = Counting::held();
        let frames = Arc::new(frames(maker.clone()));
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));
        let asked = {
            let (frames, bus) = (frames.clone(), bus.clone());
            tokio::spawn(async move { ask(&frames, &bus, T0).await })
        };
        let _starts = started(starts).await;
        // The paused clock doesn't move by itself while a decode runs on a blocking thread: it is moved here. The
        // caller gives up after its bound; nobody asks again while the decode stays held.
        tokio::time::advance(WAIT + Duration::from_millis(1)).await;
        assert!(asked.await.unwrap().is_none());
        for _ in 0..(KEPT + SWEEP_EVERY).as_secs() {
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert!(
            frames.table.lock().unwrap().slots.is_empty(),
            "let go with its decode under way"
        );
        // The decode ends: it finds its stream gone and keeps nothing; its permit comes back.
        release.send(()).unwrap();
        let all = frames.decoders.acquire_many(DECODERS as u32).await.unwrap();
        drop(all);
        assert!(frames.table.lock().unwrap().slots.is_empty());
        assert_eq!(maker.made(), 1);
    }

    #[test]
    fn the_response_carries_the_frame_time_and_is_never_stored() {
        let served = Served {
            image: Arc::new(FrameImage {
                width: 640,
                height: 360,
                media_type: "image/webp",
                bytes: vec![1, 2, 3],
            }),
            at_us: T0,
            bus: 1,
            coded: (640, 480),
            stream: sw_media::StreamKind::Sub,
        };
        let r = response(served).unwrap();
        let h = r.headers();
        assert_eq!(h["content-type"], "image/webp");
        assert_eq!(h["content-length"], "3");
        assert_eq!(h["cache-control"], "no-store");
        assert_eq!(h["x-frame-us"], T0.to_string().as_str());
        assert_eq!(h["x-frame-stream"], "sub");
        assert_eq!(h["x-frame-source-width"], "640");
        assert_eq!(h["x-frame-source-height"], "480");
    }

    #[tokio::test]
    async fn low_priority_permit_leaves_one_decoder_free_for_frames_and_serializes_low_priority() {
        let maker = Counting::new();
        let frames = Arc::new(frames(maker.clone()));
        let bus = PacketBus::new(0);
        bus.publish(unit(1, true, T0));

        // Hold one low-priority permit.
        let held = frames.acquire_low_priority().await.expect("first permit");

        // A second low-priority acquire must wait while the first is held.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), frames.acquire_low_priority())
                .await
                .is_err(),
            "at most one low-priority decode runs at a time"
        );

        // Meanwhile a preview frame decode still gets the remaining decoder permit immediately.
        let served = tokio::time::timeout(Duration::from_secs(1), ask(&frames, &bus, T0))
            .await
            .expect("preview frame must not block behind a low-priority decode")
            .expect("frame decoded");
        assert_eq!(served, "1@0@-");

        // Once the first low-priority permit drops, the next low-priority acquire succeeds.
        drop(held);
        let next = tokio::time::timeout(Duration::from_secs(1), frames.acquire_low_priority())
            .await
            .expect("second low-priority permit after drop");
        assert!(next.is_some());
    }
}
