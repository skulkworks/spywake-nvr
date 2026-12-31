//! Tracks on recorded lanes: the stored samples of the camera's live runs, sent beside its recorded pictures.
//!
//! A recorded lane with `tracks: true` sends, in each epoch that starts at a picture played at up to 4×:
//! - Timing with `detector_period_us` 100,000 and zero delay (zero period in key-only epochs, which carry no tracks);
//! - after the reset key, the seed: each track of the live runs alive at that picture, at its last stored sample
//!   before it (`StoreReader::active_tracks_before`), so a parked car shows at once;
//! - then every stored sample of the live runs from that picture on, as operation 1, each record after the first
//!   picture at or after its time, in time order (`StoreReader::camera_samples`);
//! - operation 3 for every track it sent, one detector period after the track's stored end (a recorded track has no
//!   time of removal, and the client needs its last box drawn before the end arrives);
//! - on a lane that asked for it (`still`, capability analysis.still), operation 6 right after each sample, seed or
//!   window, that the store marks still: the track was not moving at that sample (parked replay). Only for a track
//!   the lane remembers (`KNOWN_TRACKS`), so can end.
//!
//! The store is read on its own two threads, never on the socket's task and never on the footage threads, one read
//! per lane at a time, each read covering at most `WINDOW_US` of picture time and `WINDOW_SAMPLES` samples. Pictures
//! never wait for a read: records go out only when a read has delivered them, after the picture they follow, so a slow
//! store makes them late (and a client draws late records as lifecycle only), never the pictures. A seek, step, scrub,
//! play, gap or format change starts a fresh epoch and so a fresh read with its own seed (for a positioning command,
//! started as soon as it lands on its key, before Positioned, so it runs during the client's round trip); a
//! positioning command or the lane closing drops everything read for the old epoch before its reply, so no record of
//! an old epoch follows the barrier (a pause keeps its epoch for the paused picture, below). A lane that reaches its binding's end reads no more pictures, finishes its reads up to its last
//! picture and sends the records due before it closes as ended, waiting at most [`DRAIN`]. Replay runs are never
//! read: both reads are limited to live runs in the store itself.
//!
//! A held picture near now. Samples newer than [`SETTLE_US`] may not be stored yet, so a
//! playing lane reads only older ones. A lane whose picture stays on screen (a seek, step or scrub landed, or a pause)
//! needs only what that picture needs, but no read can tell that the store has all of it: a still track stores a sample
//! only every 5 s, and the tracker stores its skipped last sample when the track ends, after later samples of other
//! tracks and after its own time may have passed the settle horizon. So the lane reads the held picture's whole span
//! again and again: the seed at a key at or before the picture on screen ([`Held::from`]: the epoch's start after a
//! seek, step or scrub; after a pause of play the newest key sent at least [`LOOKBACK_US`] before the last picture, so
//! the picture the client shows, which can be behind the last one sent, is in it) and every sample from that key to the
//! picture. It reads every [`NEAR`] while the picture is newer than the settle horizon, then once more, and no more.
//! Each of those reads is one logical read, all its pages included; a page that fails or is refused is tried again
//! after [`RETRY`] at most twice ([`HELD_FAILURES`]), after which the lane stops reading for that picture. So a held
//! picture costs at most about 14 reads (3 s of reads every 250 ms and the last one), after which it is an ordinary
//! settled picture; a lane held again (a new seek or step) starts a new epoch and its own reads. Each read sends what
//! the lane has not sent in the epoch (by track and time; a client takes a sample sent again as the same one), and
//! withdraws a track it sent that the read found neither in the seed nor in the span (its end was stored after the
//! lane sent it, before the key): an operation 3 earlier than every sample sent for it, so the held picture ends with
//! the boxes a fresh seek to it draws. Those records may carry earlier times than records already sent, and a pause
//! keeps the epoch for them: the records up to the paused picture follow its reply (none past it, and what was read
//! past it is dropped), until the next positioning command. Far from now a held picture whose span was read reads
//! nothing more.
use crate::footage::Footage;
use crate::live_tracks::DETECTOR_PERIOD_US;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use sw_analysis_store::{CameraSamples, SampleRow, StoreError, StoreReader};
use sw_wire::{BoxSample, MAX_TRACKS, Track, TrackOp};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Opens a read connection to the analysis store (`AnalysisRoutes::reader`).
pub(crate) type ReaderFactory =
    Arc<dyn Fn() -> std::result::Result<StoreReader, StoreError> + Send + Sync>;

/// Threads that read the analysis store for recorded lanes.
pub(crate) const THREADS: usize = 2;
/// Reads that may wait for one of them; beyond it a read is refused and the lane tries again after [`RETRY`].
pub(crate) const QUEUE: usize = 64;

/// Where a lane's store reads run and what they open.
#[derive(Clone)]
pub(crate) struct Reads {
    pub pool: Footage,
    pub reader: ReaderFactory,
}

/// Samples one read takes at most.
pub(crate) const WINDOW_SAMPLES: usize = 2048;
/// Picture time one read covers at most, µs: no more than one `camera_samples` call reads.
const WINDOW_US: i64 = 10_000_000;
const _: () = assert!(WINDOW_US <= sw_analysis_store::CAMERA_SAMPLES_SPAN_US);
/// A lane reads on once less than this much picture time after its newest picture is read, µs.
const LOOKAHEAD_US: i64 = 5_000_000;
/// Tracks a seed holds at most: the ones with the newest samples.
pub(crate) const SEED_TRACKS: usize = 256;
/// Tracks a lane remembers in order to end them, at most; a track beyond it is sent without its operation 3.
pub(crate) const KNOWN_TRACKS: usize = 1024;
/// Samples this close to the newest picture time may not be stored yet (analysis delay plus the writer's 500 ms
/// batches), so a read stops this far before the server's time and looks again later, µs.
const SETTLE_US: i64 = 3_000_000;
/// After a refused or failed read, a lane looks again after this.
const RETRY: Duration = Duration::from_secs(1);
/// A held picture newer than the settle rule looks at the store again this often.
const NEAR: Duration = Duration::from_millis(250);
/// After a pause of play, a held picture's span starts at the newest key sent at least this long before the last
/// picture sent, so it holds the picture the client shows (credit runs ahead of presentation), µs.
const LOOKBACK_US: i64 = 2_000_000;
/// Failed or refused pages a held picture's read is tried again after, at most; then the lane stops reading for it.
const HELD_FAILURES: u8 = 2;
/// Below the settle horizon, a read covers at least this much picture time unless it reaches the binding's end, µs.
const STEP_US: i64 = 1_000_000;
/// Records written after one picture at most; the rest follow the next pictures, or go while the lane waits.
pub(super) const RECORDS_PER_TURN: usize = 16;
/// A lane that reached its end waits at most this long for its reads up to its last picture before it closes: the
/// settle horizon plus a second for the reads themselves, so a binding ending at the newest picture still gets its
/// last boxes once they are stored, while a stuck store holds only that lane's close, and only this long. Samples the
/// store has not taken in by then (an analysis more than `SETTLE_US` behind) are not sent: the last seconds of such a
/// binding have no boxes.
pub(super) const DRAIN: Duration = Duration::from_millis(SETTLE_US as u64 / 1000 + 1000);

/// Memory charged to a recorded binding that asked for tracks, on top of its footage: the queue (at most two reads
/// plus a seed and the ends, `QUEUED_MAX` entries of at most 64 bytes with their record), one read in flight
/// (`WINDOW_SAMPLES` samples of at most 64 bytes), the tracks remembered (`KNOWN_TRACKS` of at most 64 bytes) and a
/// held picture's samples sent (`HELD_SENT` of at most 64 bytes), rounded up to 1 MiB.
pub(crate) const CHARGE: usize = 1024 * 1024;
/// Entries a lane's queue holds at most: a read starts only below `WINDOW_SAMPLES` queued, adds at most that many
/// samples, and the seed and ends add at most `SEED_TRACKS` and `KNOWN_TRACKS`; each sample may bring its operation 6.
pub(crate) const QUEUED_MAX: usize = 2 * (2 * WINDOW_SAMPLES + SEED_TRACKS) + KNOWN_TRACKS;
/// Samples an epoch remembers as sent, at most: one window and a seed. Past it the lane stops remembering and a
/// held picture's read may send a sample again, which a client takes as the same one; it saves sending, nothing
/// depends on it.
const HELD_SENT: usize = WINDOW_SAMPLES + SEED_TRACKS;
const _: () =
    assert!(QUEUED_MAX * 64 + WINDOW_SAMPLES * 64 + KNOWN_TRACKS * 64 + HELD_SENT * 64 <= CHARGE);

/// One record to send: its time and entries, at most `MAX_TRACKS`.
pub(super) type Out = (i64, Vec<Track>);

/// One track of a seed: its id, class and end, and its last sample before the epoch's start.
type Seeded = (Uuid, u16, Option<i64>, SampleRow);

/// What one read brought back.
struct Loaded {
    /// The seed, for the first read of an epoch.
    seed: Option<Vec<Seeded>>,
    window: CameraSamples,
    /// The read's start.
    from: i64,
    /// A page of a held picture's read.
    held: bool,
    /// Ends found for remembered open tracks the window did not report; `i64::MIN` for one gone from the store.
    looked_up: Vec<(Uuid, i64)>,
}

/// A remembered track: sent in this epoch and not yet ended.
#[derive(Clone, Copy, Debug)]
struct Known {
    /// Its stored end, once it has one.
    end: Option<i64>,
    /// Its oldest sample sent in this epoch.
    first: i64,
}

/// A held picture's reads.
struct Held {
    /// The span's start: a key at or before the picture on screen, where the seed is read.
    from: i64,
    /// The read under way.
    pass: Option<Pass>,
    /// Pages of the read under way that failed or were refused.
    failures: u8,
    /// Logical reads started.
    reads: usize,
    /// Pages read, for tests.
    pages: usize,
    /// No more reads for this picture: its last one finished, or it gave up.
    done: bool,
}

/// One logical read of a held picture's span, page by page.
struct Pass {
    /// Where its next page starts.
    next: i64,
    /// Its end: just past the picture.
    to: i64,
    /// It started with the picture behind the settle horizon: the last one.
    last: bool,
    /// Remembered tracks it found, in the seed or the span.
    seen: BTreeSet<Uuid>,
}

/// One epoch's tracks.
struct Epoch {
    reads: Reads,
    /// The lane asked for operation 6.
    still: bool,
    /// The epoch's first picture.
    start: i64,
    /// Started by `prepare` and not yet taken on by `reset`: nothing is due until its first picture is sent.
    prepared: bool,
    /// Pictures sent in this epoch reach this time.
    sent: i64,
    queue: VecDeque<Out>,
    /// Entries in `queue`.
    queued: usize,
    /// Every stored sample before this was read.
    next: i64,
    /// Keys sent: the newest at least `LOOKBACK_US` before the last picture sent (or the epoch's start), and later ones.
    keys: VecDeque<i64>,
    /// Samples sent, by time and track, from the span a hold would read on (at most `HELD_SENT`), so a held picture's
    /// reads send none of them again.
    sent_samples: BTreeSet<(i64, Uuid)>,
    /// The first read (with the seed) is done.
    seeded: bool,
    read: Option<oneshot::Receiver<Result<Loaded, StoreError>>>,
    retry: Option<Pin<Box<tokio::time::Sleep>>>,
    known: BTreeMap<Uuid, Known>,
    /// The picture sent last stays on screen (a positioning command delivered its picture, or the lane was paused):
    /// its reads.
    held: Option<Held>,
    /// When the last read of a held picture newer than the settle rule started.
    near_at: Option<tokio::time::Instant>,
}

/// The tracks side of one recorded lane that asked for tracks.
pub(super) struct StoredTracks {
    camera: Arc<str>,
    /// The lane's stream shows the analysed view (the camera's `overlay_view`, as its analysis says now).
    carries: bool,
    /// The binding's end: nothing at or after it is read.
    end: i64,
    /// The lane asked for operation 6, still, after each sample the store marks still.
    still: bool,
    epoch: Option<Epoch>,
}

impl StoredTracks {
    /// A recorded lane on `camera` bound up to `end`; `carries` is false when its stream shows a different view from
    /// the analysed one, so it never gets boxes; `still` when it asked for operation 6.
    pub fn new(camera: &str, carries: bool, end: i64, still: bool) -> Self {
        Self {
            camera: camera.into(),
            carries,
            end,
            still,
            epoch: None,
        }
    }

    /// A fresh epoch starts at the picture at `at`: what was read for the old one is dropped, and (unless the epoch is
    /// key-only, the store absent or the view different) the seed and the first stretch are read from `at`.
    ///
    /// An epoch `prepare` started at the same picture is taken on as it is, its reads kept.
    pub fn reset(&mut self, at: i64, key_only: bool, reads: Option<Reads>) {
        if let Some(e) = self.epoch.as_mut()
            && e.prepared
            && e.start == at
            && !key_only
            && reads.is_some()
        {
            e.prepared = false;
            e.sent = at;
            return;
        }
        self.epoch = None;
        let Some(reads) = reads.filter(|_| self.carries && !key_only) else {
            return;
        };
        let mut epoch = Epoch {
            reads,
            still: self.still,
            start: at,
            prepared: false,
            sent: at,
            queue: VecDeque::new(),
            queued: 0,
            next: at,
            keys: VecDeque::from([at]),
            sent_samples: BTreeSet::new(),
            seeded: false,
            read: None,
            retry: None,
            known: BTreeMap::new(),
            held: None,
            near_at: None,
        };
        epoch.start(&self.camera, self.end);
        self.epoch = Some(epoch);
    }

    /// A positioning command landed on a key at `at`, where the lane's next epoch will start: its first read (the
    /// seed and the first stretch) starts now, so it runs while the reply goes out, the client grants credit and the
    /// footage is read. Nothing of it is due until `reset` takes it on at that key's picture, so no record of it can
    /// go before the epoch's Timing.
    pub fn prepare(&mut self, at: i64, key_only: bool, reads: Option<Reads>) {
        self.reset(at, key_only, reads);
        if let Some(e) = self.epoch.as_mut() {
            e.prepared = true;
            e.sent = i64::MIN;
        }
    }

    /// Drop everything of the current epoch: a positioning command or the lane closing.
    pub fn stop(&mut self) {
        self.epoch = None;
    }

    /// The picture sent last stays on screen (a positioning command delivered it, or the lane was paused): the epoch
    /// reads only what that picture needs, its whole span again and again until the picture is behind the settle rule,
    /// then once more. What was read past the picture is dropped. An epoch whose first picture was not sent yet has
    /// nothing on screen and is dropped.
    pub fn hold(&mut self) {
        let Some(e) = self.epoch.as_mut() else {
            return;
        };
        if e.prepared {
            self.epoch = None;
            return;
        }
        if e.held.is_none() {
            e.held = Some(Held {
                from: e.keys.front().copied().unwrap_or(e.start),
                pass: None,
                failures: 0,
                reads: 0,
                pages: 0,
                done: false,
            });
            e.trim();
            // A wait for the settle rule ends now: the next poll reads what the store has.
            if e.read.is_none() {
                e.retry = None;
            }
        }
    }

    /// The lane reached its end: nothing past its newest picture sent is read. Returns whether an epoch is left to
    /// drain (its reads up to that picture, and the records they bring).
    pub fn finish(&mut self) -> bool {
        let Some(e) = self.epoch.as_ref() else {
            return false;
        };
        self.end = self.end.min(e.sent.saturating_add(1));
        true
    }

    /// Everything up to the newest picture sent was read, and every record due was taken.
    pub fn drained(&self) -> bool {
        self.epoch
            .as_ref()
            .is_none_or(|e| e.read.is_none() && e.next >= self.end && !e.due())
    }

    /// The detector period the epoch's Timing carries: the live cadence while the epoch carries tracks, else zero.
    pub fn period(&self) -> u32 {
        if self.epoch.is_some() {
            DETECTOR_PERIOD_US
        } else {
            0
        }
    }

    /// A picture at `pts` was sent in the current epoch (`key` when it is one): records up to its time may follow it.
    pub fn sent(&mut self, pts: i64, key: bool) {
        if let Some(e) = self.epoch.as_mut() {
            e.sent = e.sent.max(pts);
            if key && e.keys.back().is_none_or(|k| *k < pts) {
                e.keys.push_back(pts);
            }
            let mut moved = false;
            while e.keys.len() > 1 && e.keys[1] <= e.sent.saturating_sub(LOOKBACK_US) {
                e.keys.pop_front();
                moved = true;
            }
            // Samples before the span a hold would read are never read again.
            if moved && let Some(front) = e.keys.front() {
                e.sent_samples = e.sent_samples.split_off(&(*front, Uuid::nil()));
            }
        }
    }

    /// Take in a finished read and start the next one if it is due, without waiting; for the socket's turn after a
    /// picture, where no waker is at hand. The session's wait polls [`StoredTracks::poll_ready`] with its own.
    pub fn pump(&mut self) {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let _ = self.poll_ready(&mut cx);
    }

    /// Ready when records are due (at or before the newest picture sent); meanwhile takes in finished reads and
    /// starts the next one.
    pub fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        let (camera, end) = (self.camera.clone(), self.end);
        let Some(e) = self.epoch.as_mut() else {
            return Poll::Pending;
        };
        loop {
            if let Some(read) = e.read.as_mut() {
                match Pin::new(read).poll(cx) {
                    Poll::Pending => break,
                    Poll::Ready(Ok(Ok(loaded))) => {
                        e.read = None;
                        e.take_in(loaded);
                    }
                    Poll::Ready(result) => {
                        if let Ok(Err(error)) = result {
                            eprintln!("recorded tracks: a store read failed: {error}");
                        }
                        e.read = None;
                        e.failed();
                    }
                }
            }
            if let Some(sleep) = e.retry.as_mut() {
                if sleep.as_mut().poll(cx).is_pending() {
                    break;
                }
                e.retry = None;
            }
            if !e.start(&camera, end) {
                // A retry `start` just set is polled on the next pass, so its waker is registered before leaving.
                if e.retry.is_some() {
                    continue;
                }
                break;
            }
        }
        if e.due() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    /// Up to `max` due records, in order.
    pub fn take(&mut self, max: usize) -> Vec<Out> {
        let Some(e) = self.epoch.as_mut() else {
            return vec![];
        };
        let mut out = vec![];
        while out.len() < max && e.due() {
            if let Some(record) = e.queue.pop_front() {
                e.queued = e.queued.saturating_sub(record.1.len());
                out.push(record);
            }
        }
        out
    }

    /// Entries queued now, for tests of the bound.
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.epoch.as_ref().map_or(0, |e| e.queued)
    }

    /// Whether a read is in flight or waiting to be tried again, for tests.
    #[cfg(test)]
    pub fn busy(&self) -> bool {
        self.epoch
            .as_ref()
            .is_some_and(|e| e.read.is_some() || e.retry.is_some())
    }

    /// A held picture's logical reads started and pages read, and whether it reads no more, for tests.
    #[cfg(test)]
    pub fn held_reads(&self) -> Option<(usize, usize, bool)> {
        let h = self.epoch.as_ref()?.held.as_ref()?;
        Some((h.reads, h.pages, h.done))
    }

    /// Whether the lane waits to try again, with no read in flight, for tests.
    #[cfg(test)]
    pub fn retrying(&self) -> bool {
        self.epoch
            .as_ref()
            .is_some_and(|e| e.read.is_none() && e.retry.is_some())
    }
}

impl Epoch {
    fn due(&self) -> bool {
        self.queue.front().is_some_and(|(at, _)| *at <= self.sent)
    }

    /// Look again after [`RETRY`].
    fn wait(&mut self) {
        self.retry = Some(Box::pin(tokio::time::sleep(RETRY)));
    }

    /// A read failed or was refused: tried again after [`RETRY`]; a held picture's read at most `HELD_FAILURES` times,
    /// after which the lane reads no more for that picture.
    fn failed(&mut self) {
        if let Some(h) = self.held.as_mut()
            && h.pass.is_some()
        {
            h.failures += 1;
            if h.failures > HELD_FAILURES {
                h.pass = None;
                h.done = true;
                return;
            }
        }
        self.wait();
    }

    /// Drop what was queued past the held picture: none of it is sent while the picture is held.
    fn trim(&mut self) {
        let sent = self.sent;
        self.queue.retain(|(at, _)| *at <= sent);
        self.queued = self.queue.iter().map(|(_, r)| r.len()).sum();
    }

    /// Look again once the settle horizon reaches `at`: at least a millisecond from now, at most `SETTLE_US` plus a
    /// window (a clock that jumps back is looked at again by then).
    fn settle_until(&mut self, at: i64, now: i64) {
        let us = at
            .saturating_add(SETTLE_US)
            .saturating_sub(now)
            .clamp(1_000, SETTLE_US.saturating_add(WINDOW_US));
        let wait = Duration::from_micros(u64::try_from(us).unwrap_or(1_000));
        self.retry = Some(Box::pin(tokio::time::sleep(wait)));
    }

    /// Start the next read if one is due. Returns whether one started.
    fn start(&mut self, camera: &Arc<str>, end: i64) -> bool {
        if self.read.is_some() || self.retry.is_some() || self.queued >= WINDOW_SAMPLES {
            return false;
        }
        let now = sw_ingest::wall_clock_us();
        let horizon = now.saturating_sub(SETTLE_US);
        let held = self.held.is_some();
        let (seed, from, to) = if let Some(h) = self.held.as_mut() {
            if h.done {
                return false;
            }
            let (seed, from, to) = match h.pass.as_ref() {
                // The next page of the read under way.
                Some(p) => (None, p.next, p.to),
                None => {
                    let to = self.sent.saturating_add(1).min(end);
                    let last = horizon >= to;
                    // Already behind the horizon when held, its span read behind it: nothing more to read.
                    if last && h.reads == 0 && self.next >= to {
                        h.done = true;
                        return false;
                    }
                    if !last {
                        let at = tokio::time::Instant::now();
                        if let Some(at_last) = self.near_at
                            && at < at_last + NEAR
                        {
                            self.retry = Some(Box::pin(tokio::time::sleep_until(at_last + NEAR)));
                            return false;
                        }
                        self.near_at = Some(at);
                    }
                    h.reads += 1;
                    h.failures = 0;
                    h.pass = Some(Pass {
                        next: h.from,
                        to,
                        last,
                        seen: BTreeSet::new(),
                    });
                    (Some(h.from), h.from, to)
                }
            };
            h.pages += 1;
            (seed, from, to.min(from.saturating_add(WINDOW_US)))
        } else {
            if self.next >= end
                || (self.seeded && self.next.saturating_sub(self.sent) >= LOOKAHEAD_US)
            {
                return false;
            }
            let want = self.next.saturating_add(WINDOW_US).min(end);
            // Samples newer than the horizon may not be stored yet. The first read (the seed, of samples before the
            // epoch's start) waits until that start is behind it; a later one until it covers a whole window, at
            // least `STEP_US`, or the rest up to the end. So a lane near the horizon reads about once a step, and a
            // lane that ended reads its last stretch as soon as it settles.
            let enough = if self.seeded {
                want.min(self.next.saturating_add(STEP_US))
            } else {
                self.next.saturating_add(1)
            };
            if horizon < enough {
                self.settle_until(enough, now);
                return false;
            }
            let from = self.next;
            ((!self.seeded).then_some(from), from, want.min(horizon))
        };
        // Remembered tracks with no end yet, whose end the window may not report (see `read`).
        let open: Vec<Uuid> = self
            .known
            .iter()
            .filter(|(_, k)| k.end.is_none())
            .map(|(id, _)| *id)
            .collect();
        let reader = self.reads.reader.clone();
        let camera = camera.clone();
        match self
            .reads
            .pool
            .submit(move || read(&reader, &camera, seed, from, to, open, held))
        {
            Ok(rx) => {
                self.read = Some(rx);
                true
            }
            Err(_) => {
                self.failed();
                false
            }
        }
    }

    /// Queue what a read brought back: the seed first (all before its key), then the window's samples and the ends
    /// that fall in it, by time; a sample already sent in this epoch is not sent again (`send`), and a held picture's
    /// read withdraws the tracks it did not find (`page`).
    fn take_in(&mut self, loaded: Loaded) {
        let Loaded {
            seed,
            window,
            from,
            held,
            looked_up,
        } = loaded;
        // A read started before the picture was held (its records past the picture are dropped below).
        let held = held && self.held.is_some();
        // The remembered tracks the read found, for a held picture's reconciling (`page`).
        let mut seen = BTreeSet::new();
        if let Some(mut seed) = seed {
            self.seeded = true;
            // The tracks with the newest samples when there are too many; then oldest first, by track at one time.
            seed.sort_by_key(|(id, _, _, s)| (std::cmp::Reverse(s.at_us), *id));
            seed.truncate(SEED_TRACKS);
            seed.sort_by_key(|(id, _, _, s)| (s.at_us, *id));
            let mut entries = Vec::with_capacity(seed.len());
            for (id, class, end, sample) in seed {
                seen.insert(id);
                if let Some(entry) = self.send(id, class, &sample) {
                    self.remember(id, end, sample.at_us);
                    entries.push((sample.at_us, entry));
                    entries.extend(self.still_of(id, &sample));
                }
            }
            self.push(entries);
        }
        let ends: BTreeMap<Uuid, Option<i64>> =
            window.tracks.iter().map(|t| (t.track, t.end_us)).collect();
        seen.extend(ends.keys().copied());
        for (id, end) in looked_up {
            if let Some(k) = self.known.get_mut(&id) {
                k.end = Some(end);
            }
        }
        let mut entries: Vec<(i64, Track)> = Vec::with_capacity(window.samples.len());
        for s in &window.samples {
            seen.insert(s.track);
            if let Some(entry) = self.send(s.track, s.class, &s.sample) {
                self.remember(
                    s.track,
                    ends.get(&s.track).copied().flatten(),
                    s.sample.at_us,
                );
                entries.push((s.sample.at_us, entry));
                entries.extend(self.still_of(s.track, &s.sample));
            }
        }
        for (id, end) in &ends {
            if let Some(k) = self.known.get_mut(id) {
                k.end = *end;
            }
        }
        let through = window.through_us;
        let mut ended = vec![];
        for (id, k) in &self.known {
            let Some(end) = k.end else { continue };
            let at = end.saturating_add(i64::from(DETECTOR_PERIOD_US)).max(from);
            if at < through {
                ended.push((at, *id));
            }
        }
        for (at, id) in ended {
            self.known.remove(&id);
            entries.push((at, end_of(id)));
        }
        self.next = self.next.max(through);
        if held {
            self.page(through, seen, &mut entries);
        }
        // Measured before ends at one time, then by track; a sample's operation 6 stays right after it (a stable sort).
        entries.sort_by_key(|(at, t)| (*at, matches!(t.op, TrackOp::End), t.id));
        self.push(entries);
        if self.held.is_some() {
            self.trim();
        }
    }

    /// A page of the held picture's read is in: the read goes on from `through`, or, at its end, withdraws every track
    /// it sent that the read found neither in the seed nor in the span. Such a track's end was stored after it was
    /// sent, before the key, so a fresh seek to the picture would not send it: an operation 3 just before its oldest
    /// sample sent takes it off the client's picture (a client drops a track's samples after its operation 3).
    fn page(&mut self, through: i64, seen: BTreeSet<Uuid>, entries: &mut Vec<(i64, Track)>) {
        let Some(h) = self.held.as_mut() else { return };
        let Some(p) = h.pass.as_mut() else { return };
        p.seen
            .extend(seen.into_iter().filter(|id| self.known.contains_key(id)));
        p.next = through;
        h.failures = 0;
        if through < p.to {
            return;
        }
        let pass = h.pass.take().expect("a read under way");
        h.done = pass.last;
        let gone: Vec<(Uuid, i64)> = self
            .known
            .iter()
            .filter(|(id, _)| !pass.seen.contains(id))
            .map(|(id, k)| (*id, k.first))
            .collect();
        for (id, first) in gone {
            self.known.remove(&id);
            entries.push((first.saturating_sub(1), end_of(id)));
        }
    }

    /// Operation 1 for a stored sample (`measured`) not sent in this epoch yet, remembered as sent while there is room
    /// (`HELD_SENT`): a held picture's reads read samples again.
    fn send(&mut self, id: Uuid, class: u16, s: &SampleRow) -> Option<Track> {
        if self.sent_samples.contains(&(s.at_us, id)) {
            return None;
        }
        let entry = measured(id, class, s)?;
        if self.sent_samples.len() < HELD_SENT {
            self.sent_samples.insert((s.at_us, id));
        }
        Some(entry)
    }

    /// Operation 6 for a sample just sent, when the lane asked for it, the store marks the sample still and the lane
    /// remembers the track, so can end it: a client holds a still box until its operation 3, and one past
    /// `KNOWN_TRACKS` goes as a plain sample, which a client expires as any bright box.
    fn still_of(&self, id: Uuid, s: &SampleRow) -> Option<(i64, Track)> {
        (self.still && s.still && self.known.contains_key(&id)).then(|| {
            (
                s.at_us,
                Track {
                    id: id.into_bytes(),
                    op: TrackOp::Still,
                },
            )
        })
    }

    /// Remember a track sent in this epoch with a sample at `at`, so it can be ended; at most `KNOWN_TRACKS`.
    fn remember(&mut self, id: Uuid, end: Option<i64>, at: i64) {
        if self.known.len() < KNOWN_TRACKS || self.known.contains_key(&id) {
            let k = self.known.entry(id).or_insert(Known { end, first: at });
            k.first = k.first.min(at);
        }
    }

    /// Queue entries sorted by time, one record per time, at most `MAX_TRACKS` entries to a record. A sample and its
    /// operation 6 go in one record: a new record starts before a sample whose pair would not fit.
    fn push(&mut self, entries: Vec<(i64, Track)>) {
        let mut entries = entries.into_iter().peekable();
        while let Some((at, entry)) = entries.next() {
            let id = entry.id;
            let mut group = vec![entry];
            group.extend(
                entries
                    .next_if(|(t, next)| *t == at && next.op == TrackOp::Still && next.id == id)
                    .map(|(_, still)| still),
            );
            self.queued += group.len();
            match self.queue.back_mut() {
                Some((t, record)) if *t == at && record.len() + group.len() <= MAX_TRACKS => {
                    record.extend(group);
                }
                _ => self.queue.push_back((at, group)),
            }
        }
    }
}

/// Operation 3 for a track.
fn end_of(id: Uuid) -> Track {
    Track {
        id: id.into_bytes(),
        op: TrackOp::End,
    }
}

/// Operation 1 for a stored sample, if it is a measured one that passes the wire's checks: a v1 server sends no
/// predicted boxes, and a sample that could not be encoded would cost its whole record.
fn measured(id: Uuid, class: u16, s: &SampleRow) -> Option<Track> {
    let valid = s.measured
        && s.w > 0
        && s.h > 0
        && s.x.checked_add(s.w).is_some()
        && s.y.checked_add(s.h).is_some();
    valid.then(|| Track {
        id: id.into_bytes(),
        op: TrackOp::Measured(BoxSample {
            class,
            confidence: s.confidence,
            x: s.x,
            y: s.y,
            width: s.w,
            height: s.h,
        }),
    })
}

/// One read, on a store thread: the seed at `seed` if asked, the samples in `[from, to)`, and the end of each open
/// track in `open` that the window does not report (one that stopped before `from` with its last sample sent but not
/// stored, which only happens when the lane plays footage recorded after its earlier reads). `held` for a page of a
/// held picture's read.
fn read(
    reader: &ReaderFactory,
    camera: &str,
    seed: Option<i64>,
    from: i64,
    to: i64,
    open: Vec<Uuid>,
    held: bool,
) -> Result<Loaded, StoreError> {
    let r = reader()?;
    let seed = match seed {
        Some(at) => Some(
            r.active_tracks_before(camera, at)?
                .into_iter()
                .map(|(t, s)| (t.row.uuid, t.row.class, t.row.end_us, s))
                .collect(),
        ),
        None => None,
    };
    let window = r.camera_samples(camera, from, to, WINDOW_SAMPLES)?;
    let reported: BTreeSet<Uuid> = window.tracks.iter().map(|t| t.track).collect();
    let mut looked_up = vec![];
    for id in open.into_iter().filter(|id| !reported.contains(id)) {
        match r.track(id)? {
            Some(t) => looked_up.extend(t.row.end_us.map(|end| (id, end))),
            // Gone from the store: it ended at a time not known any more, before this window.
            None => looked_up.push((id, i64::MIN)),
        }
    }
    Ok(Loaded {
        seed,
        window,
        from,
        held,
        looked_up,
    })
}
