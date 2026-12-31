//! Settling an idempotency key once its work ends, the same way on every route that reserves one.
//!
//! A key is settled in one writer operation, tried again until the writer takes it: 200 ms after the first failure,
//! doubling to at most 2 s, with a log line the first time it has to wait and again every ten minutes while it does.
//! A writer busy past its wait, or a transaction that fails, so only delays the cleanup and never leaves the key
//! reserved.
//!
//! Work differs in whether it changed anything outside the database before its key is settled:
//!
//! - [`settle`] is for work that did not (a video plan preview, a retention preview): its answer is stored, or, with no
//!   answer or one the storage limits refuse, the key is released, so a retry runs the work again.
//! - [`keep`] is for an action that did (a notification test that was sent, an add that created cameras or sent a
//!   login): its outcome is stored, and its key is never released, because a retry would run the action again. An
//!   outcome refused for good leaves the key reserved, answering conflict.
//! - [`release`] is for work that stopped before it did anything.
//!
//! Each names the [`Reservation`] its work made, and acts only while that reservation stands: one that expired, and
//! perhaps was replaced by a new request's reservation of the same key, is left alone ([`Settled::Lost`]).
use super::*;
use sw_control::{Reservation, Settled};

/// The wait before the first retry of a settle; each later wait is twice the one before, up to [`LONGEST_PAUSE`].
const FIRST_PAUSE: Duration = Duration::from_millis(200);
/// The longest wait between two tries of a settle.
const LONGEST_PAUSE: Duration = Duration::from_secs(2);

/// Settle the key of work that changed nothing outside the database: store `answer` for replay, or release the key
/// when there is none or the storage limits refuse it ([`Settled::Refused`]). `what` names the work in the log.
pub(super) async fn settle<T: serde::Serialize + Send + Sync + 'static>(
    s: &Shared,
    what: &str,
    r: &Reservation,
    answer: Option<T>,
) -> Settled {
    settle_while(s, what, r, answer, || true).await
}

/// [`settle`], with `answer` stored only while `good` says it still is, asked inside each try's transaction once it
/// holds the write lock: once it no longer is (an answer that has expired while the writer was busy, or while the
/// transaction waited for the lock), the key is released instead, and any answer already stored for it dropped
/// ([`Settled::Released`]).
pub(super) async fn settle_while<T: serde::Serialize + Send + Sync + 'static>(
    s: &Shared,
    what: &str,
    r: &Reservation,
    answer: Option<T>,
    good: impl Fn() -> bool + Clone + Send + Sync + 'static,
) -> Settled {
    let (r, a) = (r.clone(), Arc::new(answer));
    // Test builds: each try waits right before its transaction opens while `fixture-transaction-hold-<what>` exists.
    #[cfg(any(test, feature = "test-fixtures"))]
    let before = hold_file(&s.data, "fixture-transaction-hold", what);
    until_taken(s, what, move |c| {
        #[cfg(any(test, feature = "test-fixtures"))]
        hold_blocking(&before);
        c.settle_receipt_while(&r, a.as_ref().as_ref(), &good)
    })
    .await
}

/// Release the key of work that stopped before it did anything, so a retry with it runs the work. `what` names the
/// work in the log.
pub(super) async fn release(s: &Shared, what: &str, r: &Reservation) {
    settle::<()>(s, what, r, None).await;
}

/// Keep the outcome of an action that already did something outside the database. Its key is never released: when
/// the outcome is refused for good (the storage limits), the key stays reserved, a retry with it answers conflict and
/// runs nothing, and the log says so. `what` names the action in the log.
pub(super) async fn keep<T: serde::Serialize + Send + Sync + 'static>(
    s: &Shared,
    what: &str,
    r: &Reservation,
    outcome: T,
) {
    let (r, o) = (r.clone(), Arc::new(outcome));
    if let Settled::Refused(e) = until_taken(s, what, move |c| c.keep_receipt(&r, o.as_ref())).await
    {
        eprintln!(
            "{what} could not keep its outcome ({e:?}); its key stays reserved and answers conflict"
        );
    }
}

/// Run `op` on the writer until it runs, waiting between tries as the module says.
async fn until_taken(
    s: &Shared,
    what: &str,
    op: impl Fn(&mut Control) -> Result<Settled> + Clone + Send + 'static,
) -> Settled {
    let mut pause = FIRST_PAUSE;
    let mut reports = Reports::new(std::time::Instant::now());
    // Test builds: each try waits first while `fixture-settle-hold-<what>` exists, a barrier of this operation's own.
    #[cfg(any(test, feature = "test-fixtures"))]
    let barrier = hold_file(&s.data, "fixture-settle-hold", what);
    loop {
        #[cfg(any(test, feature = "test-fixtures"))]
        hold(&barrier).await;
        let tried = if injected_failure(s) {
            Err(Error::Unavailable)
        } else {
            s.database(op.clone()).await
        };
        match tried {
            Ok(Settled::Lost) => {
                eprintln!(
                    "{what} no longer holds its key's reservation (it expired, and the key may have been reserved \
                     again), so this outcome is dropped and the key left alone"
                );
                return Settled::Lost;
            }
            Ok(settled) => return settled,
            Err(_) => match reports.due(std::time::Instant::now()) {
                Some(waited) if waited < REPORT_EVERY => {
                    eprintln!("{what} could not settle its key yet; trying again");
                }
                Some(waited) => eprintln!(
                    "{what} still could not settle its key after {} minutes; trying again",
                    waited.as_secs() / 60
                ),
                None => {}
            },
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// How often a settle that keeps waiting says so again, after its first line.
const REPORT_EVERY: Duration = Duration::from_secs(600);

/// When a waiting settle logs: at its first failed try, then again every [`REPORT_EVERY`] while it still waits, so a
/// writer that never recovers does not go quiet.
struct Reports {
    started: std::time::Instant,
    last: Option<std::time::Instant>,
}

impl Reports {
    fn new(started: std::time::Instant) -> Self {
        Self {
            started,
            last: None,
        }
    }
    /// Whether a try that failed at `now` is logged, with how long the settle has waited by then.
    fn due(&mut self, now: std::time::Instant) -> Option<Duration> {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < REPORT_EVERY)
        {
            return None;
        }
        self.last = Some(now);
        Some(now.saturating_duration_since(self.started))
    }
}

/// Test builds only: whether this try fails, as a transaction that fails would, while `fixture-settle-fail` in the
/// data directory holds the number of tries still to fail. Each failed try counts one down, and the last removes the
/// file, so a test knows every failure it asked for was met. The count is shared by every settle; its read and rewrite
/// are one step, so settles running at once never read it half written or count one try twice. A test that needs to
/// hold two operations separately uses their own barriers ([`hold_file`]). This exists only in builds with the test
/// fixtures (`sw-serve/test-fixtures`, which only the server's dev-dependencies enable) and sw-serve's own unit tests;
/// a shipped server is built without them and always uses the version below, which never fails a try.
#[cfg(any(test, feature = "test-fixtures"))]
fn injected_failure(s: &Shared) -> bool {
    static COUNT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = COUNT.lock().unwrap_or_else(|e| e.into_inner());
    let file = s.data.join("fixture-settle-fail");
    let Some(left) = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
    else {
        return false;
    };
    if left <= 1 {
        let _ = std::fs::remove_file(&file);
    } else {
        let _ = std::fs::write(&file, (left - 1).to_string());
    }
    left > 0
}

/// Test builds only: the file that holds work at a test point, `<name>-<what>` in the data directory, with every
/// character of `what` other than a letter or digit made `-` (`fixture-transaction-hold-a-video-plan-preview`). While
/// it exists the work waits there, with `<that file>.held` written so a test knows the point was reached. Like
/// [`injected_failure`], this exists only in builds with the test fixtures and sw-serve's own unit tests.
#[cfg(any(test, feature = "test-fixtures"))]
pub(super) fn hold_file(data: &std::path::Path, name: &str, what: &str) -> std::path::PathBuf {
    let what: String = what
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    data.join(format!("{name}-{what}"))
}

/// Test builds only: wait while `file` ([`hold_file`]) exists.
#[cfg(any(test, feature = "test-fixtures"))]
pub(super) async fn hold(file: &std::path::Path) {
    if file.exists() {
        let held = file.with_extension("held");
        let _ = std::fs::write(&held, []);
        while file.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = std::fs::remove_file(&held);
    }
}

/// Test builds only: [`hold`], in a writer operation, which runs on a blocking worker.
#[cfg(any(test, feature = "test-fixtures"))]
fn hold_blocking(file: &std::path::Path) {
    if file.exists() {
        let held = file.with_extension("held");
        let _ = std::fs::write(&held, []);
        while file.exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&held);
    }
}

/// Without the test fixtures (every shipped build) no try is made to fail, whatever is in the data directory.
#[cfg(not(any(test, feature = "test-fixtures")))]
fn injected_failure(_: &Shared) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settle logs its first failed try, then again every ten minutes while it still waits,
    /// saying how long it has waited. The clock is made up, so nothing waits.
    #[test]
    fn a_waiting_settle_logs_again_every_ten_minutes() {
        let start = std::time::Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut reports = Reports::new(start);
        assert_eq!(reports.due(at(0)), Some(Duration::ZERO));
        assert_eq!(reports.due(at(1)), None);
        assert_eq!(reports.due(at(599)), None);
        assert_eq!(reports.due(at(600)), Some(Duration::from_secs(600)));
        assert_eq!(reports.due(at(900)), None);
        assert_eq!(reports.due(at(1_201)), Some(Duration::from_secs(1_201)));
        assert_eq!(reports.due(at(1_500)), None);
    }
}
