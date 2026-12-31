//! What the whole machine is doing while something runs, read with `macmon`, which needs no `sudo`.

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// `macmon`'s name for each reading, and its unit. Shares are 0 to 1: `cpu_active_ratio` of all cores,
/// `gpu_active_ratio` of the time, and `gpu_scaled_ratio` the same less what a lowered clock leaves unused.
const READINGS: [(&str, &str); 7] = [
    ("cpu_power", "watts"),
    ("gpu_power", "watts"),
    ("ane_power", "watts"),
    ("sys_power", "watts"),
    ("cpu_active_ratio", "share"),
    ("gpu_active_ratio", "share"),
    ("gpu_scaled_ratio", "share"),
];
/// A pause for the machine to settle after a load and warm-up, before its idle load is read.
pub const SETTLE: Duration = Duration::from_secs(1);
const CPU: usize = 0;
const GPU: usize = 1;
const ANE: usize = 2;

/// The mean of each reading; not a number where this machine does not give it.
pub type Mean = [f64; READINGS.len()];

/// The machine while it ran something, and idle just before.
pub struct Pair {
    pub busy: Mean,
    pub idle: Mean,
}

/// Runs `work` while `macmon` reads the machine.
pub fn during<T>(macmon: &Path, work: impl FnOnce() -> T) -> Result<(T, Mean)> {
    let mut child = Command::new(macmon)
        .args(["pipe", "--interval", "250"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("cannot start macmon")?;
    let stdout = child.stdout.take().context("macmon has no output")?;
    let reader = thread::spawn(move || -> Vec<Mean> {
        BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .map(|v| READINGS.map(|(name, _)| v[name].as_f64().unwrap_or(f64::NAN)))
            .collect()
    });
    let done = work();
    let _ = child.kill();
    let _ = child.wait();
    let readings = reader
        .join()
        .map_err(|_| anyhow!("the reader of macmon panicked"))?;
    ensure!(!readings.is_empty(), "macmon gave no readings");
    let mean =
        std::array::from_fn(|i| readings.iter().map(|m| m[i]).sum::<f64>() / readings.len() as f64);
    Ok((done, mean))
}

/// Reads the idle machine for `idle`, then runs `work` with it watched; `None` for the readings without `macmon`.
pub fn beside_idle<T>(
    macmon: Option<&Path>,
    idle: Duration,
    work: impl FnOnce() -> Result<T>,
) -> Result<(T, Option<Pair>)> {
    let Some(macmon) = macmon else {
        return Ok((work()?, None));
    };
    let ((), idle) = during(macmon, || thread::sleep(idle))?;
    let (done, busy) = during(macmon, work)?;
    Ok((done?, Some(Pair { busy, idle })))
}

/// Each reading running and idle, what was added, and that by round, so its noise can be seen; and the energy added a
/// run. `None` without readings.
pub fn summary(rounds: &[Pair], runs_per_s: f64) -> Option<Value> {
    if rounds.is_empty() {
        return None;
    }
    let mean =
        |pick: &dyn Fn(&Pair) -> f64| rounds.iter().map(pick).sum::<f64>() / rounds.len() as f64;
    let added = |i: usize| mean(&|p| p.busy[i] - p.idle[i]);
    let mut out = Map::new();
    for (i, (name, unit)) in READINGS.iter().enumerate() {
        let by_round: Vec<f64> = rounds.iter().map(|p| p.busy[i] - p.idle[i]).collect();
        out.insert(
            (*name).to_string(),
            json!({"unit": unit, "running": mean(&|p| p.busy[i]), "idle": mean(&|p| p.idle[i]),
                "added": added(i), "added_by_round": by_round}),
        );
    }
    let per_run = |watts: f64| json!(1000.0 * watts / runs_per_s);
    // The CPU's share is partly whatever else the machine is doing, so it is kept apart.
    out.insert("cpu_added_mj_per_run".into(), per_run(added(CPU)));
    out.insert(
        "gpu_and_ane_added_mj_per_run".into(),
        per_run(added(GPU) + added(ANE)),
    );
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_gives_what_was_added_over_idle_and_its_energy() {
        let pair = |cpu: f64, gpu: f64| {
            let mut busy = [f64::NAN; READINGS.len()];
            let mut idle = busy;
            (busy[CPU], busy[GPU], busy[ANE]) = (cpu, gpu, 1.0);
            (idle[CPU], idle[GPU], idle[ANE]) = (1.0, 0.0, 0.0);
            Pair { busy, idle }
        };
        let s = summary(&[pair(2.0, 4.0), pair(4.0, 6.0)], 10.0).unwrap();
        assert_eq!(s["cpu_power"]["added"], 2.0);
        assert_eq!(s["gpu_power"]["added_by_round"], json!([4.0, 6.0]));
        assert_eq!(
            (
                &s["cpu_added_mj_per_run"],
                &s["gpu_and_ane_added_mj_per_run"]
            ),
            (&json!(200.0), &json!(600.0))
        );
        // A reading this machine does not give is null, not a figure.
        assert!(s["sys_power"]["added"].is_null());
        assert!(summary(&[], 10.0).is_none());
    }
}
