//! A place's thread. One for online storage works as `online.rs` says. The others: it has a helper process do the turns and reads the events for it. Only the helper touches the place's
//! disk, so a disk that doesn't answer holds that process and nothing else. Both work below everything else on the computer.
use super::{
    Reader, disks,
    helper::{Helper, Left},
    lock, online,
    source::Home,
};
use anyhow::{Context, Result};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use sw_api::Id;
use sw_backup::{
    Fault, Turn,
    helper::{Done, Order, turn},
    place::{Rules, pause},
};

/// How long the thread rests when there is nothing to do, unless it is woken.
const REST: Duration = Duration::from_secs(10);
/// A disk that isn't connected is looked for this often: that asks nothing of it.
const LOOK: Duration = Duration::from_secs(10);
/// A step that takes longer than this is a disk that doesn't answer. Flushing a long video to a slow network drive takes a
/// while too.
const SILENT: Duration = Duration::from_secs(120);

/// How long a step may still take once the thread is to end.
const LAST_MOMENT: Duration = Duration::from_secs(3);

/// A place's thread, told to end when this is dropped.
pub struct Worker {
    watched: Arc<Watched>,
}

/// What a helper is started with.
pub struct Arguments {
    pub queue: PathBuf,
    pub id: Id,
    pub server: Id,
    pub left: Arc<Left>,
}

/// What a place's thread shares with the one that keeps the queue.
pub struct Watched {
    orders: Mutex<Orders>,
    wake: Condvar,
    seen: Mutex<Seen>,
    ended: AtomicBool,
    started: Instant,
    /// When the last step was done, in milliseconds since `started`; 0 while it rests.
    beat: AtomicU64,
}

/// What a place's thread is to do.
#[derive(Clone)]
pub enum Goal {
    /// Copy to a folder.
    Folder(Rules),
    /// Send to online storage.
    Online(Box<online::Goal>),
}

impl Goal {
    /// Whether the place is worth another try at once after this change.
    fn moved(&self, to: &Goal) -> bool {
        match (self, to) {
            (Goal::Folder(a), Goal::Folder(b)) => {
                let owners = |r: &Rules| (r.directory.clone(), r.keep_days, r.copying);
                owners(a) != owners(b)
            }
            (Goal::Online(a), Goal::Online(b)) => a.moved(b),
            _ => true,
        }
    }
}

struct Orders {
    goal: Goal,
    home: Arc<Home>,
    disks: Vec<disks::Kept>,
    /// Something was queued or changed.
    look: bool,
    /// Try again now whatever went wrong.
    again: bool,
}

/// How the place did at its last turn.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    /// A turn has finished: before that nothing is known.
    pub checked: bool,
    /// The code of what stops it.
    pub error: Option<&'static str>,
    /// Online storage: its own word for refusing.
    pub detail: Option<String>,
    /// Since when, and when it tries again.
    pub since_us: Option<i64>,
    pub next_us: Option<i64>,
    /// The disk's free bytes.
    pub free: Option<u64>,
}

impl Watched {
    fn new(goal: Goal, home: Arc<Home>, disks: Vec<disks::Kept>) -> Watched {
        Watched {
            orders: Mutex::new(Orders {
                goal,
                home,
                disks,
                look: false,
                again: false,
            }),
            wake: Condvar::new(),
            seen: Mutex::default(),
            ended: AtomicBool::new(false),
            started: Instant::now(),
            beat: AtomicU64::new(0),
        }
    }

    /// One nobody else looks at.
    #[cfg(test)]
    pub fn alone(goal: Goal, home: Arc<Home>) -> Watched {
        Watched::new(goal, home, vec![])
    }

    /// Whether to stop between two steps.
    pub fn stopped(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// A step is done.
    pub fn beat(&self) {
        let ms = self.started.elapsed().as_millis().max(1);
        self.beat
            .store(u64::try_from(ms).unwrap_or(u64::MAX), Ordering::Release);
    }

    /// How long the disk hasn't answered, once that is too long.
    pub fn silent(&self) -> Option<Duration> {
        let held = self.held();
        (held > SILENT).then_some(held)
    }

    /// How long ago the last step was, in a turn.
    fn held(&self) -> Duration {
        match self.beat.load(Ordering::Acquire) {
            0 => Duration::ZERO,
            beat => self
                .started
                .elapsed()
                .saturating_sub(Duration::from_millis(beat)),
        }
    }

    /// Whether to go on waiting for the helper. One held by a disk that doesn't answer is given up when somebody asks for
    /// another try or changes the place; until then another would only be held as well.
    pub fn go_on(&self) -> bool {
        if self.stopped() {
            // A moment to take away what is half made.
            return self.held() < LAST_MOMENT;
        }
        !(self.silent().is_some() && lock(&self.orders).again)
    }

    /// What there is to do now, as read by the place's thread, and whether another try was asked for since the last time.
    pub fn take(&self) -> (Goal, Arc<Home>, Vec<disks::Kept>, bool) {
        let mut orders = lock(&self.orders);
        let again = std::mem::take(&mut orders.again);
        orders.look = false;
        let o = &*orders;
        (o.goal.clone(), o.home.clone(), o.disks.clone(), again)
    }

    /// Rests, unless something was queued or changed, the place is to be tried again, or the thread is to end. While it is
    /// `failing` new events don't wake it: only its own time, or somebody asking, does.
    pub fn rest(&self, rest: Duration, failing: bool) {
        self.beat.store(0, Ordering::Release);
        let orders = lock(&self.orders);
        let asleep = |o: &mut Orders| !self.stopped() && !o.again && (failing || !o.look);
        drop(self.wake.wait_timeout_while(orders, rest, asleep));
    }

    /// How the place does.
    pub fn say(&self, change: impl FnOnce(&mut Seen)) {
        change(&mut lock(&self.seen));
    }

    fn change(&self, change: impl FnOnce(&mut Orders)) {
        change(&mut lock(&self.orders));
        self.wake.notify_all();
    }
}

impl Worker {
    pub fn start(
        place: Arguments,
        goal: Goal,
        home: Arc<Home>,
        disks: Vec<disks::Kept>,
        recorder: sw_serve::Recorder,
    ) -> Result<Worker> {
        let watched = Arc::new(Watched::new(goal.clone(), home, disks));
        let own = watched.clone();
        std::thread::Builder::new()
            .name("backup-place".into())
            .spawn(move || {
                give_way();
                match goal {
                    Goal::Folder(_) => work(&own, &place, &recorder),
                    Goal::Online(_) => online::work(&own, &place, &recorder),
                }
            })
            .context("starting a backup place's thread")?;
        Ok(Worker { watched })
    }

    /// The place's settings, and what it needs of the rest.
    pub fn set(&self, goal: Goal, home: Arc<Home>, disks: Vec<disks::Kept>) {
        self.watched.change(|o| {
            o.again |= o.goal.moved(&goal);
            (o.goal, o.home, o.disks) = (goal, home, disks);
            o.look = true;
        });
    }

    /// Something was queued.
    pub fn wake(&self) {
        self.watched.change(|o| o.look = true);
    }

    /// Tries again now.
    pub fn try_again(&self) {
        self.watched.change(|o| o.again = true);
    }

    pub fn seen(&self) -> Seen {
        let mut seen = lock(&self.watched.seen).clone();
        if let Some(held) = self.watched.silent() {
            let now = sw_ingest::wall_clock_us();
            seen.error = Some("not_answering");
            seen.since_us
                .get_or_insert(now - i64::try_from(held.as_micros()).unwrap_or(0));
            seen.next_us = None;
        }
        seen
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.watched.ended.store(true, Ordering::Release);
        self.watched.wake.notify_all();
    }
}

fn work(watched: &Watched, place: &Arguments, recorder: &sw_serve::Recorder) {
    let mut helper = None;
    let mut tries = 0;
    let mut logged = String::new();
    while !watched.stopped() {
        let (Goal::Folder(rules), home, disks, _) = watched.take() else {
            return;
        };
        watched.beat();
        let mut reader = Reader {
            home: &home,
            recorder,
            watched,
        };
        let order = Order {
            rules,
            kept: disks.into_iter().map(|k| k.path).collect(),
            now_us: sw_ingest::wall_clock_us(),
            up: watched.started.elapsed(),
        };
        let Done { result: turn, free } =
            match have_turn(&mut helper, watched, place, order, &mut reader) {
                Ok(done) => done,
                Err(error) => {
                    // It was given up, or it ended by itself; the next turn starts another once it is gone.
                    helper = None;
                    Done {
                        result: Err(match error.kind() {
                            io::ErrorKind::TimedOut => Fault::NotAnswering,
                            _ => Fault::Disk(error),
                        }),
                        free: None,
                    }
                }
            };
        let held = watched.silent().unwrap_or_default();
        watched.beat.store(0, Ordering::Release);
        let mut say = |text: String| {
            if text != logged {
                eprintln!("backup place {}: {text}", place.id.as_str());
                logged = text;
            }
        };
        let rest = match turn {
            Ok(_) | Err(Fault::Home(_)) => {
                tries = 0;
                *lock(&watched.seen) = Seen {
                    checked: true,
                    free,
                    ..Default::default()
                };
                match turn {
                    Ok(Turn::Idle) => {
                        say("up to date".into());
                        REST
                    }
                    Err(fault) => {
                        say(fault.to_string());
                        Duration::ZERO
                    }
                    Ok(Turn::Worked) => Duration::ZERO,
                }
            }
            Err(Fault::Stopped) => Duration::ZERO,
            Err(fault) => {
                tries += 1;
                let rest = match fault {
                    Fault::NotConnected | Fault::NotAnswering => LOOK,
                    _ => pause(tries),
                };
                say(fault.to_string());
                if let Some(code) = fault.code() {
                    let now = sw_ingest::wall_clock_us();
                    let mut seen = lock(&watched.seen);
                    seen.checked = true;
                    seen.error = Some(code);
                    seen.since_us
                        .get_or_insert(now - i64::try_from(held.as_micros()).unwrap_or(0));
                    seen.next_us = Some(now + i64::try_from(rest.as_micros()).unwrap_or(0));
                    seen.free = free;
                }
                rest
            }
        };
        watched.rest(rest, tries > 0);
    }
}

/// A turn, with the helper there is or a new one.
fn have_turn<'w>(
    helper: &mut Option<Helper<Box<dyn Fn() -> bool + 'w>>>,
    watched: &'w Watched,
    place: &Arguments,
    order: Order,
    reader: &mut Reader<'_>,
) -> io::Result<Done> {
    let helper = match helper {
        Some(helper) => helper,
        None => {
            let queue = place.queue.to_str().ok_or(io::ErrorKind::InvalidInput)?;
            let arguments = [queue, place.id.as_str(), place.server.as_str()];
            let go_on: Box<dyn Fn() -> bool + 'w> = Box::new(|| watched.go_on());
            let started = Helper::start(&place.left, place.id.as_str(), &arguments, go_on);
            helper.insert(started.map_err(|e| match e.downcast::<io::Error>() {
                Ok(e) => e,
                Err(e) => io::Error::other(e),
            })?)
        }
    };
    turn(helper, order, reader, &|| watched.beat())
}

/// Puts the calling thread below everything else, its disk reads and writes too.
pub fn give_way() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread's own service class.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: plain numbers; 0 means the calling thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}
