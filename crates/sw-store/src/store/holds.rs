//! Test builds only: what the clean-up measurement needs from inside a real clean-up pass (`Access::reserve`), so the
//! measurement times the pass the server runs and not a copy of it. None of this is in a release build.
//!
//! - every hold of the archive's lock by [`super::Access::with`], tagged by the step that took it;
//! - a simulated drive (free and total bytes) that gains what each deleted segment held, so drive pressure runs through
//!   its real checks and reclaim backoff although no file is on disk;
//! - a switch to the statements the clean-up used before they were made faster, to measure them on the same input.
use std::cell::{Cell, RefCell};
use std::time::Duration;

thread_local! {
    static TAG: Cell<&'static str> = const { Cell::new("other") };
    static LOG: RefCell<Option<Vec<(&'static str, f64)>>> = const { RefCell::new(None) };
    static SPACE: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    static BEFORE: Cell<bool> = const { Cell::new(false) };
}

/// Names the next hold: `reserve` calls this just before each step that takes the lock.
pub(crate) fn tag(step: &'static str) {
    TAG.with(|t| t.set(step));
}

/// Called by `Access::with` with the time the lock was held; kept while a log is running on this thread.
pub(super) fn record(held: Duration) {
    let step = TAG.with(|t| t.replace("other"));
    LOG.with(|log| {
        if let Some(log) = log.borrow_mut().as_mut() {
            log.push((step, held.as_secs_f64() * 1e3));
        }
    });
}

/// Starts keeping the holds of this thread.
pub(crate) fn start() {
    LOG.with(|log| *log.borrow_mut() = Some(vec![]));
}

/// The holds kept since [`start`] or the last call, as (step, milliseconds), and keeps going.
pub(crate) fn take() -> Vec<(&'static str, f64)> {
    LOG.with(|log| {
        log.borrow_mut()
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    })
}

/// Replaces the drive's answer to "how much is free, how big is it" on this thread (`None` for the real one).
pub(crate) fn set_space(space: Option<(u64, u64)>) {
    SPACE.with(|s| s.set(space));
}

pub(crate) fn space() -> Option<(u64, u64)> {
    SPACE.with(Cell::get)
}

/// A deleted segment's bytes are free on the simulated drive.
pub(crate) fn released(bytes: u64) {
    SPACE.with(|s| {
        if let Some((free, total)) = s.get() {
            s.set(Some((free.saturating_add(bytes).min(total), total)));
        }
    });
}

/// Runs the clean-up's choice with the statements it had before they were made faster (`true`) or the ones it has
/// (`false`).
pub(crate) fn set_before(before: bool) {
    BEFORE.with(|b| b.set(before));
}

pub(crate) fn before() -> bool {
    BEFORE.with(Cell::get)
}
