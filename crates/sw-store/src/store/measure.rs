//! Measures the clean-up's live selection on a large synthetic index. Nothing here runs in the normal test pass.
//!
//! ```text
//! SW_CLEANUP_CAMERAS=9,18 SW_CLEANUP_REPS=3 nice -n 15 cargo test --offline --locked --release -j 4 -p sw-store \
//!     store::measure::measure_the_live_selection -- --ignored --nocapture
//! ```
//!
//! It builds an index in a temporary directory (`SW_CLEANUP_DIR` to keep it between runs, which must then be empty or
//! hold the fixtures an earlier run made): `cameras` cameras, main and sub each, 60 days of one 60-second segment after
//! another, a main segment of 2.5 MB and a sub one of 250 kB (the sizes the retention estimate's example uses: 9
//! cameras are about 2.1 TB). A hundredth of the main segments is incident footage. Only the oldest segments get
//! frame rows (900 for each, a main stream at 15 frames a second), the ones the measurement deletes, since the cascade
//! of a delete belongs in the lock's hold and 60 days of frames would be over a billion rows.
//!
//! Each scenario then runs on its own copy of the index, with and without `ANALYZE` (the server never runs it), and
//! prints one `CLEANUP {json}` line: real `Access::reserve` calls, as the maintenance tick makes them, with every
//! hold of the archive's lock timed inside them by the test-only hooks in `holds.rs`, by the step that took it (the
//! choice, the mark, the delete and the others). A second thread asks for the same lock all the time and records how
//! long it waited, the delay a recording write would see. It sleeps between asks and adds no load of its own.
//! Every scenario runs twice on the same input: with the statements the clean-up had before they were made faster and
//! with the ones it has.
//!
//! A scenario stops after `SW_CLEANUP_BUDGET` seconds (30 by default) when it is slow, having deleted fewer than a day;
//! a day's total for it is then projected from what it did: the mean per segment times 1,440.
//!
//! `collect_the_statement_work` is the second ignored test: no timing and no deletes, it runs one choice of each path by
//! the live code on the same fixtures and prints, for each statement the path runs, how many times it ran, its VM steps
//! and its plan for the live bindings. The harness's own looks at the archive
//! between `reserve` calls are logged as holds of their own (step `harness`).
use super::select::{
    BEFORE_STREAM_SQL, GLOBAL_SQL, LIMITS_SQL, REMOVING_ROWS_SQL, REMOVING_STREAMS_SQL, STREAM_SQL,
};
use super::*;
use crate::{Config, initialize};
use rusqlite::StatementStatus;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

/// The time the fixture in use ends at (microseconds): the clock when it was built, kept in its `now` file, because a
/// real pass compares the segments with the clock. Only the differences matter to everything else.
static FIXTURE_NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
fn now() -> i64 {
    FIXTURE_NOW.load(SeqCst)
}
fn clock_us() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp() * 1_000_000
}
const SEGMENT_US: i64 = 60_000_000;
/// A day of one stream's segments.
const DAY_SEGMENTS: usize = 1440;
const DAY_US: i64 = 86_400_000_000;
const MAIN_BYTES: i64 = 2_500_000;
const SUB_BYTES: i64 = 250_000;
const FRAMES: i64 = 900;
/// The clean-up's selection statements are the live ones ([`super::select`]). The removing check before they were made
/// faster was one statement over every segment, kept here to measure it beside the one that replaced it.
const OLD_REMOVING_SQL: &str = "SELECT id,path,bytes,end_us FROM segments WHERE clean=1 AND path IS NOT ?1 AND stream IN (SELECT stream FROM limits WHERE removing=1) ORDER BY end_us,id LIMIT 64";
/// The statements that mark and delete a segment, copied from the code and checked against it below.
const MARK_SQL: &str = "UPDATE segments SET clean=0 WHERE id=? AND path=?";
const DELETE_SQL: &str = "DELETE FROM segments WHERE id=? AND path=?";

/// The measurement runs the mark and the delete as the clean-up's code has them: a copy that drifted would measure nothing.
#[test]
fn the_measured_mark_and_delete_are_the_live_sql() {
    let space = include_str!("space.rs");
    assert!(
        space.contains(MARK_SQL),
        "space.rs no longer has: {MARK_SQL}"
    );
    assert!(
        space.contains(DELETE_SQL),
        "space.rs no longer has: {DELETE_SQL}"
    );
}

/// How long one scenario may run, in seconds (`SW_CLEANUP_BUDGET`): a slow path would take hours to delete a whole day,
/// and the numbers say what they need to after a minute. A scenario that stops early says so (`deleted` is less than
/// asked).
fn budget() -> Duration {
    Duration::from_secs(
        std::env::var("SW_CLEANUP_BUDGET")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(45),
    )
}

fn stream_names(cameras: u32) -> Vec<(String, bool)> {
    let mut all = vec![];
    for c in 0..cameras {
        all.push((format!("camera-{c}/main"), true));
        all.push((format!("camera-{c}/sub"), false));
    }
    all
}

/// Builds the index of `cameras` cameras for `days` days in `root` and checkpoints it, so it can be copied as a file.
fn build(root: &Path, cameras: u32, days: i64) -> Config {
    let config = Config {
        volume: Some(initialize(root).unwrap()),
        root: root.into(),
        index: root.join("index.db"),
        quota_bytes: None,
        segment_seconds: 60,
        retention: Default::default(),
        removing: Default::default(),
    };
    drop(Store::open(Arc::new(config.clone())).unwrap());
    let per_stream = days * 86_400 / 60;
    let db = Connection::open(&config.index).unwrap();
    db.execute_batch("PRAGMA synchronous=OFF; PRAGMA journal_mode=WAL")
        .unwrap();
    let tx = db.unchecked_transaction().unwrap();
    {
        let mut insert = tx
            .prepare("INSERT INTO segments(id,stream,path,wall,rtp,bytes,clean,end_us,incident) VALUES(?,?,?,?,0,?,1,?,?)")
            .unwrap();
        let mut frame = tx
            .prepare("INSERT INTO frames(segment,off,size,tick,wall,duration,key,seq,byte_end) VALUES(?,?,?,?,?,?,?,?,?)")
            .unwrap();
        let mut id = 0i64;
        for (c, (name, main)) in stream_names(cameras).into_iter().enumerate() {
            let bytes = if main { MAIN_BYTES } else { SUB_BYTES };
            // A camera's clock is a few milliseconds from the next one's, as real cameras' are.
            let skew = (c as i64 / 2) * 3_000;
            // Frames for the oldest segments the measurement deletes: a day and a half of camera 0's main stream, and
            // enough of every other main stream for the cap and drive pressure, which take the oldest of all.
            let framed = match (main, c) {
                (true, 0) => 2_200,
                (true, _) => 250,
                _ => 0,
            };
            for i in 0..per_stream {
                id += 1;
                let wall = now() - (per_stream - i) * SEGMENT_US + skew;
                let incident = i64::from(main && i % 100 == 50);
                insert
                    .execute(params![
                        id,
                        name,
                        format!("{name}/day/{i}.mp4"),
                        wall,
                        bytes,
                        wall + SEGMENT_US,
                        incident
                    ])
                    .unwrap();
                if i < framed {
                    let mut off = 0;
                    for f in 0..FRAMES {
                        let size = bytes / FRAMES;
                        frame
                            .execute(params![
                                id,
                                off,
                                size,
                                f * 6000,
                                wall + f * 66_666,
                                66_666,
                                i64::from(f % 30 == 0),
                                f + 1,
                                off + size
                            ])
                            .unwrap();
                        off += size;
                    }
                }
            }
        }
    }
    crate::runs::rebuild(&tx).unwrap();
    tx.commit().unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    config
}

fn analyze(config: &Config) {
    let db = Connection::open(&config.index).unwrap();
    db.execute_batch("ANALYZE; PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
}

/// A copy of a fixture directory (a clone on APFS), so a scenario deletes from an index of its own.
fn copy(from: &Path, to: &Path) -> Config {
    std::fs::create_dir_all(to).unwrap();
    let status = std::process::Command::new("cp")
        .arg("-cR")
        .arg(format!("{}/.", from.display()))
        .arg(to)
        .status()
        .unwrap();
    assert!(status.success());
    Config {
        volume: Some(initialize(to).unwrap()),
        root: to.into(),
        index: to.join("index.db"),
        quota_bytes: None,
        segment_seconds: 60,
        retention: Default::default(),
        removing: Default::default(),
    }
}

fn plan(db: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let mut q = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    q.query_map(args, |r| r.get::<_, String>(3))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}
/// `{"n":..,"med":..,"p99":..,"max":..}` of values in the unit they were taken in.
fn spread(values: &[f64]) -> String {
    format!(
        "{{\"n\":{},\"med\":{:.3},\"p99\":{:.3},\"max\":{:.3}}}",
        values.len(),
        percentile(values, 0.5),
        percentile(values, 0.99),
        percentile(values, 1.0)
    )
}
fn json_list(lines: &[String]) -> String {
    format!(
        "[{}]",
        lines
            .iter()
            .map(|l| format!("{l:?}"))
            .collect::<Vec<_>>()
            .join(",")
    )
}
/// Asks for the archive's lock all the time and records how long each ask waited, in milliseconds.
struct Prober {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Vec<f64>>,
}
impl Prober {
    fn start(core: Arc<Mutex<Store>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let mut waits = vec![];
            while !flag.load(SeqCst) {
                let t = Instant::now();
                drop(core.lock().unwrap());
                waits.push(t.elapsed().as_secs_f64() * 1e3);
                std::thread::sleep(Duration::from_micros(200));
            }
            waits
        });
        Self { stop, handle }
    }
    fn finish(self) -> Vec<f64> {
        self.stop.store(true, SeqCst);
        self.handle.join().unwrap()
    }
}

/// What real `reserve` calls did: every hold of the archive's lock by the step that took it, and the wall time of each call.
#[derive(Default)]
struct Run {
    /// Milliseconds of each hold, by step (`setup`, `targets`, `choose`, `mark`, `delete`, `observe`, `final`).
    holds: std::collections::BTreeMap<&'static str, Vec<f64>>,
    pass_ms: Vec<f64>,
    deleted: usize,
    wall_ms: f64,
}
impl Run {
    fn total(&self, steps: &[&str]) -> f64 {
        steps
            .iter()
            .filter_map(|s| self.holds.get(s))
            .flatten()
            .sum()
    }
    fn json(&self, waits: &[f64]) -> String {
        let holds = self
            .holds
            .iter()
            .map(|(step, v)| format!("\"{step}\":{}", spread(v)))
            .collect::<Vec<_>>()
            .join(",");
        // Where the longest choice came in the run (0 is the first call, whose pages the index had not yet read in).
        let choose = self.holds.get("choose").map(Vec::as_slice).unwrap_or(&[]);
        let longest = choose
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map_or(0, |(i, _)| i);
        format!(
            "{{\"longest_choice_at\":{longest},\"deleted\":{},\"calls\":{},\"wall_ms\":{:.0},\"choose_total_ms\":{:.1},\"other_total_ms\":{:.1},\"holds\":{{{holds}}},\"pass_ms\":{},\"waits_ms\":{}}}",
            self.deleted,
            self.pass_ms.len(),
            self.wall_ms,
            self.total(&["choose"]),
            self.total(&["setup", "targets", "mark", "delete", "observe", "final"]),
            spread(&self.pass_ms),
            spread(waits)
        )
    }
}

/// The harness's own look at the archive between `reserve` calls: it takes the lock like any other, so the probe's waits
/// include it, and it is logged as a hold of its own (step `harness`) so it can be told from the clean-up's holds.
fn harness<T>(core: &Arc<Mutex<Store>>, look: impl FnOnce(&mut Store) -> T) -> T {
    let mut store = core.lock().unwrap();
    let taken = Instant::now();
    let out = look(&mut store);
    let held = taken.elapsed();
    drop(store);
    holds::tag("harness");
    holds::record(held);
    out
}
fn evictions(core: &Arc<Mutex<Store>>) -> u64 {
    harness(core, |s| s.stats.evictions)
}

/// Real `reserve` calls, as the maintenance tick makes them, with the lock's holds kept by `holds` (store/holds.rs).
/// With `day` they go on until that many segments are gone or a call deletes fewer than the eight it may; without, they
/// are calls that find nothing to delete, up to 1,000 of them. Either stops when the budget is spent (at least 20 calls).
/// `age_check_due` says whether each call finds the 30-second age check due, as `reserve` reads the clock for it.
fn reserve_run(core: &Arc<Mutex<Store>>, day: Option<usize>, age_check_due: bool) -> Run {
    let mut run = Run::default();
    holds::start();
    let started = Instant::now();
    let limit = budget();
    let first = evictions(core);
    loop {
        // The server runs the age check every 30 seconds; here the calls that should run it find it due, and the
        // others find it not due.
        harness(core, |s| {
            s.next_age_check = if age_check_due {
                Instant::now()
            } else {
                Instant::now() + Duration::from_secs(3600)
            };
        });
        let was = evictions(core);
        let t = Instant::now();
        Access(core).reserve(0, -1, false).unwrap();
        run.pass_ms.push(t.elapsed().as_secs_f64() * 1e3);
        for (step, ms) in holds::take() {
            run.holds.entry(step).or_default().push(ms);
        }
        let now_gone = (evictions(core) - first) as usize;
        let finished = match day {
            Some(count) => evictions(core) - was < 8 || now_gone >= count,
            None => run.pass_ms.len() >= 1000,
        };
        let out_of_time = started.elapsed() >= limit && (day.is_some() || run.pass_ms.len() >= 20);
        if finished || out_of_time {
            run.deleted = now_gone;
            break;
        }
    }
    run.wall_ms = started.elapsed().as_secs_f64() * 1e3;
    holds::take();
    run
}

fn open(config: &Config, quota: Option<u64>) -> Arc<Mutex<Store>> {
    let mut config = config.clone();
    config.quota_bytes = quota;
    Arc::new(Mutex::new(Store::open(Arc::new(config)).unwrap()))
}
/// The clean-up's check for removing streams as it was before they were made faster: one statement over every segment.
/// Test builds run it in place of the current one when [`holds::set_before`] is set, so both are measured on the same
/// input.
pub(super) fn before_oldest_removing(
    store: &Store,
    current: i64,
) -> Result<Option<(i64, String, u64, i64)>> {
    let mut q = store.db.prepare_cached(OLD_REMOVING_SQL)?;
    let rows = q.query_map(params![store.recovering], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? as u64,
            r.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let c = row?;
        if c.0 != current && !store.active.contains_key(&c.0) {
            return Ok(Some(c));
        }
    }
    Ok(None)
}

/// The scenarios, in the order they run: what each makes the clean-up do, through real `reserve` calls.
const SCENARIOS: [&str; 7] = [
    // Every stream has a 90-day limit and holds 60 days: nothing is due, which is what every age check finds nearly always.
    "age_nothing_due",
    // One stream's limit is a day short of what it holds: a day of it is due.
    "age_day",
    // The same stream is over its byte budget by a day.
    "bytes_day",
    // The drive is short of free space by a day of footage, and each deleted segment gives its bytes back.
    "pressure",
    // The location's total is a day over its cap.
    "cap",
    // No stream is being removed and nothing else is due: the check for removing streams alone.
    "removing_none",
    // One stream (camera 0's main) is being removed, a day of it taken.
    "removing_day",
];

/// One scenario's state on a fresh copy of a fixture: the store open with the limits, quota, simulated drive and
/// removing flag the scenario needs, and whether each `reserve` call finds the 30-second age check due.
struct Prepared {
    core: Arc<Mutex<Store>>,
    age_check_due: bool,
}
fn prepare(fixture: &Path, scratch: &Path, cameras: u32, name: &str, before: bool) -> Prepared {
    holds::set_before(before);
    let config = copy(fixture, scratch);
    let day_bytes = DAY_SEGMENTS as u64 * MAIN_BYTES as u64;
    let cap_total = || -> u64 {
        let db = Connection::open(&config.index).unwrap();
        db.query_row("SELECT sum(bytes) FROM segments", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap() as u64
    };
    let quota = (name == "cap").then(|| cap_total() - day_bytes);
    let core = open(&config, quota);
    // `reserve` reads the clock for the age cutoff; the fixture ended when it was built, so an age limit is that much longer.
    let behind = (clock_us() - now()) as u64;
    let set = |stream: &str, age_us: u64, bytes: u64| {
        core.lock()
            .unwrap()
            .set_stream_limits(stream, age_us, bytes)
            .unwrap();
    };
    for (stream, _) in stream_names(cameras) {
        set(&stream, 90 * DAY_US as u64 + behind, 0);
    }
    let mut age_check_due = true;
    match name {
        "age_nothing_due" => {}
        "age_day" => set("camera-0/main", 59 * DAY_US as u64 + behind, 0),
        "bytes_day" => {
            let used = core
                .lock()
                .unwrap()
                .db
                .query_row(
                    "SELECT used FROM limits WHERE stream='camera-0/main'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap() as u64;
            set(
                "camera-0/main",
                90 * DAY_US as u64 + behind,
                used - day_bytes,
            );
        }
        "pressure" => {
            // 100 GB free of 200 GB, and the server wants a day more than that kept free.
            let free = 100_000_000_000u64;
            holds::set_space(Some((free, 2 * free)));
            core.lock().unwrap().configured_reserve = free + day_bytes;
            age_check_due = false;
        }
        "cap" => age_check_due = false,
        "removing_none" => age_check_due = false,
        "removing_day" => {
            core.lock()
                .unwrap()
                .db
                .execute(
                    "UPDATE limits SET removing=1 WHERE stream='camera-0/main'",
                    [],
                )
                .unwrap();
            age_check_due = false;
        }
        _ => unreachable!(),
    }
    Prepared {
        core,
        age_check_due,
    }
}

/// One scenario on a fresh copy: real `reserve` calls with the prober running. `before` runs the statements the
/// clean-up had before they were made faster.
fn scenario(
    fixture: &Path,
    scratch: &Path,
    cameras: u32,
    analyzed: bool,
    name: &str,
    before: bool,
    rep: usize,
) -> String {
    let Prepared {
        core,
        age_check_due,
    } = prepare(fixture, scratch, cameras, name, before);
    let prober = Prober::start(core.clone());
    let idle = matches!(name, "age_nothing_due" | "removing_none");
    let run = reserve_run(&core, (!idle).then_some(DAY_SEGMENTS + 50), age_check_due);
    let waits = prober.finish();
    let line = format!(
        "{{\"cameras\":{cameras},\"analyzed\":{analyzed},\"code\":\"{}\",\"scenario\":\"{name}\",\"rep\":{rep},\"run\":{}}}",
        if before { "before" } else { "after" },
        run.json(&waits)
    );
    drop(core);
    holds::set_space(None);
    holds::set_before(false);
    let _ = std::fs::remove_dir_all(scratch);
    line
}

/// What the statements of one choice did: for each statement text, how many times it ran, and its VM steps, full-scan
/// steps and sorts since the connection prepared it (SQLite keeps the counters on the cached statement).
fn counters(db: &Connection, sql: &str) -> [i32; 4] {
    let q = db.prepare_cached(sql).unwrap();
    [
        StatementStatus::Run,
        StatementStatus::VmStep,
        StatementStatus::FullscanStep,
        StatementStatus::Sort,
    ]
    .map(|status| q.get_status(status))
}

/// One choice of the clean-up on a prepared scenario, run by the live code (`oldest_removing`, `oldest_sealed`: the
/// removal check, then `select::next` with the age cutoff `reserve` gives it, or none), with the statement counters read
/// before and after, so each statement's runs and VM steps are those the live callers made, reading as many rows as they
/// read. A statement the path never runs is not listed. The plan of each is SQLite's for the live bindings of its first
/// run: the over-budget stream's cutoff is `i64::MAX`, any other stream's is now less its age limit.
fn choice_work(core: &Arc<Mutex<Store>>, name: &str, before: bool) -> String {
    let s = core.lock().unwrap();
    let stream_sql = if before {
        BEFORE_STREAM_SQL
    } else {
        STREAM_SQL
    };
    let mut statements = vec![
        ("limits", LIMITS_SQL),
        ("stream", stream_sql),
        ("global", GLOBAL_SQL),
    ];
    if before {
        statements.push(("removing", OLD_REMOVING_SQL));
    } else {
        statements.push(("removing_streams", REMOVING_STREAMS_SQL));
        statements.push(("removing_rows", REMOVING_ROWS_SQL));
    }
    let was: Vec<[i32; 4]> = statements
        .iter()
        .map(|(_, sql)| counters(&s.db, sql))
        .collect();
    // `reserve`'s own branches: a pass with no age check, no pressure and no cap has only a removing stream's rows to
    // take; otherwise the removal check comes first and then the choice, by the age limits or, for pressure and the cap,
    // by the oldest of any stream.
    let expires = matches!(name, "age_nothing_due" | "age_day" | "bytes_day").then(clock_us);
    let found = if matches!(name, "removing_none" | "removing_day") {
        s.oldest_removing(-1)
    } else {
        s.oldest_sealed(-1, expires)
    }
    .unwrap();
    // The cutoff `next` binds for camera 0's main stream.
    let cutoff = match expires {
        None => i64::MAX,
        Some(now) => {
            s.db.query_row(
                "SELECT age_us,used>budget FROM limits WHERE stream='camera-0/main'",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<bool>>(1)?)),
            )
            .map(|(age_us, over)| {
                if over == Some(true) {
                    i64::MAX
                } else {
                    now.saturating_sub(age_us)
                }
            })
            .unwrap()
        }
    };
    let mut lines = vec![];
    for ((label, sql), was) in statements.iter().zip(was) {
        let now = counters(&s.db, sql);
        let [runs, steps, scans, sorts] = [0, 1, 2, 3].map(|i| now[i] - was[i]);
        if runs == 0 {
            continue;
        }
        let (binding, plan_lines) = match *label {
            "limits" => ("none".to_string(), plan(&s.db, sql, &[])),
            "stream" => (
                format!("class 0, cutoff {cutoff}, camera-0/main"),
                plan(
                    &s.db,
                    sql,
                    &[&0i64, &cutoff, &"camera-0/main", &None::<String>],
                ),
            ),
            "global" => (
                format!("class 0, cutoff {}", i64::MAX),
                plan(&s.db, sql, &[&0i64, &i64::MAX, &None::<String>]),
            ),
            "removing_streams" => ("none".to_string(), plan(&s.db, sql, &[])),
            "removing_rows" => (
                "camera-0/main".to_string(),
                plan(&s.db, sql, &[&"camera-0/main", &None::<String>]),
            ),
            _ => ("none".to_string(), plan(&s.db, sql, &[&None::<String>])),
        };
        lines.push(format!(
            "{{\"statement\":\"{label}\",\"runs\":{runs},\"vm_steps\":{steps},\"fullscan_steps\":{scans},\"sorts\":{sorts},\"binding\":{binding:?},\"plan\":{}}}",
            json_list(&plan_lines)
        ));
    }
    format!(
        "\"found\":{},\"statements\":[{}]",
        found.is_some(),
        lines.join(",")
    )
}

/// The statements' plans and VM steps for one choice of each path, on every fixture, with the statements as they were
/// before they were made faster and as they are: no timing, no deletes, a few minutes for the fixtures to build and a
/// few seconds each. Prints `CLEANUP {json}` lines.
#[test]
#[ignore = "builds a 2 TB index; run by hand, see the module's header"]
fn collect_the_statement_work() {
    let sizes: Vec<u32> = std::env::var("SW_CLEANUP_CAMERAS")
        .unwrap_or_else(|_| "9".into())
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let days: i64 = std::env::var("SW_CLEANUP_DAYS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let kept = std::env::var_os("SW_CLEANUP_DIR").map(std::path::PathBuf::from);
    let temporary = kept.is_none().then(|| tempfile::tempdir().unwrap());
    let base = kept.unwrap_or_else(|| temporary.as_ref().unwrap().path().to_owned());
    for cameras in sizes {
        let (plain, stats) = fixtures(&base, cameras, days);
        for analyzed in [false, true] {
            for name in SCENARIOS {
                for before in [true, false] {
                    let fixture = if analyzed { &stats } else { &plain };
                    let scratch = base.join("scratch");
                    let prepared = prepare(fixture, &scratch, cameras, name, before);
                    let work = choice_work(&prepared.core, name, before);
                    drop(prepared);
                    holds::set_space(None);
                    holds::set_before(false);
                    let _ = std::fs::remove_dir_all(&scratch);
                    println!(
                        "CLEANUP {{\"cameras\":{cameras},\"analyzed\":{analyzed},\"code\":\"{}\",\"scenario\":\"{name}\",{work}}}",
                        if before { "before" } else { "after" }
                    );
                }
            }
        }
    }
}

/// The fixture index for `cameras` (built the first time, with its clock in the `now` file) and its copy with `ANALYZE`
/// run; sets the clock the scenarios measure against.
fn fixtures(base: &Path, cameras: u32, days: i64) -> (std::path::PathBuf, std::path::PathBuf) {
    let plain = base.join(format!("fixture-{cameras}-{days}"));
    let stats = base.join(format!("fixture-{cameras}-{days}-analyzed"));
    if !plain.join("index.db").exists() {
        std::fs::create_dir_all(&plain).unwrap();
        let built_at = clock_us() / 1_000_000 * 1_000_000;
        std::fs::write(plain.join("now"), built_at.to_string()).unwrap();
        FIXTURE_NOW.store(built_at, SeqCst);
        let t = Instant::now();
        build(&plain, cameras, days);
        println!(
            "CLEANUP {{\"built\":{cameras},\"days\":{days},\"seconds\":{:.0},\"index_bytes\":{}}}",
            t.elapsed().as_secs_f64(),
            std::fs::metadata(plain.join("index.db")).unwrap().len()
        );
    }
    if !stats.join("index.db").exists() {
        copy(&plain, &stats);
        let t = Instant::now();
        analyze(&Config {
            volume: None,
            root: stats.clone(),
            index: stats.join("index.db"),
            quota_bytes: None,
            segment_seconds: 60,
            retention: Default::default(),
            removing: Default::default(),
        });
        println!(
            "CLEANUP {{\"analyzed\":{cameras},\"seconds\":{:.0}}}",
            t.elapsed().as_secs_f64()
        );
    }
    FIXTURE_NOW.store(
        std::fs::read_to_string(plain.join("now"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
        SeqCst,
    );
    (plain, stats)
}

#[test]
#[ignore = "builds a 2 TB index and measures it for several minutes; run by hand, see the module's header"]
fn measure_the_live_selection() {
    let sizes: Vec<u32> = std::env::var("SW_CLEANUP_CAMERAS")
        .unwrap_or_else(|_| "9".into())
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let reps: usize = std::env::var("SW_CLEANUP_REPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let only: Option<String> = std::env::var("SW_CLEANUP_ONLY").ok();
    // `SW_CLEANUP_AFTER_ONLY=1` leaves out the runs with the statements the clean-up had before they were made faster.
    let skip_before = std::env::var_os("SW_CLEANUP_AFTER_ONLY").is_some();
    let days: i64 = std::env::var("SW_CLEANUP_DAYS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let kept = std::env::var_os("SW_CLEANUP_DIR").map(std::path::PathBuf::from);
    let temporary = kept.is_none().then(|| tempfile::tempdir().unwrap());
    let base = kept.unwrap_or_else(|| temporary.as_ref().unwrap().path().to_owned());
    for cameras in sizes {
        let (plain, stats) = fixtures(&base, cameras, days);
        for rep in 1..=reps {
            for analyzed in [false, true] {
                for name in SCENARIOS {
                    if only.as_deref().is_some_and(|o| o != name) {
                        continue;
                    }
                    for before in [true, false] {
                        if skip_before && before {
                            continue;
                        }
                        let fixture = if analyzed { &stats } else { &plain };
                        let line = scenario(
                            fixture,
                            &base.join("scratch"),
                            cameras,
                            analyzed,
                            name,
                            before,
                            rep,
                        );
                        println!("CLEANUP {line}");
                    }
                }
            }
        }
    }
}
