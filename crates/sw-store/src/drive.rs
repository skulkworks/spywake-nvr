//! Calls on a drive that may stop answering. A drive that hangs (a network share that went away, a disk that no
//! longer responds) holds the thread that calls it until it answers, perhaps for minutes or for good. Two small parts
//! keep such calls off every thread that must keep going, the pattern first set for the stills' drive:
//!
//! - [`Probe`]: one thread of its own looks at the drive, one look at a time, every so often and whenever asked, and
//!   keeps the last answer. A reader waits at most a short time for a fresh look and otherwise takes the last answer;
//!   once a look has gone [`NOT_ANSWERING_AFTER`] without an answer, readers are told the drive is not answering.
//! - [`Hand`]: one thread of its own runs the calls that must reach the drive, one at a time. A caller waits at most
//!   its bound for its call; one that is still running is left to finish on its own, and while it runs every other
//!   call is refused at once rather than queued behind it.
//!
//! Neither thread is ever waited for: one held by a drive that does not answer ends with the process. Each part holds
//! at most one such thread.
mod filesystem;
pub use filesystem::{Identity, identity, identity_of, open_marked, space};

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A look that has run this long without an answer means the drive is not answering.
pub const NOT_ANSWERING_AFTER: Duration = Duration::from_secs(5);

/// What a [`Probe`] knows of its drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look<T> {
    /// No look has answered yet, and the first has not yet run long enough to call the drive not answering.
    Pending,
    /// The last answer. A look still running stands behind it until [`NOT_ANSWERING_AFTER`].
    Answered(T),
    /// The look in progress has run [`NOT_ANSWERING_AFTER`] or longer without an answer.
    NotAnswering,
}

impl<T> Look<T> {
    /// The answer, if one stands.
    pub fn answer(self) -> Option<T> {
        match self {
            Look::Answered(answer) => Some(answer),
            Look::Pending | Look::NotAnswering => None,
        }
    }
}

struct Seen<T> {
    last: Option<T>,
    /// When the look in progress began.
    since: Option<Instant>,
    /// Looks begun and looks finished since the start.
    begun: u64,
    done: u64,
    asked: bool,
    stopped: bool,
}

struct Shared<T> {
    seen: Mutex<Seen<T>>,
    changed: Condvar,
    /// The thread has ended (set as it returns, whatever ends it).
    ended: Arc<AtomicBool>,
}

/// A drive's prober: its thread, and its last answer, shared by every clone. Its thread stops at [`Probe::stop`] (or
/// once every clone is gone); it is never waited for.
pub struct Probe<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Clone for Probe<T> {
    fn clone(&self) -> Self {
        Probe {
            shared: self.shared.clone(),
        }
    }
}

impl<T: Clone + Send + 'static> Probe<T> {
    /// Starts a prober on a thread named `name` that runs `look` at once, then every `every` and whenever a reader
    /// asks for a fresh look. A look that gives `None` leaves the last answer standing.
    pub fn spawn(
        name: &str,
        every: Duration,
        mut look: impl FnMut() -> Option<T> + Send + 'static,
    ) -> std::io::Result<Probe<T>> {
        let shared = Arc::new(Shared {
            seen: Mutex::new(Seen {
                last: None,
                since: None,
                begun: 0,
                done: 0,
                asked: true,
                stopped: false,
            }),
            changed: Condvar::new(),
            ended: Arc::new(AtomicBool::new(false)),
        });
        // The thread holds only a weak reference between looks, so dropping every clone stops it too.
        let weak = Arc::downgrade(&shared);
        let ended = shared.ended.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                struct Ends(Arc<AtomicBool>);
                impl Drop for Ends {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::Release);
                    }
                }
                let _ends = Ends(ended);
                let mut next = Instant::now();
                loop {
                    let Some(shared) = weak.upgrade() else {
                        return;
                    };
                    {
                        let mut seen = lock(&shared.seen);
                        loop {
                            if seen.stopped {
                                return;
                            }
                            let now = Instant::now();
                            if seen.asked || now >= next {
                                break;
                            }
                            seen = shared
                                .changed
                                .wait_timeout(seen, next - now)
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                        }
                        seen.asked = false;
                        seen.since = Some(Instant::now());
                        seen.begun += 1;
                    }
                    let answer = catch_unwind(AssertUnwindSafe(&mut look)).unwrap_or(None);
                    let mut seen = lock(&shared.seen);
                    seen.since = None;
                    seen.done += 1;
                    if let Some(answer) = answer {
                        seen.last = Some(answer);
                    }
                    shared.changed.notify_all();
                    next = Instant::now() + every;
                }
            })?;
        Ok(Probe { shared })
    }
}

impl<T: Clone> Probe<T> {
    /// What the prober knows now, without asking for a look.
    pub fn last(&self) -> Look<T> {
        look_of(&lock(&self.shared.seen))
    }

    /// A fresh look: asks for one that begins now and waits for it at most `wait`, then gives what is known. A look
    /// already running that began more than `wait` ago is the drive not answering yet: it is not waited for at all,
    /// so a reader never waits on a stuck drive for more than `wait` after the look that stuck began.
    pub fn fresh(&self, wait: Duration) -> Look<T> {
        let mut seen = lock(&self.shared.seen);
        if seen.stopped || seen.since.is_some_and(|since| since.elapsed() >= wait) {
            return look_of(&seen);
        }
        // The next look to begin is one that begins after this call.
        let want = seen.begun + 1;
        seen.asked = true;
        self.shared.changed.notify_all();
        let deadline = Instant::now() + wait;
        while seen.done < want && !seen.stopped {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            seen = self
                .shared
                .changed
                .wait_timeout(seen, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        look_of(&seen)
    }

    /// The last answer, if any, even while a look has gone unanswered for longer than [`NOT_ANSWERING_AFTER`].
    pub fn kept(&self) -> Option<T> {
        lock(&self.shared.seen).last.clone()
    }

    /// Whether the prober's thread has ended: after [`Probe::stop`], once its look in progress has answered.
    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }

    /// Stops the prober's thread after its look in progress, if any.
    pub fn stop(&self) {
        lock(&self.shared.seen).stopped = true;
        self.shared.changed.notify_all();
    }
}

fn look_of<T: Clone>(seen: &Seen<T>) -> Look<T> {
    if seen
        .since
        .is_some_and(|since| since.elapsed() >= NOT_ANSWERING_AFTER)
    {
        return Look::NotAnswering;
    }
    seen.last.clone().map_or(Look::Pending, Look::Answered)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a [`Hand`] did not give a call's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Another call was still running, so this one was not started.
    Busy,
    /// The call outlived its bound; it carries on alone and its answer is dropped.
    Late,
    /// The hand's thread has gone.
    Gone,
}

type Job<S> = Box<dyn FnOnce(&mut S) + Send>;

/// A thread of its own that runs calls on a drive, one at a time, each with its caller waiting at most a bound. It owns
/// the state `S` the calls need (such as a connection), which only its calls touch. Its thread ends once every clone is
/// gone and its call in progress has returned; it is never waited for.
pub struct Hand<S> {
    jobs: SyncSender<Job<S>>,
    busy: Arc<AtomicBool>,
    refused: Arc<AtomicU64>,
}

impl<S> Clone for Hand<S> {
    fn clone(&self) -> Self {
        Hand {
            jobs: self.jobs.clone(),
            busy: self.busy.clone(),
            refused: self.refused.clone(),
        }
    }
}

impl<S: 'static> Hand<S> {
    /// Starts a hand on a thread named `name`, owning `state`.
    pub fn spawn(name: &str, mut state: S) -> std::io::Result<Hand<S>>
    where
        S: Send,
    {
        let (jobs, queue) = mpsc::sync_channel::<Job<S>>(1);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while let Ok(job) = queue.recv() {
                    job(&mut state);
                }
            })?;
        Ok(Hand {
            jobs,
            busy: Arc::new(AtomicBool::new(false)),
            refused: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Runs `call` on the hand's thread and waits at most `wait` for its answer. Refused at once while another call
    /// runs, including one whose caller has stopped waiting. A call that panics is answered as [`Refused::Gone`] and
    /// leaves the hand ready for the next.
    pub fn run<R: Send + 'static>(
        &self,
        wait: Duration,
        call: impl FnOnce(&mut S) -> R + Send + 'static,
    ) -> Result<R, Refused> {
        self.run_with(Some(wait), call)
    }

    /// Runs `call` on the hand's thread and waits until it returns. Refused at once
    /// ([`Refused::Busy`]) while another call runs, including one whose caller stopped waiting; once accepted, never
    /// returns [`Refused::Late`].
    pub fn run_to_completion<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut S) -> R + Send + 'static,
    ) -> Result<R, Refused> {
        self.run_with(None, call)
    }

    fn run_with<R: Send + 'static>(
        &self,
        wait: Option<Duration>,
        call: impl FnOnce(&mut S) -> R + Send + 'static,
    ) -> Result<R, Refused> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(Refused::Busy);
        }
        let (answer, answered) = mpsc::sync_channel::<Result<R, Box<dyn Any + Send>>>(1);
        let busy = self.busy.clone();
        let job: Job<S> = Box::new(move |state| {
            let result = catch_unwind(AssertUnwindSafe(|| call(state)));
            // Free before answering, so the caller's next call is not refused.
            busy.store(false, Ordering::Release);
            let _ = answer.send(result);
        });
        if self.jobs.try_send(job).is_err() {
            self.busy.store(false, Ordering::Release);
            return Err(Refused::Gone);
        }
        match wait {
            Some(wait) => match answered.recv_timeout(wait) {
                Ok(Ok(answer)) => Ok(answer),
                Ok(Err(_)) => Err(Refused::Gone),
                Err(RecvTimeoutError::Timeout) => {
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    Err(Refused::Late)
                }
                Err(RecvTimeoutError::Disconnected) => Err(Refused::Gone),
            },
            None => match answered.recv() {
                Ok(Ok(answer)) => Ok(answer),
                Ok(Err(_)) | Err(_) => Err(Refused::Gone),
            },
        }
    }

    /// Calls refused or late since the start.
    pub fn not_answered(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// Whether a call is running now.
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_probe_answers_fresh_and_stands_behind_a_look_that_does_not_answer() {
        let hold = Arc::new(AtomicBool::new(false));
        let looks = Arc::new(AtomicUsize::new(0));
        let (h, n) = (hold.clone(), looks.clone());
        let probe = Probe::spawn("probe-test", Duration::from_secs(60), move || {
            while h.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(n.fetch_add(1, Ordering::Relaxed))
        })
        .unwrap();
        // The first look may have begun before the read, which then waits for the next.
        let first = probe.fresh(Duration::from_secs(5)).answer().unwrap();
        // A fresh read asks for a look that begins after it.
        let n = first + 1;
        assert_eq!(probe.fresh(Duration::from_secs(5)), Look::Answered(n));
        hold.store(true, Ordering::Relaxed);
        let started = Instant::now();
        assert_eq!(probe.fresh(Duration::from_millis(100)), Look::Answered(n));
        assert!(started.elapsed() < Duration::from_millis(500));
        // The stuck look is not waited for again.
        let started = Instant::now();
        assert_eq!(probe.fresh(Duration::from_millis(100)), Look::Answered(n));
        assert!(started.elapsed() < Duration::from_millis(50));
        let started = Instant::now();
        while probe.last() != Look::NotAnswering {
            assert!(started.elapsed() < NOT_ANSWERING_AFTER * 2);
            std::thread::sleep(Duration::from_millis(20));
        }
        hold.store(false, Ordering::Relaxed);
        let started = Instant::now();
        while probe.last() == Look::NotAnswering {
            assert!(started.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(probe.fresh(Duration::from_secs(5)), Look::Answered(n + 2));
        probe.stop();
    }

    #[test]
    fn a_probe_is_pending_until_its_first_answer() {
        let hold = Arc::new(AtomicBool::new(true));
        let h = hold.clone();
        let probe = Probe::spawn("probe-test", Duration::from_secs(60), move || {
            while h.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(())
        })
        .unwrap();
        assert_eq!(probe.fresh(Duration::from_millis(50)), Look::Pending);
        hold.store(false, Ordering::Relaxed);
        assert_eq!(probe.fresh(Duration::from_secs(5)), Look::Answered(()));
    }

    #[test]
    fn a_hand_bounds_its_calls_and_refuses_while_one_runs() {
        let hand = Hand::spawn("hand-test", 0u32).unwrap();
        assert_eq!(
            hand.run(Duration::from_secs(5), |n| {
                *n += 1;
                *n
            }),
            Ok(1)
        );
        let hold = Arc::new(AtomicBool::new(true));
        let h = hold.clone();
        let started = Instant::now();
        assert_eq!(
            hand.run(Duration::from_millis(100), move |n| {
                while h.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                *n += 1;
            }),
            Err(Refused::Late)
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(hand.busy());
        assert_eq!(hand.run(Duration::from_secs(5), |n| *n), Err(Refused::Busy));
        assert_eq!(hand.not_answered(), 2);
        hold.store(false, Ordering::Relaxed);
        let started = Instant::now();
        while hand.busy() {
            assert!(started.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(5));
        }
        // The late call finished on its own.
        assert_eq!(hand.run(Duration::from_secs(5), |n| *n), Ok(2));
        assert_eq!(
            hand.run(Duration::from_secs(5), |_| -> u32 {
                panic!("a call that panics")
            }),
            Err(Refused::Gone)
        );
        assert_eq!(hand.run(Duration::from_secs(5), |n| *n), Ok(2));
    }
}
