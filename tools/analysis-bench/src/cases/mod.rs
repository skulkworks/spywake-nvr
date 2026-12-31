//! The case process: `analysis-bench case SPEC` sets one case up, says `ready`, measures it when told `go`, sends
//! its figures, and exits when told `release` (see `runner`).

#[cfg(target_os = "macos")]
mod decode;
#[cfg(target_os = "macos")]
pub mod detect;
#[cfg(target_os = "macos")]
pub mod images;
pub mod store;
pub mod streams;
#[cfg(test)]
mod turns;

use crate::report::{CaseKind, CaseSpec, Measured, Message};
use crate::system;
use anyhow::{Context, Result};
use std::io::{BufRead, Write};
use std::time::Instant;

/// Public images the throughput cases cycle through.
pub const IMAGES: usize = 100;

/// Sleeps until `at`, or returns at once if it has passed.
pub fn sleep_until(at: Instant) {
    let now = Instant::now();
    if at > now {
        std::thread::sleep(at - now);
    }
}

/// The start of a measured window: this process's CPU time and the unreadable-read count.
pub struct Window {
    at: Instant,
    cpu: f64,
    unreadable: u64,
}

impl Window {
    /// Opens the window now.
    pub fn start() -> Window {
        Window {
            at: Instant::now(),
            cpu: system::rusage().0,
            unreadable: unreadable_reads(),
        }
    }

    /// Opens the window at `at`, sleeping until then: a case spawns its threads first and opens the window when
    /// its first picture is due, so the threads' start-up is not measured. If `at` has passed, it opens now.
    pub fn open_at(at: Instant) -> Window {
        sleep_until(at);
        Window::start()
    }

    /// Closes it: seconds, process CPU over it, and peak memory so far.
    pub fn finish(&self) -> Measured {
        let measured_s = self.at.elapsed().as_secs_f64();
        let (cpu, peak) = system::rusage();
        Measured {
            measured_s,
            process_cpu_pct: if measured_s > 0.0 {
                100.0 * (cpu - self.cpu) / measured_s
            } else {
                0.0
            },
            process_peak_mib: peak / f64::from(1u32 << 20),
            unreadable_reads: Some(unreadable_reads().saturating_sub(self.unreadable)),
            ..Measured::default()
        }
    }
}

fn unreadable_reads() -> u64 {
    #[cfg(target_os = "macos")]
    return sw_vision::apple::unreadable_reads();
    #[cfg(not(target_os = "macos"))]
    0
}

/// A case set up and waiting.
enum Prepared {
    #[cfg(target_os = "macos")]
    Decode(decode::DecodeCase),
    #[cfg(target_os = "macos")]
    Throughput(detect::ThroughputCase),
    #[cfg(target_os = "macos")]
    Load(detect::LoadCase),
    Build {
        days: u32,
        packs: bool,
    },
    Queries {
        days: u32,
        _store: sw_analysis_store::AnalysisStore,
        reader: sw_analysis_store::StoreReader,
    },
    Retain {
        days: u32,
        store: sw_analysis_store::AnalysisStore,
    },
}

fn prepare(spec: &CaseSpec) -> Result<Prepared> {
    Ok(match &spec.kind {
        #[cfg(target_os = "macos")]
        CaseKind::Decode { streams, motion } => {
            Prepared::Decode(decode::DecodeCase::prepare(streams, *motion)?)
        }
        #[cfg(target_os = "macos")]
        CaseKind::Throughput {
            package,
            compute,
            in_flight,
        } => {
            let paths = images::list(&spec.root.join("fixtures/val2017"), IMAGES)?;
            let pictures = images::pictures(&paths)?;
            Prepared::Throughput(detect::ThroughputCase::prepare(
                package, compute, *in_flight, pictures,
            )?)
        }
        #[cfg(target_os = "macos")]
        CaseKind::Load {
            package,
            compute,
            rate,
            streams,
        } => {
            let paths = images::list(&spec.root.join("fixtures/val2017"), 1)?;
            let warm = images::pictures(&paths)?.remove(0);
            Prepared::Load(detect::LoadCase::prepare(
                package, compute, *rate, streams, &warm, 0,
            )?)
        }
        #[cfg(target_os = "macos")]
        CaseKind::Tiles {
            package,
            compute,
            tiles,
            per_camera,
            streams,
        } => {
            let paths = images::list(&spec.root.join("fixtures/val2017"), 1)?;
            let warm = images::pictures(&paths)?.remove(0);
            let cameras = u32::try_from(streams.len()).unwrap_or(u32::MAX);
            Prepared::Load(detect::LoadCase::prepare(
                package,
                compute,
                per_camera.saturating_mul(cameras),
                streams,
                &warm,
                *tiles,
            )?)
        }
        #[cfg(not(target_os = "macos"))]
        CaseKind::Decode { .. }
        | CaseKind::Throughput { .. }
        | CaseKind::Load { .. }
        | CaseKind::Tiles { .. } => {
            anyhow::bail!("decode and detector cases need macOS")
        }
        CaseKind::StoreBuild { days, packs } => Prepared::Build {
            days: *days,
            packs: *packs,
        },
        CaseKind::Queries { days } => {
            let (store, reader) = store::prepare_queries(&spec.scratch, *days)?;
            // One untimed call of each query before the window, so neither the timings nor the case's CPU include
            // reading the pages in.
            store::warm_queries(&reader, *days)?;
            Prepared::Queries {
                days: *days,
                _store: store,
                reader,
            }
        }
        CaseKind::Retain { days } => Prepared::Retain {
            days: *days,
            store: store::prepare_retention(&spec.scratch, *days)?,
        },
    })
}

fn measure(prepared: &mut Prepared, spec: &CaseSpec) -> Result<Measured> {
    let seconds = spec.seconds;
    match prepared {
        #[cfg(target_os = "macos")]
        Prepared::Decode(c) => c.run(seconds),
        #[cfg(target_os = "macos")]
        Prepared::Throughput(c) => c.run(seconds),
        #[cfg(target_os = "macos")]
        Prepared::Load(c) => c.run(seconds),
        Prepared::Build { days, packs } => {
            let window = Window::start();
            let built = store::build(&spec.scratch, *days, *packs)?;
            Ok(Measured {
                details: built.details,
                unreadable_reads: None,
                ..window.finish()
            })
        }
        Prepared::Queries { days, reader, .. } => {
            let window = Window::start();
            let details = store::time_queries(reader, *days, seconds)?;
            Ok(Measured {
                details,
                unreadable_reads: None,
                ..window.finish()
            })
        }
        Prepared::Retain { days, store } => {
            let window = Window::start();
            let details = store::time_retention(store, *days, seconds)?;
            Ok(Measured {
                details,
                unreadable_reads: None,
                ..window.finish()
            })
        }
    }
}

fn say(message: &Message) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, message)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

/// Waits for the line `word` on standard input; `false` at its end.
fn wait_for(word: &str) -> bool {
    let stdin = std::io::stdin();
    let mut line = String::new();
    loop {
        line.clear();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => return false,
            Ok(_) if line.trim() == word => return true,
            Ok(_) => {}
        }
    }
}

/// Runs the case process; the exit status.
pub fn main(spec_json: &str) -> i32 {
    let outcome = (|| -> Result<Option<Prepared>> {
        let spec: CaseSpec = serde_json::from_str(spec_json).context("bad case spec")?;
        let mut prepared = prepare(&spec)?;
        say(&Message::Ready)?;
        if !wait_for("go") {
            return Ok(None);
        }
        let measured = measure(&mut prepared, &spec)?;
        say(&Message::Done(Box::new(measured)))?;
        Ok(Some(prepared))
    })();
    match outcome {
        Ok(prepared) => {
            wait_for("release");
            drop(prepared);
            0
        }
        Err(e) => {
            let _ = say(&Message::Error(format!("{e:#}")));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_opened_ahead_starts_when_due_not_when_made() {
        let at = Instant::now() + std::time::Duration::from_millis(40);
        let window = Window::open_at(at);
        assert!(Instant::now() >= at);
        let m = window.finish();
        // The 40 ms wait before `at` is not in the window.
        assert!(m.measured_s < 0.035, "{}", m.measured_s);
    }
}
