//! A snapshot's main-stream rendition (capability `snapshots.main`): a sharper third width, up to
//! [`WIDTH`] wide, decoded from the camera's main stream at the snapshot's own picture time and stored with the
//! snapshot, made the first time `GET /snapshots/{id}?width=` asks for more than the 640 a snapshot is stored at.
//!
//! - **What it is made from.** The main-stream picture nearest the snapshot's time (within [`NEAREST_US`]; the same
//!   picture on a camera analysed on its main stream) by the server's time for each stream. That time is anchored to
//!   when each stream's pictures arrive, so the picture can differ from the analysed one by the difference in the two
//!   encoders' delays. Footage is used as the server records it, in presentation order today: a
//!   camera that sends B-pictures records with breaks. Decoded from the key picture its decode starts at through the
//!   pictures after it ([`FrameMaker::rendition`]). The ring's nearest picture and each storage location's are
//!   compared by time before any is read, and the nearest is decoded: from the stream's packet ring while it holds
//!   that run whole, else from the recorded segment (the footage threads read it). A snapshot whose footage is no
//!   longer held by either (retention, a storage location away) gets none: the answer says `footage_gone`; a run too
//!   long to decode gives `none`; a snapshot under [`RECENT_US`] old whose main-stream pictures are all before it is
//!   `pending`.
//! - **Its size.** At most [`WIDTH`] wide, never wider or taller than the decoded picture, at the proportions of the
//!   snapshot's stored widths, so it shows exactly what the 640 shows. A main stream no wider than 640 gives nothing a
//!   snapshot lacks: nothing is stored, and the answer says `none`.
//! - **One at a time, after everything else.** One worker makes renditions, in turn, across the server; it decodes
//!   with one of the preview frames' decoder permits ([`crate::frames::DECODERS`]), so on-demand decodes stay at two
//!   however many frames and renditions are asked for, and the server's maker runs the decode and encode at a lower
//!   priority (the utility service class). Each is given [`TIME_LIMIT`] in all, checked between its stages (the
//!   footage read, the decode, before encoding, after opening the pack, and immediately before the SQLite commit):
//!   past it, the rendition stops at the next stage and stores nothing, except that a SQLite commit already started
//!   may still finish. Its slot (and its decoder permit) is held until its work has really ended,
//!   never freed by the limit alone, so a decode or a drive that does not answer holds renditions back, logged once,
//!   while camera frames keep the other permit.
//! - **Nobody waits long.** A request that finds the worker idle starts its snapshot's rendition and waits for it at
//!   most [`WAIT`]; one that finds the worker busy (with this snapshot or another) queues its snapshot (at most
//!   [`QUEUE`] waiting) and does not wait. Either way, without a rendition by then, the answer is the largest stored
//!   width at once, `pending`, and the rendition is made for the next ask.
//! - **Outcomes that give none are remembered** for [`REMEMBERED`], so a snapshot without footage or with a narrow main
//!   stream is not looked at again on every ask; after that it is tried again. `pending` is never remembered: footage
//!   threads that were busy, or a moment under [`RECENT_US`] old whose footage isn't found yet, are tried again at the
//!   next ask.

use crate::{Shared, frames::FrameImage};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use sw_media::{AccessUnit, StreamKey};
use sw_store::{ArchiveReader, PlaybackItem, Position};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

/// The widest rendition: the main stream's width, when narrower.
pub const WIDTH: u16 = 1920;
/// A rendition must be wider than this to be stored: the snapshot's own widths go this far.
pub const STORED_ABOVE: u16 = sw_analysis_store::SNAPSHOT_WIDTH;
/// The longest a request waits for a rendition it started.
pub const WAIT: Duration = Duration::from_secs(2);
/// The longest one rendition may take, reading, decoding, encoding and storing.
pub const TIME_LIMIT: Duration = Duration::from_secs(20);
/// The main-stream picture used is the one nearest the snapshot's time, and at most this far from it, in µs.
pub const NEAREST_US: i64 = 1_000_000;
/// The most pictures one rendition decodes (a key and the pictures after it): the packet ring's own limit.
pub const MAX_PICTURES: usize = 512;
/// The most bytes of compressed pictures one rendition decodes.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Snapshots waiting for the worker at most; an ask past that is answered `pending` and queued at a later ask.
pub const QUEUE: usize = 16;
/// How long an outcome that gave no rendition is remembered.
pub const REMEMBERED: Duration = Duration::from_secs(60);
/// The most outcomes remembered; past that the oldest are forgotten.
const REMEMBER_AT_MOST: usize = 1024;
/// A snapshot this recent (µs) whose main-stream footage is not found yet may still be recorded: it is pending, not
/// gone (the main stream may lag the analysed one, and the segment is written a moment after the ring has it).
const RECENT_US: i64 = 10_000_000;

/// `missing`, for a snapshot taken at `at_us`, at `now_us`: footage not found for a moment under [`RECENT_US`] old is
/// pending.
fn not_yet(missing: Missing, at_us: i64, now_us: i64) -> Missing {
    if missing == Missing::FootageGone && now_us.saturating_sub(at_us) < RECENT_US {
        Missing::Pending
    } else {
        missing
    }
}

/// Stores a made rendition with the snapshot `id` ([`sw_analysis_store::AnalysisStore::append_rendition`], on the
/// stills' writer), unless its deadline (the third argument) has passed by the time its row would be stored:
/// `Ok(true)` when stored, `Ok(false)` when not (the snapshot removed meanwhile, or the deadline passed), and `Err`
/// with why it could not be, for the log. Blocks: called on a blocking thread.
pub type RenditionStore =
    Arc<dyn Fn(Uuid, FrameImage, std::time::Instant) -> Result<bool, String> + Send + Sync>;

/// What a request is told about a rendition it does not get (`X-Snapshot-Rendition`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Missing {
    /// Being made, or waiting to be: ask again.
    Pending,
    /// The main stream's footage at the snapshot's time is no longer held.
    FootageGone,
    /// None can be made: the main stream is no wider than the stored widths, or could not be decoded.
    None,
}

impl Missing {
    pub(crate) fn header(self) -> &'static str {
        match self {
            Missing::Pending => "pending",
            Missing::FootageGone => "footage_gone",
            Missing::None => "none",
        }
    }
}

/// What came of one rendition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Stored (or already there).
    Made,
    /// Not made, for this reason.
    Not(Missing),
}

/// What an ask found.
pub(crate) enum Asked {
    /// Already decided: no rendition, for this reason.
    Known(Missing),
    /// Being made or queued by an earlier ask, or queued by this one: ask again.
    Pending,
    /// Started by this ask: told here when it ends.
    Started(watch::Receiver<Option<Outcome>>),
}

/// One snapshot to make a rendition of: its main stream, and where the outcome is told.
pub(crate) struct Job {
    id: Uuid,
    stream: StreamKey,
    tell: watch::Sender<Option<Outcome>>,
}

#[derive(Default)]
struct State {
    /// Whether the worker runs.
    running: bool,
    /// Snapshots waiting for the worker.
    queue: VecDeque<Job>,
    /// Snapshots being made or waiting.
    busy: std::collections::HashSet<Uuid>,
    /// Outcomes that gave none, and when.
    remembered: HashMap<Uuid, (Missing, Instant)>,
}

/// The renditions being made, and what stores them.
#[derive(Default)]
pub(crate) struct Renditions {
    store: RwLock<Option<RenditionStore>>,
    state: Mutex<State>,
    /// The time limit, when a test sets one.
    limit: Mutex<Option<Duration>>,
}

impl Renditions {
    pub(crate) fn set_store(&self, store: RenditionStore) {
        *self.store.write().unwrap_or_else(|e| e.into_inner()) = Some(store);
    }

    fn store(&self) -> Option<RenditionStore> {
        self.store.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Each rendition's time limit: [`time_limit`], or a test's own.
    fn limit(&self) -> Duration {
        self.limit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or_else(time_limit)
    }

    #[cfg(test)]
    pub(crate) fn set_limit(&self, limit: Duration) {
        *self.limit.lock().unwrap_or_else(|e| e.into_inner()) = Some(limit);
    }

    /// Whether renditions can be made here, so `GET /v0/info` lists `snapshots.main`: the analysis store's routes, a
    /// store for renditions, and a maker that decodes.
    pub(crate) fn available(&self, shared: &Shared) -> bool {
        self.store().is_some()
            && shared.frames.maker().is_some()
            && crate::analysis::get_routes(shared).is_ok()
    }

    /// Asks for the rendition of snapshot `id`, whose camera's main stream is `stream`, at `now`; `start` is called
    /// with the job when this ask starts the worker (the server spawns [`work`] with it).
    pub(crate) fn ask(
        &self,
        id: Uuid,
        stream: StreamKey,
        now: Instant,
        start: impl FnOnce(Job),
    ) -> Asked {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .remembered
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < REMEMBERED);
        if let Some((missing, _)) = state.remembered.get(&id) {
            return Asked::Known(*missing);
        }
        if state.busy.contains(&id) {
            return Asked::Pending;
        }
        let (tell, told) = watch::channel(None);
        let job = Job { id, stream, tell };
        if state.running {
            if state.queue.len() < QUEUE {
                state.busy.insert(id);
                state.queue.push_back(job);
            }
            return Asked::Pending;
        }
        state.running = true;
        state.busy.insert(id);
        drop(state);
        start(job);
        Asked::Started(told)
    }

    /// The job `id` ended with `outcome` at `now`; the next one waiting, if any (otherwise the worker stops).
    fn ended(&self, id: Uuid, outcome: Outcome, now: Instant) -> Option<Job> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.busy.remove(&id);
        // Pending (busy footage threads, a moment not recorded yet) is tried again at the next ask.
        if let Outcome::Not(missing) = outcome
            && missing != Missing::Pending
        {
            if state.remembered.len() >= REMEMBER_AT_MOST {
                let oldest = state
                    .remembered
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(id, _)| *id);
                if let Some(oldest) = oldest {
                    state.remembered.remove(&oldest);
                }
            }
            state.remembered.insert(id, (missing, now));
        }
        let next = state.queue.pop_front();
        if next.is_none() {
            state.running = false;
        }
        next
    }
}

/// The worker: makes `job`'s rendition, then each one queued, one at a time, and stops when none is left. Each runs to
/// its end: one past its limit stops at its next stage (a SQLite commit already started may still finish), and the next
/// waits until it has ended.
pub(crate) async fn work(shared: Arc<Shared>, mut job: Job) {
    loop {
        let limit = shared.renditions.limit();
        let deadline = std::time::Instant::now() + limit;
        let outcome = {
            let mut making = std::pin::pin!(make(&shared, &job, deadline));
            match tokio::time::timeout(limit, &mut making).await {
                Ok(outcome) => outcome,
                Err(_) => {
                    eprintln!(
                        "snapshot {}: its main-stream rendition has run past its time limit ({} s) and will stop at \
                         its next stage (a commit already started may still finish); no other rendition starts until \
                         its decode or storage answers",
                        job.id,
                        limit.as_secs_f32()
                    );
                    making.await
                }
            }
        };
        let _ = job.tell.send(Some(outcome));
        match shared.renditions.ended(job.id, outcome, Instant::now()) {
            Some(next) => job = next,
            None => return,
        }
    }
}

/// [`TIME_LIMIT`]; in test builds, `SW_TEST_RENDITION_LIMIT_MS` when set, so a test can run past it.
fn time_limit() -> Duration {
    if crate::TEST_HOOKS
        && let Some(ms) = std::env::var("SW_TEST_RENDITION_LIMIT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    TIME_LIMIT
}

/// Makes and stores one rendition by `deadline`: past it, at the end of any stage (or immediately before the SQLite
/// commit), it stops with none; a SQLite commit already started may still finish.
async fn make(shared: &Arc<Shared>, job: &Job, deadline: std::time::Instant) -> Outcome {
    let late = || std::time::Instant::now() >= deadline;
    let (Some(maker), Some(store)) = (shared.frames.maker(), shared.renditions.store()) else {
        return Outcome::Not(Missing::None);
    };
    let Ok(routes) = crate::analysis::get_routes(shared) else {
        return Outcome::Not(Missing::None);
    };
    let id = job.id;
    let source = shared
        .run_read(move || {
            let reader = (routes.reader)().map_err(crate::analysis::map_store_error)?;
            reader
                .snapshot_source(id)
                .map_err(crate::analysis::map_store_error)
        })
        .await;
    let source = match source {
        Ok(Some(source)) => source,
        Ok(None) => return Outcome::Not(Missing::None),
        Err(error) => {
            eprintln!("snapshot {id}: its main-stream rendition could not be looked up: {error}");
            return Outcome::Not(Missing::None);
        }
    };
    if source.sizes.iter().any(|(w, _)| *w > STORED_ABOVE) {
        return Outcome::Made;
    }
    if late() {
        return Outcome::Not(Missing::None);
    }
    // The proportions of the snapshot's own widest picture, so the rendition shows what it shows.
    let Some(aspect) = source
        .sizes
        .last()
        .filter(|(_, h)| *h > 0)
        .map(|(w, h)| f32::from(*w) / f32::from(*h))
    else {
        return Outcome::Not(Missing::None);
    };
    let now_us = sw_ingest::wall_clock_us();
    let found = match group(shared, &job.stream, source.at_us, now_us, deadline).await {
        Ok(found) => found,
        Err(missing) => {
            return Outcome::Not(not_yet(missing, source.at_us, sw_ingest::wall_clock_us()));
        }
    };
    if late() {
        return Outcome::Not(Missing::None);
    }
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Outcome::Not(Missing::None);
    }
    let permit = match tokio::time::timeout(remaining, shared.frames.acquire_low_priority()).await {
        Ok(Some(permit)) => permit,
        Ok(None) | Err(_) => return Outcome::Not(Missing::None),
    };
    if late() {
        return Outcome::Not(Missing::None);
    }
    let from = found.from;
    let picture = found
        .units
        .get(found.target)
        .map_or((0, 0), |u| (u.wall_us, u.sequence));
    let made = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        maker.rendition(&found.units, found.target, aspect, deadline)
    })
    .await;
    let image = match made {
        Ok(Ok(image)) => image,
        Ok(Err(reason)) => {
            eprintln!("snapshot {id}: its main-stream rendition could not be made: {reason}");
            return Outcome::Not(Missing::None);
        }
        Err(_) => return Outcome::Not(Missing::None),
    };
    if late() {
        return Outcome::Not(Missing::None);
    }
    test_note(shared, id, from, picture, &image);
    if image.width <= STORED_ABOVE {
        return Outcome::Not(Missing::None);
    }
    let stored = tokio::task::spawn_blocking(move || store(id, image, deadline)).await;
    match stored {
        Ok(Ok(true)) => Outcome::Made,
        Ok(Ok(false)) => Outcome::Not(Missing::None),
        Ok(Err(reason)) => {
            eprintln!("snapshot {id}: its main-stream rendition could not be stored: {reason}");
            Outcome::Not(Missing::None)
        }
        Err(_) => Outcome::Not(Missing::None),
    }
}

/// Where the pictures to decode came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The stream's packet ring.
    Ring,
    /// The recorded segment.
    Segment,
}

/// The pictures to decode: `units[target]` is the one wanted, `units[0]` the key its decode starts at.
pub(crate) struct Group {
    pub(crate) units: Vec<AccessUnit>,
    pub(crate) target: usize,
    pub(crate) from: Origin,
}

/// Why the pictures to the one nearest the moment are not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// No picture within [`NEAREST_US`], no key to start its decode from, or a picture missing on the way to it.
    Absent,
    /// The run to it is longer than [`MAX_PICTURES`] or [`MAX_BYTES`]: the footage is there, but no rendition is made
    /// of it (`none`).
    TooLong,
}

/// What [`choose`] found: the ring's picture is the nearest (with the nearest archive candidate kept alongside so
/// the caller can fall back without another index scan if the ring group disappears), or the run read from a storage
/// location.
pub(crate) enum Chosen {
    Ring { archive: Option<(usize, Position)> },
    Recorded(Vec<AccessUnit>, usize),
}

/// The run of the main stream's pictures that decodes to the picture nearest `at_us`, at `now_us`.
/// The ring's nearest picture and each storage location's are compared by time before any picture is read, and the
/// nearest is used: from the ring when it is there, else read from its location on a footage thread, waited for until
/// the read ends (one that starts past `deadline` reads nothing). For a snapshot under [`RECENT_US`] old whose
/// pictures are all before it (the main stream behind the analysed one), `pending`: asked again, the nearer one may be
/// there.
pub(crate) async fn group(
    shared: &Arc<Shared>,
    stream: &StreamKey,
    at_us: i64,
    now_us: i64,
    deadline: std::time::Instant,
) -> Result<Group, Missing> {
    let bus = shared.recorder.live(&stream.to_string()).ok().flatten();
    let recent = now_us.saturating_sub(at_us) < RECENT_US;
    let readers: Arc<[ArchiveReader]> = shared
        .recorder
        .readable_archives()
        .map_err(|_| Missing::None)?
        .into();
    let lookup_readers = Arc::clone(&readers);
    let lookup_stream = stream.clone();
    let lookup_footage = shared.footage.clone();
    let fallback_stream = stream.clone();
    let fallback_footage = shared.footage.clone();
    select_group(
        bus.as_ref(),
        at_us,
        move |ring_at, ring_later| async move {
            let reading = lookup_footage.submit(move || {
                if std::time::Instant::now() >= deadline {
                    return Err(Missing::None);
                }
                choose(
                    &lookup_readers,
                    &lookup_stream,
                    at_us,
                    ring_at,
                    ring_later,
                    recent,
                )
            });
            // The footage threads are busy: tried again at the next ask.
            let reading = reading.map_err(|_| Missing::Pending)?;
            match reading.await {
                Ok(result) => result,
                // The read panicked.
                Err(_) => Err(Missing::None),
            }
        },
        move |reader_idx, pos| async move {
            if std::time::Instant::now() >= deadline {
                return Err(Missing::Pending);
            }
            let reading = fallback_footage.submit(move || {
                if std::time::Instant::now() >= deadline {
                    return Err(Missing::Pending);
                }
                read_archive_fallback(&readers, &fallback_stream, at_us, reader_idx, pos)
            });
            let reading = reading.map_err(|_| Missing::Pending)?;
            match reading.await {
                Ok(result) => result,
                Err(_) => Err(Missing::Pending),
            }
        },
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RingCandidate {
    wall_us: i64,
    sequence: u64,
    too_long: bool,
}

/// Inspects `bus` without cloning any pictures: whether the ring has a picture at or after `at_us`, and its nearest
/// usable candidate (marking `too_long` when the decode run exceeds [`MAX_PICTURES`] or [`MAX_BYTES`]).
fn ring_inspect(bus: &sw_ingest::PacketBus, at_us: i64) -> (bool, Option<RingCandidate>) {
    bus.inspect_since(at_us, |truncated, groups| {
        let ring_later = groups.iter().any(|g| g.iter().any(|u| u.wall_us >= at_us));
        if truncated {
            return (ring_later, None);
        }
        let refs: Vec<&AccessUnit> = groups.iter().flat_map(|g| g.iter()).collect();
        let candidate = ring_pick_refs(&refs, at_us).map(|(target, run)| RingCandidate {
            wall_us: refs[target].wall_us,
            sequence: refs[target].sequence,
            too_long: run.is_err(),
        });
        (ring_later, candidate)
    })
}

/// Extracts and clones only the decode run (`start..=target`, at most [`MAX_PICTURES`] and [`MAX_BYTES`]) for the
/// chosen picture `sequence` from `bus`. Returns `None` if the ring no longer holds that complete run.
fn ring_take_run(
    bus: &sw_ingest::PacketBus,
    at_us: i64,
    sequence: u64,
) -> Option<(Vec<AccessUnit>, usize)> {
    bus.inspect_since(at_us, |truncated, groups| {
        if truncated {
            return None;
        }
        let refs: Vec<&AccessUnit> = groups.iter().flat_map(|g| g.iter()).collect();
        if !refs.first().is_some_and(|u| u.key) {
            return None;
        }
        let target = refs.iter().position(|u| u.sequence == sequence)?;
        let start = run_to_refs(&refs, target).ok()?;
        let units: Vec<AccessUnit> = refs[start..=target].iter().map(|&u| u.clone()).collect();
        Some((units, target - start))
    })
}

async fn select_group<F, Fut, B, BFut>(
    bus: Option<&sw_ingest::PacketBus>,
    at_us: i64,
    lookup: F,
    fallback: B,
) -> Result<Group, Missing>
where
    F: FnOnce(Option<i64>, bool) -> Fut,
    Fut: std::future::Future<Output = Result<Chosen, Missing>>,
    B: FnOnce(usize, Position) -> BFut,
    BFut: std::future::Future<Output = Result<(Vec<AccessUnit>, usize), Missing>>,
{
    let (ring_later, candidate) = bus.map_or((false, None), |bus| ring_inspect(bus, at_us));
    let ring_at = candidate.map(|c| c.wall_us);
    match lookup(ring_at, ring_later).await {
        Ok(Chosen::Ring { archive }) => {
            let (Some(bus), Some(candidate)) = (bus, candidate) else {
                return Err(Missing::None);
            };
            if candidate.too_long {
                return Err(Missing::None);
            }
            if let Some((units, target)) = ring_take_run(bus, at_us, candidate.sequence) {
                return Ok(Group {
                    units,
                    target,
                    from: Origin::Ring,
                });
            }
            // The selected ring group disappeared during the archive lookup: fall back to the archive candidate
            // already found by that lookup if any, otherwise return an uncached miss (`Pending`) so the next ask tries
            // again.
            if let Some((reader_idx, pos)) = archive {
                let (units, target) = fallback(reader_idx, pos).await?;
                return Ok(Group {
                    units,
                    target,
                    from: Origin::Segment,
                });
            }
            Err(Missing::Pending)
        }
        Ok(Chosen::Recorded(units, target)) => Ok(Group {
            units,
            target,
            from: Origin::Segment,
        }),
        Err(missing) => Err(missing),
    }
}

/// Reads the archive fallback candidate located during [`choose`] when the winning ring run disappeared before it
/// could be taken. An unreadable or absent fallback returns [`Missing::Pending`] (uncached) so the next ask retries.
fn read_archive_fallback(
    readers: &[ArchiveReader],
    stream: &StreamKey,
    at_us: i64,
    reader_idx: usize,
    target: Position,
) -> Result<(Vec<AccessUnit>, usize), Missing> {
    match read_run(&readers[reader_idx], stream, at_us, target) {
        Ok(Ok(run)) => Ok(run),
        Ok(Err(Unusable::TooLong)) => Err(Missing::None),
        Ok(Err(Unusable::Absent)) => Err(Missing::Pending),
        Err(error) => {
            eprintln!("a snapshot rendition skips a storage location that cannot be read: {error}");
            Err(Missing::Pending)
        }
    }
}

/// From the ring's pictures (starting at a key, in decode order), the picture nearest `at_us` and where its decode
/// starts, when the ring holds a picture within [`NEAREST_US`] whose run is whole — including when the ring's oldest
/// retained key comes after `at_us`, since a key picture decodes on its own.
#[cfg(test)]
pub(crate) fn ring_pick(
    units: &[AccessUnit],
    at_us: i64,
) -> Option<(usize, Result<usize, Unusable>)> {
    let refs: Vec<&AccessUnit> = units.iter().collect();
    ring_pick_refs(&refs, at_us)
}

fn ring_pick_refs(units: &[&AccessUnit], at_us: i64) -> Option<(usize, Result<usize, Unusable>)> {
    if !units.first().is_some_and(|u| u.key) {
        return None;
    }
    let target = nearest_refs(units, at_us)?;
    match run_to_refs(units, target) {
        Err(Unusable::Absent) => None,
        run => Some((target, run)),
    }
}

/// In `units` (decode order), the picture nearest `at_us` (the earlier on a tie) within [`NEAREST_US`].
#[cfg(test)]
pub(crate) fn nearest(units: &[AccessUnit], at_us: i64) -> Option<usize> {
    let refs: Vec<&AccessUnit> = units.iter().collect();
    nearest_refs(&refs, at_us)
}

fn nearest_refs(units: &[&AccessUnit], at_us: i64) -> Option<usize> {
    let target = (0..units.len())
        .min_by_key(|&i| (units[i].wall_us.abs_diff(at_us), units[i].wall_us, i))?;
    (units[target].wall_us.abs_diff(at_us) <= NEAREST_US.unsigned_abs()).then_some(target)
}

/// In `units` (decode order), where the decode of `units[target]` starts: the last key before it in decode order shown
/// at or before it (a picture shown before the key that precedes it, a leading picture of an open group, starts a
/// group earlier). [`Unusable::Absent`] when there is no such key or the run skips a picture, and
/// [`Unusable::TooLong`] past [`MAX_PICTURES`] or [`MAX_BYTES`].
#[cfg(test)]
pub(crate) fn run_to(units: &[AccessUnit], target: usize) -> Result<usize, Unusable> {
    let refs: Vec<&AccessUnit> = units.iter().collect();
    run_to_refs(&refs, target)
}

fn run_to_refs(units: &[&AccessUnit], target: usize) -> Result<usize, Unusable> {
    let wanted = units.get(target).ok_or(Unusable::Absent)?;
    let start = (0..=target)
        .rev()
        .find(|&i| units[i].key && units[i].wall_us <= wanted.wall_us)
        .ok_or(Unusable::Absent)?;
    let run = &units[start..=target];
    if !run
        .windows(2)
        .all(|w| w[0].sequence.checked_add(1) == Some(w[1].sequence))
    {
        return Err(Unusable::Absent);
    }
    let bytes: u64 = run.iter().map(|u| u.data.len() as u64).sum();
    if run.len() > MAX_PICTURES || bytes > MAX_BYTES {
        return Err(Unusable::TooLong);
    }
    Ok(start)
}

/// [`nearest`] and [`run_to`] together: the key the decode starts at and the picture nearest `at_us`.
#[cfg(test)]
pub(crate) fn pick(units: &[AccessUnit], at_us: i64) -> Result<(usize, usize), Unusable> {
    let target = nearest(units, at_us).ok_or(Unusable::Absent)?;
    Ok((run_to(units, target)?, target))
}

/// One storage location's picture nearest the moment, before anything is read: its position (when within
/// [`NEAREST_US`]), and a picture at or after the moment in that location, if any.
struct Located {
    target: Option<Position>,
    later: Option<Position>,
}

/// Chooses the picture nearest `at_us` from the ring or a storage location. `ring_at` is the ring's nearest
/// picture with a complete run, and `ring_later` says whether the ring holds a picture at or after `at_us`.
/// Only the nearest candidate is attempted. If the ring wins and its run disappears before it can be taken, the
/// nearest archive candidate from the same lookup is tried, subject to the recent-snapshot rule.
/// A recent snapshot with an earlier candidate waits with `Pending` until a readable picture reaches `at_us`.
/// An unreadable selected archive run or one that exceeds the decode budget returns `None` (remembered for
/// [`REMEMBERED`]). An unreadable fallback returns `Pending`. Returns `FootageGone` when no candidate is held.
/// Runs on a footage thread.
pub(crate) fn choose(
    readers: &[ArchiveReader],
    stream: &StreamKey,
    at_us: i64,
    ring_at: Option<i64>,
    ring_later: bool,
    recent: bool,
) -> Result<Chosen, Missing> {
    let mut candidates: Vec<(u64, i64, usize, Option<Position>)> = Vec::new();
    let mut later_positions: Vec<(usize, Position)> = Vec::new();
    if let Some(at) = ring_at {
        candidates.push((at.abs_diff(at_us), at, 0, None));
    }
    for (i, reader) in readers.iter().enumerate() {
        match locate(reader, stream, at_us) {
            Ok(Some(found)) => {
                if let Some(p) = found.later {
                    later_positions.push((i, p));
                }
                if let Some(p) = found.target {
                    candidates.push((p.wall_us.abs_diff(at_us), p.wall_us, i + 1, Some(p)));
                }
            }
            Ok(None) => {}
            Err(error) => eprintln!(
                "a snapshot rendition skips a storage location that cannot be read: {error}"
            ),
        }
    }
    if candidates.is_empty() {
        return Err(Missing::FootageGone);
    }
    // Rank by distance, then source (ring, then storage locations in order), whatever the sign of the difference.
    candidates.sort_by_key(|&(distance, at, rank, _)| (distance, rank, at));
    let (_, best_at, rank, position) = candidates[0];
    let archive = if position.is_none() {
        candidates
            .iter()
            .skip(1)
            .find_map(|&(_, _, r, p)| p.map(|pos| (r - 1, pos)))
    } else {
        None
    };
    // A recent snapshot with an earlier candidate waits for a readable picture at or after the requested time.
    // An archive fallback cannot rely on the ring's earlier inspection after the selected run goes away.
    let best_needs_later = recent && best_at < at_us && !ring_later;
    let fallback_needs_later = recent && archive.is_some_and(|(_, pos)| pos.wall_us < at_us);
    let archive_later = (best_needs_later || fallback_needs_later)
        && later_positions
            .iter()
            .any(|&(idx, pos)| is_readable(&readers[idx], stream, at_us, pos));
    if best_needs_later && !archive_later {
        return Err(Missing::Pending);
    }
    let Some(target) = position else {
        let archive = archive.filter(|_| !fallback_needs_later || archive_later);
        return Ok(Chosen::Ring { archive });
    };
    match read_run(&readers[rank - 1], stream, at_us, target) {
        Ok(Ok((units, target))) => Ok(Chosen::Recorded(units, target)),
        Ok(Err(Unusable::TooLong | Unusable::Absent)) => Err(Missing::None),
        Err(error) => {
            eprintln!("a snapshot rendition skips a storage location that cannot be read: {error}");
            Err(Missing::None)
        }
    }
}

/// Whether `target` in `reader` is actually readable from its recorded segment (not a stale index entry).
fn is_readable(reader: &ArchiveReader, stream: &StreamKey, at_us: i64, target: Position) -> bool {
    matches!(
        read_run(reader, stream, at_us, target),
        Ok(Ok(_) | Err(Unusable::TooLong))
    )
}

/// Whether `e` says the location does not hold the footage asked for.
fn absent(e: &sw_store::Error) -> bool {
    use sw_store::Error;
    matches!(e, Error::RangeGap | Error::RangeEnd | Error::Pruned)
}

/// The footage around `at_us` in one location, `None` when it holds none there.
fn bind(
    reader: &ArchiveReader,
    stream: &StreamKey,
    at_us: i64,
) -> sw_store::Result<Option<sw_store::RecordingRange>> {
    match reader.bind(
        stream,
        at_us.saturating_sub(NEAREST_US),
        at_us.saturating_add(NEAREST_US).saturating_add(1),
    ) {
        Err(e) if absent(&e) => Ok(None),
        other => other.map(Some),
    }
}

/// One location's picture nearest `at_us`, from its index alone.
fn locate(
    reader: &ArchiveReader,
    stream: &StreamKey,
    at_us: i64,
) -> sw_store::Result<Option<Located>> {
    let Some(range) = bind(reader, stream, at_us)? else {
        return Ok(None);
    };
    let around = Position {
        wall_us: at_us,
        sequence: u64::MAX,
    };
    let before = range.directional(around, false)?;
    let after = range.directional(around, true)?;
    let later = match (before, after) {
        (Some(p), _) if p.wall_us >= at_us => Some(p),
        (_, Some(p)) => Some(p),
        _ => None,
    };
    let target = [before, after]
        .into_iter()
        .flatten()
        .filter(|p| p.wall_us.abs_diff(at_us) <= NEAREST_US.unsigned_abs())
        .min_by_key(|p| (p.wall_us.abs_diff(at_us), p.wall_us));
    Ok(Some(Located { target, later }))
}

/// The run in one location that decodes the picture at `target`. The size budget (`MAX_PICTURES` and `MAX_BYTES`) is
/// checked on the pictures actually read, not on an index estimate for a run that may be unreadable.
fn read_run(
    reader: &ArchiveReader,
    stream: &StreamKey,
    at_us: i64,
    target: Position,
) -> sw_store::Result<Result<(Vec<AccessUnit>, usize), Unusable>> {
    let Some(range) = bind(reader, stream, at_us)? else {
        return Ok(Err(Unusable::Absent));
    };
    let mut playback = match range.playback(target) {
        Err(e) if absent(&e) => return Ok(Err(Unusable::Absent)),
        other => other?,
    };
    let mut units = Vec::new();
    let mut bytes: u64 = 0;
    loop {
        match playback.next_item() {
            Err(e) if absent(&e) => return Ok(Err(Unusable::Absent)),
            Err(e) => return Err(e),
            Ok(None | Some(PlaybackItem::Gap { .. })) => return Ok(Err(Unusable::Absent)),
            Ok(Some(PlaybackItem::Parameters(_))) => {}
            Ok(Some(PlaybackItem::Picture(unit))) => {
                let last = (unit.wall_us, unit.sequence) == (target.wall_us, target.sequence);
                bytes = bytes.saturating_add(unit.data.len() as u64);
                units.push(unit);
                if units.len() > MAX_PICTURES || bytes > MAX_BYTES {
                    return Ok(Err(Unusable::TooLong));
                }
                if last {
                    break;
                }
            }
        }
    }
    let target = units.len() - 1;
    Ok(Ok((units, target)))
}

/// Test builds only: one line in `<data>/test-renditions` for each rendition made: the snapshot, where its pictures
/// came from, the decoded picture's time and sequence, and the size made.
fn test_note(shared: &Shared, id: Uuid, from: Origin, picture: (i64, u64), image: &FrameImage) {
    #[cfg(feature = "test-fixtures")]
    {
        use std::io::Write;
        let from = match from {
            Origin::Ring => "ring",
            Origin::Segment => "segment",
        };
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(shared.fixtures.join("test-renditions"))
        {
            let _ = writeln!(
                file,
                "{id} {from} {} {} {}x{}",
                picture.0, picture.1, image.width, image.height
            );
        }
    }
    #[cfg(not(feature = "test-fixtures"))]
    let _ = (shared, id, from, picture, image);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_media::{Codec, Parameters, StreamKind, UnitSink};

    const T0: i64 = 1_800_000_000_000_000;
    const MS: i64 = 1_000;

    /// A unit of a 20-picture-a-second stream: `sequence`, shown at `shown` × 50 ms after T0.
    fn unit(sequence: u64, key: bool, shown: i64) -> AccessUnit {
        AccessUnit {
            data: axum::body::Bytes::from_static(b"picture"),
            parameters: Arc::new(Parameters {
                codec: Codec::H264,
                sample_entry: Default::default(),
                width: 3840,
                height: 2160,
            }),
            key,
            wall_us: T0 + shown * 50 * MS,
            arrival_us: T0 + shown * 50 * MS,
            camera_tick: 0,
            sequence,
            nominal_ticks: 4_500,
        }
    }

    /// Two groups of 20 in order, keys at 0 and 20.
    fn in_order() -> Vec<AccessUnit> {
        (0..40).map(|i| unit(i, i % 20 == 0, i as i64)).collect()
    }

    #[test]
    fn the_nearest_picture_is_taken_and_its_decode_starts_at_its_key() {
        let units = in_order();
        // Exactly a picture's time, between two (nearer the later), and a tie (the earlier).
        assert_eq!(pick(&units, T0 + 7 * 50 * MS), Ok((0, 7)));
        assert_eq!(pick(&units, T0 + 7 * 50 * MS + 30 * MS), Ok((0, 8)));
        assert_eq!(pick(&units, T0 + 7 * 50 * MS + 25 * MS), Ok((0, 7)));
        assert_eq!(pick(&units, T0 + 25 * 50 * MS), Ok((20, 25)));
        // Within a second of the last picture, and past it.
        assert_eq!(pick(&units, T0 + 39 * 50 * MS + NEAREST_US), Ok((20, 39)));
        assert_eq!(
            pick(&units, T0 + 39 * 50 * MS + NEAREST_US + 1),
            Err(Unusable::Absent)
        );
        assert_eq!(pick(&[], T0), Err(Unusable::Absent));
    }

    #[test]
    fn a_leading_picture_starts_its_decode_a_group_earlier() {
        // Decode order 0..=9 shown 0..=9, then an open group's key shown at 12 and its leading pictures 10 and 11.
        let mut units: Vec<_> = (0..10).map(|i| unit(i, i == 0, i as i64)).collect();
        units.push(unit(10, true, 12));
        units.push(unit(11, false, 10));
        units.push(unit(12, false, 11));
        units.push(unit(13, false, 13));
        assert_eq!(pick(&units, T0 + 10 * 50 * MS), Ok((0, 11)));
        assert_eq!(pick(&units, T0 + 12 * 50 * MS), Ok((10, 10)));
        assert_eq!(pick(&units, T0 + 13 * 50 * MS), Ok((10, 13)));
    }

    #[test]
    fn a_run_with_a_picture_missing_is_absent_and_one_too_long_is_refused() {
        let mut units = in_order();
        units.remove(5);
        assert_eq!(pick(&units, T0 + 8 * 50 * MS), Err(Unusable::Absent));
        // After the next key the run is whole again.
        assert_eq!(pick(&units, T0 + 22 * 50 * MS), Ok((19, 21)));
        let long: Vec<_> = (0..=MAX_PICTURES as u64)
            .map(|i| unit(i, i == 0, i as i64))
            .collect();
        assert_eq!(
            pick(&long, T0 + (MAX_PICTURES as i64 - 1) * 50 * MS),
            Ok((0, MAX_PICTURES - 1))
        );
        assert_eq!(
            pick(&long, T0 + MAX_PICTURES as i64 * 50 * MS),
            Err(Unusable::TooLong)
        );
        let mut heavy = in_order();
        heavy[3].data = vec![0; (MAX_BYTES as usize) + 1].into();
        assert_eq!(pick(&heavy, T0 + 4 * 50 * MS), Err(Unusable::TooLong));
    }

    #[test]
    fn the_ring_is_used_only_while_it_holds_the_moment() {
        let units = in_order();
        assert_eq!(ring_pick(&units, T0 + 23 * 50 * MS), Some((23, Ok(20))));
        // Only pictures before the moment: its nearest, within a second (whether a later one may still come is for
        // the caller).
        assert_eq!(ring_pick(&units[..10], T0 + 11 * 50 * MS), Some((9, Ok(0))));
        // A moment more than a second before the ring's first key, a ring that does not start at a key, or nothing
        // near the moment.
        assert!(ring_pick(&units, T0 - NEAREST_US - 1).is_none());
        assert!(ring_pick(&units[1..], T0 + 5 * 50 * MS).is_none());
        assert!(ring_pick(&units[..10], T0 + 10 * 50 * MS + NEAREST_US).is_none());
    }

    fn stream() -> StreamKey {
        StreamKey::new("cam", StreamKind::Main).unwrap()
    }

    /// Records `pictures` (time, sequence; a key first) of `stream()` in a new storage location under `dir`.
    fn record_open(dir: &std::path::Path, pictures: &[(i64, u64)]) -> sw_store::Archive {
        let root = dir.join("footage");
        std::fs::create_dir(&root).unwrap();
        let mut archive = sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(&root).unwrap()),
            root,
            index: dir.join("index.db"),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        write_pictures(&mut archive, pictures);
        archive
    }

    fn write_pictures(archive: &mut sw_store::Archive, pictures: &[(i64, u64)]) {
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let parameters = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + len].to_vec().into(),
        });
        let writer = archive.writer(&stream(), false).unwrap();
        for (i, &(wall_us, sequence)) in pictures.iter().enumerate() {
            let mut data = 3u32.to_be_bytes().to_vec();
            data.extend([if i == 0 { 0x65 } else { 0x41 }, 1, 1]);
            writer
                .push(AccessUnit {
                    parameters: parameters.clone(),
                    key: i == 0,
                    wall_us,
                    arrival_us: wall_us,
                    sequence,
                    camera_tick: (wall_us - pictures[0].0) * 9 / 100,
                    nominal_ticks: 9_000,
                    data: data.into(),
                })
                .unwrap();
        }
        drop(writer);
        archive.close_writer(&stream()).unwrap();
    }

    /// Records `pictures` of `stream()` in a new storage location under `dir` and shuts down its workers.
    fn record(dir: &std::path::Path, pictures: &[(i64, u64)]) -> sw_store::Archive {
        let mut archive = record_open(dir, pictures);
        archive.shutdown().unwrap();
        archive
    }

    /// `count` pictures `every` µs apart from `from`, numbered from `sequence`.
    fn run(from: i64, every: i64, count: u64, sequence: u64) -> Vec<(i64, u64)> {
        (0..count)
            .map(|n| (from + n as i64 * every, sequence + n))
            .collect()
    }

    const AT: i64 = 1_700_000_010_000_000;

    fn chosen_picture(chosen: Result<Chosen, Missing>) -> Result<i64, Missing> {
        chosen.map(|c| match c {
            Chosen::Ring { .. } => i64::MIN,
            Chosen::Recorded(units, target) => {
                assert!(units[0].key);
                units[target].wall_us
            }
        })
    }

    /// The first location holds a picture 400 ms before the moment, the second one at it: the
    /// second's is used, the nearest found before any picture is read; and the ring, when nearer still, wins.
    #[test]
    fn the_nearest_picture_is_taken_across_storage_locations() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let first = record(one.path(), &run(AT - 2_000_000, 100_000, 17, 0));
        let second = record(two.path(), &run(AT - 1_000_000, 100_000, 16, 100));
        let readers = [first.reader(), second.reader()];
        assert_eq!(
            chosen_picture(choose(&readers, &stream(), AT, None, false, false)),
            Ok(AT)
        );
        // In the other order too.
        let readers = [second.reader(), first.reader()];
        assert_eq!(
            chosen_picture(choose(&readers, &stream(), AT, None, false, false)),
            Ok(AT)
        );
        // The ring's picture as near: the ring, before any location is read.
        assert!(matches!(
            choose(&readers, &stream(), AT, Some(AT), true, false),
            Ok(Chosen::Ring { archive: Some(_) })
        ));
        assert_eq!(
            chosen_picture(choose(
                &readers,
                &stream(),
                AT,
                Some(AT - 300_000),
                true,
                false
            )),
            Ok(AT)
        );
    }

    /// A snapshot under 10 s old whose main-stream pictures are all before it is pending: the
    /// picture at its moment may not have come yet. Older, or once a later picture is held, the nearest is used.
    #[test]
    fn a_recent_moment_with_only_earlier_pictures_is_pending() {
        let one = tempfile::tempdir().unwrap();
        let early = record(one.path(), &run(AT - 2_000_000, 100_000, 17, 0));
        let readers = [early.reader()];
        assert_eq!(
            chosen_picture(choose(&readers, &stream(), AT, None, false, true)),
            Err(Missing::Pending)
        );
        assert_eq!(
            chosen_picture(choose(
                &readers,
                &stream(),
                AT,
                Some(AT - 450_000),
                false,
                true
            )),
            Err(Missing::Pending)
        );
        assert_eq!(
            chosen_picture(choose(&readers, &stream(), AT, None, false, false)),
            Ok(AT - 400_000)
        );
        // The ring has a later picture (one it cannot give the run of): the stream has passed the moment.
        assert_eq!(
            chosen_picture(choose(&readers, &stream(), AT, None, true, true)),
            Ok(AT - 400_000)
        );
        // Nothing held at all: gone (made pending by the caller while recent).
        assert_eq!(
            chosen_picture(choose(&[], &stream(), AT, None, false, false)),
            Err(Missing::FootageGone)
        );
    }

    /// A nearest picture whose run is too long to decode gives `none` (the footage is there, but no
    /// rendition will be made), not `footage_gone`.
    #[test]
    fn a_run_too_long_to_decode_gives_none() {
        let one = tempfile::tempdir().unwrap();
        let long = record(one.path(), &run(AT - 900_000, 1_000, 1_200, 0));
        assert_eq!(
            chosen_picture(choose(&[long.reader()], &stream(), AT, None, false, false)),
            Err(Missing::None)
        );
    }

    /// Removes every `.mp4` segment file under `dir` so its index holds stale entries whose payloads are unreadable.
    fn delete_segments(dir: &std::path::Path) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            for entry in std::fs::read_dir(&cur).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("mp4") {
                    std::fs::remove_file(&path).unwrap();
                }
            }
        }
    }

    /// A stale index entry nearer than readable earlier footage answers `none` (never falls back to
    /// the farther location), an unreadable later index entry does not clear recent one-sided `pending`, and `none` is
    /// remembered for 60 s before being tried again.
    #[test]
    fn a_stale_nearest_index_entry_answers_none_without_falling_back_and_unreadable_later_stays_pending()
     {
        let (early_dir, stale_near_dir, stale_far_dir) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        // Readable earlier footage ending at AT - 400 ms, and another readable earlier location ending at AT - 50 ms.
        let early = record(early_dir.path(), &run(AT - 2_000_000, 100_000, 17, 0));
        // Stale index entry at AT + 20 ms (nearer than AT - 400 ms).
        let stale_near = record(stale_near_dir.path(), &run(AT - 980_000, 100_000, 11, 100));
        delete_segments(stale_near_dir.path());
        // Stale index entry at AT + 400 ms (farther than AT - 50 ms, but after AT).
        let stale_far = record(stale_far_dir.path(), &run(AT + 400_000, 100_000, 3, 200));
        delete_segments(stale_far_dir.path());

        // Nearest candidate is stale (AT + 20 ms): answers `none` rather than falling back to AT - 400 ms.
        assert_eq!(
            chosen_picture(choose(
                &[early.reader(), stale_near.reader()],
                &stream(),
                AT,
                None,
                false,
                false,
            )),
            Err(Missing::None)
        );
        // Same when recent: stale nearest at AT + 20 ms still answers `none`, never falls back to AT - 400 ms.
        assert_eq!(
            chosen_picture(choose(
                &[early.reader(), stale_near.reader()],
                &stream(),
                AT,
                None,
                false,
                true,
            )),
            Err(Missing::None)
        );
        // Readable earlier at AT - 50 ms is nearer, and the only later entry (AT + 400 ms) is unreadable: while
        // recent, the one-sided pending rule considers readable candidates only, so this stays `pending`.
        let near_early_dir = tempfile::tempdir().unwrap();
        let near_early = record(
            near_early_dir.path(),
            &run(AT - 1_050_000, 100_000, 11, 300),
        );
        assert_eq!(
            chosen_picture(choose(
                &[near_early.reader(), stale_far.reader()],
                &stream(),
                AT,
                None,
                false,
                true,
            )),
            Err(Missing::Pending)
        );
        // And an unreadable over-budget later entry (AT + 200 ms, 700 pictures) does not clear recent one-sided
        // `pending` either (budget is checked on read, not on an unreadable index estimate).
        let stale_long_dir = tempfile::tempdir().unwrap();
        let stale_long = record(stale_long_dir.path(), &run(AT + 200_000, 1_000, 700, 400));
        delete_segments(stale_long_dir.path());
        assert_eq!(
            chosen_picture(choose(
                &[near_early.reader(), stale_long.reader()],
                &stream(),
                AT,
                None,
                false,
                true,
            )),
            Err(Missing::Pending)
        );
        // `none` is remembered for 60 s and retried after.
        let renditions = Renditions::default();
        let now = Instant::now();
        let id = Uuid::new_v4();
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        assert!(
            renditions
                .ended(id, Outcome::Not(Missing::None), now)
                .is_none()
        );
        assert!(matches!(
            renditions.ask(
                id,
                stream(),
                now + REMEMBERED - Duration::from_millis(1),
                |_| panic!("should be remembered"),
            ),
            Asked::Known(Missing::None)
        ));
        assert!(matches!(
            renditions.ask(id, stream(), now + REMEMBERED, |_| {}),
            Asked::Started(_)
        ));
    }

    /// A storage location the server already knows is away is excluded before choosing footage, so
    /// the online location's picture is used instead of failing on the away location's stale index.
    #[test]
    fn an_away_location_is_skipped_when_choosing_footage() {
        let (away_dir, online_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // Away location has a picture right at AT; online location has one at AT - 400 ms.
        let mut away_archive = record_open(away_dir.path(), &run(AT - 1_000_000, 100_000, 16, 0));
        let mut online_archive =
            record_open(online_dir.path(), &run(AT - 2_000_000, 100_000, 17, 100));
        // Remove the away location's footage directory and refresh its prober so the server knows it is away.
        std::fs::remove_dir_all(away_dir.path().join("footage")).unwrap();
        let away_status = away_archive.status().unwrap();
        assert!(!away_status.online);
        assert!(away_archive.status_reader().known_unavailable());
        let online_status = online_archive.status().unwrap();
        assert!(online_status.online);
        assert!(!online_archive.status_reader().known_unavailable());

        let recorder = crate::Recorder::default();
        let away_id =
            sw_api::Id::try_from("00000000-0000-4000-8000-000000000001".to_owned()).unwrap();
        let online_id =
            sw_api::Id::try_from("00000000-0000-4000-8000-000000000002".to_owned()).unwrap();
        recorder.publish(
            Default::default(),
            vec![away_archive.reader(), online_archive.reader()],
        );
        recorder.publish_locations(vec![
            crate::removal::OpenLocation {
                id: away_id,
                reader: away_archive.reader(),
                status: Some(away_archive.status_reader()),
            },
            crate::removal::OpenLocation {
                id: online_id,
                reader: online_archive.reader(),
                status: Some(online_archive.status_reader()),
            },
        ]);
        let readers = recorder.readable_archives().unwrap();
        assert_eq!(readers.len(), 1);
        assert_eq!(
            chosen_picture(choose(&readers, &stream(), AT, None, false, false)),
            Ok(AT - 400_000)
        );
        away_archive.shutdown().unwrap();
        online_archive.shutdown().unwrap();
    }

    /// On equal distance, source rank (ring, then storage locations in order) wins whatever the
    /// sign of the time difference (`T+50 ms` beats `T-50 ms` when its source has higher rank).
    #[test]
    fn equal_distances_prefer_the_ring_then_location_order_whatever_the_sign() {
        let (first_dir, second_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // `first` has a picture at AT + 50 ms; `second` has a picture at AT - 50 ms (same 50 ms distance).
        let first = record(first_dir.path(), &run(AT + 50_000, 100_000, 5, 0));
        let second = record(second_dir.path(), &run(AT - 1_050_000, 100_000, 11, 100));
        // Ring at AT + 50 ms beats archive at AT - 50 ms.
        assert!(matches!(
            choose(
                &[second.reader()],
                &stream(),
                AT,
                Some(AT + 50_000),
                true,
                false,
            ),
            Ok(Chosen::Ring { archive: Some(_) })
        ));
        // First location at AT + 50 ms beats second location at AT - 50 ms.
        assert_eq!(
            chosen_picture(choose(
                &[first.reader(), second.reader()],
                &stream(),
                AT,
                None,
                false,
                false,
            )),
            Ok(AT + 50_000)
        );
        // Reversed: second (now first in order) at AT - 50 ms beats first (now second) at AT + 50 ms.
        assert_eq!(
            chosen_picture(choose(
                &[second.reader(), first.reader()],
                &stream(),
                AT,
                None,
                false,
                false,
            )),
            Ok(AT - 50_000)
        );
    }

    /// When the ring's oldest retained key is at `T+20 ms` (after the snapshot's time, within
    /// `NEAREST_US`), that key decodes on its own and is admitted as a candidate (beating a farther archive).
    #[test]
    fn the_rings_oldest_key_after_the_moment_is_a_candidate_when_in_range() {
        let units = in_order();
        // Oldest retained key is at T0; snapshot is 20 ms earlier (key at T + 20 ms).
        assert_eq!(ring_pick(&units, T0 - 20 * MS), Some((0, Ok(0))));
        // Past NEAREST_US before the first key is still rejected.
        assert!(ring_pick(&units, T0 - NEAREST_US - 1).is_none());
        // With an archive at AT - 400 ms and the ring's oldest key at AT + 20 ms, the ring wins.
        let one = tempfile::tempdir().unwrap();
        let archive = record(one.path(), &run(AT - 2_000_000, 100_000, 17, 0));
        assert!(matches!(
            choose(
                &[archive.reader()],
                &stream(),
                AT,
                Some(AT + 20_000),
                true,
                false,
            ),
            Ok(Chosen::Ring { archive: Some(_) })
        ));
    }

    #[tokio::test]
    async fn the_first_ask_starts_the_worker_and_later_asks_are_answered_at_once() {
        let renditions = Renditions::default();
        let now = Instant::now();
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut started = Vec::new();
        let told = match renditions.ask(a, stream(), now, |job| started.push(job)) {
            Asked::Started(told) => told,
            _ => panic!("the first ask starts the worker"),
        };
        assert_eq!(started.len(), 1);
        // The same snapshot again, and another one while the worker is busy: pending at once, nothing started; the
        // other is queued, once.
        let never = |_: Job| panic!("the worker is already running");
        assert!(matches!(
            renditions.ask(a, stream(), now, never),
            Asked::Pending
        ));
        assert!(matches!(
            renditions.ask(b, stream(), now, never),
            Asked::Pending
        ));
        assert!(matches!(
            renditions.ask(b, stream(), now, never),
            Asked::Pending
        ));
        // The first ends made: told, and the worker takes the queued one next.
        let job = started.pop().unwrap();
        let _ = job.tell.send(Some(Outcome::Made));
        assert_eq!(*told.borrow(), Some(Outcome::Made));
        let next = renditions.ended(a, Outcome::Made, now).unwrap();
        assert_eq!(next.id, b);
        // The queued one ends with no footage: the worker stops, and that outcome is remembered for a minute.
        assert!(
            renditions
                .ended(b, Outcome::Not(Missing::FootageGone), now)
                .is_none()
        );
        assert!(matches!(
            renditions.ask(
                b,
                stream(),
                now + REMEMBERED - Duration::from_millis(1),
                never
            ),
            Asked::Known(Missing::FootageGone)
        ));
        // A made one is not remembered as missing: asked again, it is looked at again (and found stored).
        assert!(matches!(
            renditions.ask(a, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        assert!(renditions.ended(a, Outcome::Made, now).is_none());
        // After the minute, the snapshot without footage is tried again.
        let mut again = Vec::new();
        assert!(matches!(
            renditions.ask(b, stream(), now + REMEMBERED, |job| again.push(job)),
            Asked::Started(_)
        ));
        assert_eq!(again.len(), 1);
        assert!(renditions.ended(b, Outcome::Made, now).is_none());
        let _ = c;
    }

    #[tokio::test]
    async fn a_pending_outcome_is_not_remembered() {
        let renditions = Renditions::default();
        let now = Instant::now();
        let id = Uuid::new_v4();
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        // Ended without a rendition for now (the footage threads busy, the moment not recorded yet): asked again at
        // once, it is tried again.
        assert!(
            renditions
                .ended(id, Outcome::Not(Missing::Pending), now)
                .is_none()
        );
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
    }

    #[test]
    fn a_moment_too_recent_to_be_recorded_yet_is_pending_rather_than_gone() {
        let at = T0;
        assert_eq!(
            not_yet(Missing::FootageGone, at, at + RECENT_US - 1),
            Missing::Pending
        );
        assert_eq!(
            not_yet(Missing::FootageGone, at, at + RECENT_US),
            Missing::FootageGone
        );
        assert_eq!(not_yet(Missing::None, at, at), Missing::None);
    }

    #[tokio::test]
    async fn the_queue_is_bounded() {
        let renditions = Renditions::default();
        let now = Instant::now();
        let first = Uuid::new_v4();
        assert!(matches!(
            renditions.ask(first, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        let queued: Vec<Uuid> = (0..QUEUE + 3).map(|_| Uuid::new_v4()).collect();
        for id in &queued {
            assert!(matches!(
                renditions.ask(*id, stream(), now, |_| panic!("busy")),
                Asked::Pending
            ));
        }
        // Only the first QUEUE were queued; the rest are pending, to be queued at a later ask.
        let mut taken = vec![];
        let mut ended = first;
        while let Some(job) = renditions.ended(ended, Outcome::Made, now) {
            ended = job.id;
            taken.push(job.id);
        }
        assert_eq!(taken, queued[..QUEUE]);
        assert!(matches!(
            renditions.ask(queued[QUEUE], stream(), now, |_| {}),
            Asked::Started(_)
        ));
    }

    /// On a 3,600-picture group, the rendition path holds no cloned pictures across the archive lookup,
    /// takes only the run it needs when within the 512-picture decode limit, and rejects a moment near the end of the
    /// group without exceeding that limit.
    #[tokio::test]
    async fn long_group_rendition_holds_nothing_across_lookup_and_caps_decode_at_limit() {
        let bus = sw_ingest::PacketBus::new(15_000_000);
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
        for seq in 0..=3600u64 {
            let wall = T0 + seq as i64 * 50 * MS;
            bus.publish(AccessUnit {
                data: if seq == 0 {
                    key_data.clone()
                } else {
                    delta_data.clone()
                },
                parameters: if seq == 0 {
                    key_params.clone()
                } else {
                    delta_params.clone()
                },
                key: seq == 0,
                wall_us: wall,
                arrival_us: wall,
                camera_tick: seq as i64 * 4500,
                sequence: seq,
                nominal_ticks: 4500,
            });
        }
        let baseline_deltas = Arc::strong_count(&delta_params);
        assert_eq!(baseline_deltas, 3601);

        // 1. Near the end of the 3,600-picture group (picture 3,550 > 512 pictures from key): zero AccessUnit clones
        // before, during, or after the archive lookup, and rejected as Missing::None.
        let near_end = T0 + 3550 * 50 * MS;
        let during_end = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe = during_end.clone();
        let dp = delta_params.clone();
        let clones_before = sw_media::access_unit_clones();
        let res = select_group(
            Some(&bus),
            near_end,
            |ring_at, ring_later| async move {
                assert_eq!(ring_at, Some(near_end));
                assert!(ring_later);
                assert_eq!(
                    sw_media::access_unit_clones() - clones_before,
                    0,
                    "ring_inspect must perform zero temporary clones"
                );
                probe.store(
                    Arc::strong_count(&dp) - 1, // exclude `dp` itself
                    std::sync::atomic::Ordering::SeqCst,
                );
                Ok(Chosen::Ring { archive: None })
            },
            |_, _| async { unreachable!("no archive fallback expected") },
        )
        .await;
        assert!(matches!(res, Err(Missing::None)));
        assert_eq!(
            sw_media::access_unit_clones() - clones_before,
            0,
            "rejected over-limit rendition must clone zero pictures"
        );
        assert_eq!(
            during_end.load(std::sync::atomic::Ordering::SeqCst),
            baseline_deltas,
            "rendition lookup must not hold cloned ring pictures across the archive lookup"
        );

        // 2. Within the 512-picture limit (picture 100 of 3,600): zero clones during inspect/lookup, and only the
        // 101-picture run is cloned, never the whole 3,601-picture group.
        let early = T0 + 100 * 50 * MS;
        let during_early = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe = during_early.clone();
        let dp = delta_params.clone();
        let clones_before = sw_media::access_unit_clones();
        let got = select_group(
            Some(&bus),
            early,
            |ring_at, ring_later| async move {
                assert_eq!(ring_at, Some(early));
                assert!(ring_later);
                assert_eq!(
                    sw_media::access_unit_clones() - clones_before,
                    0,
                    "ring_inspect must perform zero temporary clones"
                );
                probe.store(
                    Arc::strong_count(&dp) - 1,
                    std::sync::atomic::Ordering::SeqCst,
                );
                Ok(Chosen::Ring { archive: None })
            },
            |_, _| async { unreachable!("no archive fallback expected") },
        )
        .await
        .unwrap();
        assert_eq!(
            sw_media::access_unit_clones() - clones_before,
            101,
            "rendition must clone only the 101-picture decode run (no temporary whole-group clone)"
        );
        assert_eq!(
            during_early.load(std::sync::atomic::Ordering::SeqCst),
            baseline_deltas,
            "rendition lookup must not hold cloned ring pictures across the archive lookup"
        );
        assert_eq!(got.units.len(), 101);
        assert_eq!(got.target, 100);
        assert!(got.units.len() <= MAX_PICTURES);
        assert_eq!(Arc::strong_count(&delta_params), baseline_deltas + 100);
        drop(got);

        // 3. Exact MAX_PICTURES boundary: index 511 (512 pictures) succeeds with 512 clones; index 512 (513 pictures)
        // is rejected with 0 clones.
        let at_limit = T0 + (MAX_PICTURES as i64 - 1) * 50 * MS;
        let clones_before = sw_media::access_unit_clones();
        let ok = select_group(
            Some(&bus),
            at_limit,
            |_, _| async { Ok(Chosen::Ring { archive: None }) },
            |_, _| async { unreachable!("no archive fallback expected") },
        )
        .await
        .unwrap();
        assert_eq!(sw_media::access_unit_clones() - clones_before, MAX_PICTURES);
        assert_eq!(ok.units.len(), MAX_PICTURES);
        assert_eq!(ok.target, MAX_PICTURES - 1);
        drop(ok);

        let past_limit = T0 + MAX_PICTURES as i64 * 50 * MS;
        let clones_before = sw_media::access_unit_clones();
        let too_long = select_group(
            Some(&bus),
            past_limit,
            |_, _| async { Ok(Chosen::Ring { archive: None }) },
            |_, _| async { unreachable!("no archive fallback expected") },
        )
        .await;
        assert!(matches!(too_long, Err(Missing::None)));
        assert_eq!(sw_media::access_unit_clones() - clones_before, 0);
    }

    /// When the chosen ring group disappears during the archive lookup, fall back to the
    /// archive candidate if one was located, and otherwise return an uncached miss so an immediate retry succeeds.
    #[tokio::test]
    async fn ring_run_lost_during_lookup_falls_back_to_archive_or_uncached_miss() {
        let dir = tempfile::tempdir().unwrap();
        let pictures = run(AT - 1_000_000, 100_000, 16, 100);
        let archive = record(dir.path(), &pictures);
        let readers = [archive.reader()];
        let readers = &readers;

        let parameters = Arc::new(Parameters {
            codec: Codec::H264,
            sample_entry: Default::default(),
            width: 640,
            height: 360,
        });
        let publish_group = |bus: &sw_ingest::PacketBus| {
            for (i, &(wall_us, seq)) in pictures.iter().enumerate() {
                bus.publish(AccessUnit {
                    data: axum::body::Bytes::from_static(b"picture"),
                    parameters: parameters.clone(),
                    key: i == 0,
                    wall_us,
                    arrival_us: wall_us,
                    camera_tick: seq as i64 * 9_000,
                    sequence: seq,
                    nominal_ticks: 9_000,
                });
            }
        };

        // Case 1: picture exists in both ring and archive (older than RECENT_US, so recent == false).
        // Pause the lookup, evict/truncate the selected group from the ring, and verify archive supplies it.
        let bus = sw_ingest::PacketBus::new(15_000_000);
        publish_group(&bus);
        let paused = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let paused_tx = paused.clone();
        let resume_rx = resume.clone();
        let bus_evict = bus.clone();
        let evictor = tokio::spawn(async move {
            paused_tx.notified().await;
            bus_evict.discontinuity();
            resume_rx.notify_one();
        });
        let got = select_group(
            Some(&bus),
            AT,
            |ring_at, ring_later| {
                let paused = paused.clone();
                let resume = resume.clone();
                async move {
                    let chosen = choose(readers, &stream(), AT, ring_at, ring_later, false);
                    paused.notify_one();
                    resume.notified().await;
                    chosen
                }
            },
            |reader_idx, pos| async move {
                read_archive_fallback(readers, &stream(), AT, reader_idx, pos)
            },
        )
        .await
        .expect("archive must supply the picture when the ring group disappears during lookup");
        evictor.await.unwrap();
        assert_eq!(got.from, Origin::Segment);
        assert_eq!(got.units[got.target].wall_us, AT);
        assert_eq!(got.units[got.target].sequence, 110);

        // Case 2: no archive candidate exists; when the ring group disappears during lookup, the miss must NOT be
        // cached so an immediate retry with the group back in the ring succeeds.
        let renditions = Renditions::default();
        let id = Uuid::new_v4();
        let now = Instant::now();
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        let bus2 = sw_ingest::PacketBus::new(15_000_000);
        publish_group(&bus2);
        let paused2 = Arc::new(tokio::sync::Notify::new());
        let resume2 = Arc::new(tokio::sync::Notify::new());
        let paused2_tx = paused2.clone();
        let resume2_rx = resume2.clone();
        let bus2_evict = bus2.clone();
        let evictor2 = tokio::spawn(async move {
            paused2_tx.notified().await;
            bus2_evict.discontinuity();
            resume2_rx.notify_one();
        });
        let miss = select_group(
            Some(&bus2),
            AT,
            |ring_at, ring_later| {
                let paused = paused2.clone();
                let resume = resume2.clone();
                async move {
                    let chosen = choose(&[], &stream(), AT, ring_at, ring_later, false);
                    paused.notify_one();
                    resume.notified().await;
                    chosen
                }
            },
            |_, _| async { unreachable!("no archive candidate exists") },
        )
        .await
        .err()
        .expect("expected a miss when ring group disappears and no archive exists");
        evictor2.await.unwrap();
        assert_eq!(miss, Missing::Pending);
        assert!(renditions.ended(id, Outcome::Not(miss), now).is_none());
        // Immediate second request at the same `now` must NOT be served from the negative cache.
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        // With the group back in the ring, the immediate retry succeeds from the ring.
        publish_group(&bus2);
        let retried =
            select_group(
                Some(&bus2),
                AT,
                |ring_at, ring_later| async move {
                    choose(&[], &stream(), AT, ring_at, ring_later, false)
                },
                |_, _| async { unreachable!("no archive candidate exists") },
            )
            .await
            .expect("immediate retry with group back in ring must succeed");
        assert_eq!(retried.from, Origin::Ring);
        assert_eq!(retried.units[retried.target].wall_us, AT);
        assert_eq!(retried.units[retried.target].sequence, 110);
        assert!(renditions.ended(id, Outcome::Made, now).is_none());

        // Case 3: a recent request loses the exact picture from the ring while the archive is 400 ms behind.
        let recent_dir = tempfile::tempdir().unwrap();
        let mut recent_archive = record_open(recent_dir.path(), &pictures[..7]);
        let recent_readers = [recent_archive.reader()];
        assert_eq!(pictures[6].0, AT - 400_000);
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        let (result, ()) = tokio::join!(
            select_group(
                Some(&bus2),
                AT,
                |ring_at, ring_later| {
                    let (readers, paused, resume) = (&recent_readers, &paused, &resume);
                    async move {
                        assert_eq!(ring_at, Some(AT));
                        let chosen = choose(readers, &stream(), AT, ring_at, ring_later, true);
                        paused.notify_one();
                        resume.notified().await;
                        chosen
                    }
                },
                |reader_idx, pos| {
                    let readers = &recent_readers;
                    async move { read_archive_fallback(readers, &stream(), AT, reader_idx, pos) }
                },
            ),
            async {
                paused.notified().await;
                bus2.discontinuity();
                resume.notify_one();
            },
        );
        let miss = match result {
            Err(missing) => missing,
            Ok(group) => panic!(
                "recent snapshot should wait, got a picture at offset {} µs",
                group.units[group.target].wall_us - AT
            ),
        };
        assert_eq!(miss, Missing::Pending);
        assert!(renditions.ended(id, Outcome::Not(miss), now).is_none());

        write_pictures(&mut recent_archive, &pictures[10..]);
        assert!(matches!(
            renditions.ask(id, stream(), now, |_| {}),
            Asked::Started(_)
        ));
        let retried = select_group(
            Some(&bus2),
            AT,
            |ring_at, ring_later| async move {
                choose(&recent_readers, &stream(), AT, ring_at, ring_later, true)
            },
            |_, _| async { unreachable!("the archive wins after receiving the exact picture") },
        )
        .await
        .expect("retry must find the newly archived picture");
        assert_eq!(retried.from, Origin::Segment);
        assert_eq!(retried.units[retried.target].wall_us, AT);
        assert_eq!(retried.units[retried.target].sequence, 110);
        assert!(renditions.ended(id, Outcome::Made, now).is_none());
        recent_archive.shutdown().unwrap();
    }
}
