//! Footage reads (archive lanes and export) run on their own small, fixed set of threads with a bounded queue,
//! apart from the blocking pool that serves the control database. When every thread is busy or stuck on a drive
//! that stopped answering and the queue is full, new footage work is refused with `unavailable` at once.
use std::{
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::Duration,
};
use sw_control::{Error, Result};

/// Threads reading footage.
pub(crate) const THREADS: usize = 4;
/// Footage jobs that may wait for a thread.
pub(crate) const QUEUE: usize = 32;

type Job = Box<dyn FnOnce() + Send>;

/// Handle to the footage threads. Cloning shares them.
#[derive(Clone)]
pub(crate) struct Footage {
    queue: SyncSender<Job>,
    #[cfg(feature = "test-fixtures")]
    stall: Option<std::path::PathBuf>,
    #[cfg(feature = "test-fixtures")]
    hold: Option<std::path::PathBuf>,
    #[cfg(feature = "test-fixtures")]
    delivery: Option<std::path::PathBuf>,
    #[cfg(feature = "test-fixtures")]
    recheck: Option<std::path::PathBuf>,
    #[cfg(feature = "test-fixtures")]
    after: Option<std::path::PathBuf>,
}

impl Footage {
    pub(crate) fn new(threads: usize, queue: usize) -> std::io::Result<Self> {
        Self::named(threads, queue, "sw-footage")
    }
    /// The same, with threads named `name-0`, `name-1` and so on.
    pub(crate) fn named(threads: usize, queue: usize, name: &str) -> std::io::Result<Self> {
        let (tx, rx) = sync_channel::<Job>(queue);
        let rx = Arc::new(Mutex::new(rx));
        for n in 0..threads {
            let rx = rx.clone();
            std::thread::Builder::new()
                .name(format!("{name}-{n}"))
                .spawn(move || worker(&rx))?;
        }
        Ok(Self {
            queue: tx,
            #[cfg(feature = "test-fixtures")]
            stall: None,
            #[cfg(feature = "test-fixtures")]
            hold: None,
            #[cfg(feature = "test-fixtures")]
            delivery: None,
            #[cfg(feature = "test-fixtures")]
            recheck: None,
            #[cfg(feature = "test-fixtures")]
            after: None,
        })
    }
    /// Test builds hold every footage job while `fixture-footage-stall` exists in the data directory, as a drive that stops answering would.
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn stalling_on(mut self, data: &std::path::Path) -> Self {
        self.stall = Some(data.join("fixture-footage-stall"));
        self.hold = Some(data.join("fixture-export-hold"));
        self.delivery = Some(data.join("fixture-media-hold"));
        self.recheck = Some(data.join("fixture-recheck-fail"));
        self.after = Some(data.join("fixture-media-after-hold"));
        self
    }
    /// Test builds hold an export's prepared fragment, before it is handed to the connection, while
    /// `fixture-export-hold` exists in the data directory, and write `fixture-export-held` once one is held, so a test
    /// knows the hold was reached. Nothing in other builds.
    pub(crate) async fn hold_prepared(&self) {
        #[cfg(feature = "test-fixtures")]
        if let Some(hold) = self.hold.as_ref().filter(|p| p.exists()) {
            let _ = std::fs::write(hold.with_file_name("fixture-export-held"), b"");
            while hold.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    /// Test builds hold an archive lane's delivery between two records of one batch while `fixture-media-hold`
    /// exists in the data directory, and write `fixture-media-held` once one is held. Nothing in other builds.
    pub(crate) async fn hold_delivery(&self) {
        #[cfg(feature = "test-fixtures")]
        if let Some(hold) = self.delivery.as_ref().filter(|p| p.exists()) {
            let _ = std::fs::write(hold.with_file_name("fixture-media-held"), b"");
            while hold.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    /// Test builds hold an archive lane's delivery after the last record of a batch, before the lane's turn ends, while
    /// `fixture-media-after-hold` exists in the data directory and names that lane, and write
    /// `fixture-media-after-held` once one is held. Nothing in other builds.
    pub(crate) async fn hold_after_delivery(&self, _lane: u16) {
        #[cfg(feature = "test-fixtures")]
        if let Some(hold) = self.after.as_ref().filter(|p| {
            std::fs::read_to_string(p).is_ok_and(|named| named.trim() == _lane.to_string())
        }) {
            let _ = std::fs::write(hold.with_file_name("fixture-media-after-held"), b"");
            while hold.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    /// Test builds fail a media socket's next authorization recheck as a busy database would, once, when
    /// `fixture-recheck-fail` exists in the data directory: the file is removed and `fixture-recheck-failed` written.
    /// Always `false` in other builds.
    pub(crate) fn fail_recheck(&self) -> bool {
        #[cfg(feature = "test-fixtures")]
        if let Some(fail) = self.recheck.as_ref()
            && std::fs::remove_file(fail).is_ok()
        {
            let _ = std::fs::write(fail.with_file_name("fixture-recheck-failed"), b"");
            return true;
        }
        false
    }
    /// Run `work` on a footage thread and wait at most `wait` for it. A full queue, a failure other than a contract
    /// rule, a panic or the time limit is `unavailable`; a thread stuck past the limit stays bounded by [`THREADS`].
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        wait: Duration,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        #[cfg(feature = "test-fixtures")]
        let stall = self.stall.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move || {
            // A held job writes `fixture-footage-stalled`, so a test knows the hold was reached.
            #[cfg(feature = "test-fixtures")]
            if let Some(stall) = stall.as_ref().filter(|p| p.exists()) {
                let _ = std::fs::write(stall.with_file_name("fixture-footage-stalled"), b"");
                while stall.exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            let _ = tx.send(work());
        });
        match self.queue.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                eprintln!("footage threads busy: footage read refused");
                return Err(Error::Rule("unavailable"));
            }
            Err(TrySendError::Disconnected(_)) => return Err(Error::Rule("unavailable")),
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(Error::Rule(code)))) => Err(Error::Rule(code)),
            Ok(Ok(Err(e))) => {
                eprintln!("footage read failed: {e}");
                Err(Error::Rule("unavailable"))
            }
            Ok(Err(_)) => {
                eprintln!("footage read failed: the read panicked");
                Err(Error::Rule("unavailable"))
            }
            Err(_) => {
                eprintln!("footage read exceeded {} s", wait.as_secs());
                Err(Error::Rule("unavailable"))
            }
        }
    }
}

impl Footage {
    /// Queue `work` on a thread and return at once with the receiver its result will arrive on, so the caller polls
    /// for it instead of waiting. A full queue is `unavailable`, at once. Work whose receiver was dropped before a
    /// thread took it up is skipped. A thread stuck in `work` stays bounded by the pool's size, as with
    /// [`Footage::run`]; the caller decides how long it waits.
    pub(crate) fn submit<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<tokio::sync::oneshot::Receiver<T>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move || {
            if !tx.is_closed() {
                let _ = tx.send(work());
            }
        });
        match self.queue.try_send(job) {
            Ok(()) => Ok(rx),
            Err(_) => Err(Error::Rule("unavailable")),
        }
    }
}

fn worker(rx: &Mutex<Receiver<Job>>) {
    loop {
        let job = match rx.lock() {
            Ok(rx) => rx.recv(),
            Err(_) => return,
        };
        let Ok(job) = job else { return };
        // A panicking read loses only its own job; the thread keeps serving.
        let _ = std::panic::catch_unwind(AssertUnwindSafe(job));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stuck_footage_threads_refuse_new_reads_at_once_and_leave_other_blocking_work_alone() {
        let footage = Footage::new(2, 2).unwrap();
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut stuck = vec![];
        // Two threads stuck in a read and two jobs waiting behind them.
        for n in 0..4 {
            if n == 2 {
                // Let both threads pick up their job before the queue fills.
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let footage = footage.clone();
            let release = release.clone();
            stuck.push(tokio::spawn(async move {
                footage
                    .run(Duration::from_secs(30), move || {
                        while !release.load(std::sync::atomic::Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Ok(())
                    })
                    .await
            }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        let refused = footage.run(Duration::from_secs(30), || Ok(())).await;
        assert!(
            matches!(refused, Err(Error::Rule("unavailable"))),
            "{:?}",
            refused.is_ok()
        );
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "{:?}",
            started.elapsed()
        );
        // The control database's blocking pool is untouched.
        assert_eq!(tokio::task::spawn_blocking(|| 7).await.unwrap(), 7);
        // A read past its limit is unavailable, and a panic does not take the thread with it.
        let slow = Footage::new(1, 1).unwrap();
        let late = slow
            .run(Duration::from_millis(50), || {
                std::thread::sleep(Duration::from_millis(200));
                Ok(())
            })
            .await;
        assert!(matches!(late, Err(Error::Rule("unavailable"))));
        let panicked = slow
            .run(Duration::from_secs(5), || -> Result<()> {
                panic!("fixture")
            })
            .await;
        assert!(matches!(panicked, Err(Error::Rule("unavailable"))));
        assert_eq!(slow.run(Duration::from_secs(5), || Ok(3)).await.unwrap(), 3);
        release.store(true, std::sync::atomic::Ordering::Relaxed);
        for job in stuck {
            job.await.unwrap().unwrap();
        }
    }
}

/// Memory all bound recorded ranges in the installation may hold together.
pub(crate) const BINDING_BUDGET: usize = 256 * 1024 * 1024;

/// Estimated memory one recorded binding holds: a fixed part for its index connection, and the metadata of each
/// segment the interval can contain at the configured segment length. A 7-day binding over 10,080 one-minute segments
/// measured 2,077,010 bytes (about 206 bytes a segment); the estimate rounds both parts up.
pub(crate) fn binding_cost(duration_us: u64, segment_us: u64) -> usize {
    let segments = duration_us / segment_us.max(1_000_000) + 1;
    usize::try_from(64 * 1024 + 256 * segments).unwrap_or(usize::MAX)
}

/// Installation-wide account of the memory charged for bound recorded ranges.
#[derive(Clone, Default)]
pub(crate) struct BindingBudget(Arc<std::sync::atomic::AtomicUsize>);
/// Memory charged for one binding, returned when it is dropped.
pub(crate) struct Charge {
    budget: BindingBudget,
    pub(crate) bytes: usize,
}
impl BindingBudget {
    /// Charge `bytes`, or refuse with `rate_limited` when the installation's bindings would exceed [`BINDING_BUDGET`].
    pub(crate) fn charge(&self, bytes: usize) -> Result<Charge> {
        use std::sync::atomic::Ordering;
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                held.checked_add(bytes).filter(|n| *n <= BINDING_BUDGET)
            })
            .map_err(|_| Error::Rule("rate_limited"))?;
        Ok(Charge {
            budget: self.clone(),
            bytes,
        })
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.budget
            .0
            .fetch_sub(self.bytes, std::sync::atomic::Ordering::AcqRel);
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;
    #[test]
    fn a_week_at_one_minute_segments_is_charged_above_its_measured_size() {
        let week = binding_cost(604_800_000_000, 60_000_000);
        assert!(week > 2_077_010 && week < 3_000_000, "{week}");
        let budget = BindingBudget::default();
        let held: Vec<_> = (0..BINDING_BUDGET / week)
            .map(|_| budget.charge(week).unwrap())
            .collect();
        assert!(matches!(
            budget.charge(week),
            Err(Error::Rule("rate_limited"))
        ));
        drop(held);
        assert!(budget.charge(week).is_ok());
    }
}
