//! What the running record of movement holds for recorded footage: how many seconds have movement by the raw 20x12 grid,
//! by the grid of pictures with regions only, and by the clutter filter, what a day of it takes in the store, and how often it
//! is written, so its noise and its size can be judged.
//!
//! ```text
//! cargo run --release --locked -p sw-analysis --example movement_record -- --size 704x480 --fps 20 \
//!     [--osd X,Y,W,H]... FILE...
//! ```
//!
//! The files are decoded by `ffmpeg`, run as a separate process, and given to the motion detector with the server's
//! settings, in the order given. A file whose name starts with its start in µs, as the recorder's do, has its pictures at
//! their own time, so a gap between two files is a gap to the detector; any other follows on from the one before it.
//! `--osd` leaves out a burned-in overlay, as the server does for those the camera names. The day in the store is the footage's
//! own seconds one after another, over and over until there are 86,400. It prints one JSON object.
//!
//! `areas` in it is what GET /movement would list for a box of 4x4 squares, an hour of footage: the picture is cut into 15
//! such boxes, and `mean` and `most` are over them. `raw` is the record as it is, `raw_2s` and `raw_5s` leave out the
//! stretches shorter than that, `raw_joined_30s` joins over pauses of up to 30 seconds, `regions` takes only pictures with motion regions, and `filter` only what the clutter
//! filter kept.

use std::io::Read;
use std::process::{Command, Stdio};

use sw_analysis_store::{AnalysisStore, WriteOp};
use sw_geom::{CellMask, Rect, Us};
use sw_motion::{
    BINS_H, BINS_W, Clutter, GRID_H, GRID_W, Luma, MotionDetector, MotionParams, build_mask,
};

const SEC: Us = 1_000_000;

/// One second of footage: the union of its pictures' grids, and whether the clutter filter kept anything.
struct Second {
    at: Us,
    file: usize,
    raw: CellMask,
    with_regions: CellMask,
    kept: bool,
    /// The squares under what the clutter filter kept.
    subjects: CellMask,
    pictures: u32,
    moved_pictures: u32,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut size, mut fps, mut osd, mut files) = ((704, 480), 20.0, Vec::new(), Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or("an option without its value");
        match arg.as_str() {
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').ok_or("--size is WxH")?;
                size = (w.parse()?, h.parse()?);
            }
            "--fps" => fps = value()?.parse::<f64>()?,
            "--osd" => {
                let v: Vec<f32> = value()?
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                let [x, y, w, h] = v[..] else {
                    return Err("--osd is X,Y,W,H".into());
                };
                osd.push(Rect::new(x, y, w, h)?);
            }
            _ => files.push(arg),
        }
    }
    let mut detector = MotionDetector::new(MotionParams {
        clutter: Clutter::Normal,
        ..MotionParams::default()
    })?;
    detector.set_mask(build_mask(&[], &osd))?;
    let mut seconds: Vec<Second> = Vec::new();
    let mut next_us = 0;
    // What the server writes: a second's squares each time they grow, in batches of half a second.
    let (mut writes, mut commits, mut batch_us) = (0u32, 0u32, Us::MIN);
    for (number, file) in files.iter().enumerate() {
        let start = std::path::Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.split('_').next())
            .and_then(|n| n.parse::<Us>().ok())
            .unwrap_or(next_us);
        let mut child = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-i", file, "-f", "rawvideo"])
            .args(["-pix_fmt", "gray", "-"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut out = child.stdout.take().ok_or("no output")?;
        let mut data = vec![0; size.0 * size.1];
        let mut n = 0u32;
        while out.read_exact(&mut data).is_ok() {
            let at = start + (f64::from(n) / fps * SEC as f64) as Us;
            n += 1;
            let luma = Luma {
                data: &data,
                width: size.0,
                height: size.1,
                stride: size.0,
            };
            let frame = detector.update(at, luma)?;
            let second = at.div_euclid(SEC) * SEC;
            if seconds.last().is_none_or(|s| s.at != second) {
                seconds.push(Second {
                    at: second,
                    file: number,
                    raw: CellMask::empty(BINS_W, BINS_H),
                    with_regions: CellMask::empty(BINS_W, BINS_H),
                    kept: false,
                    subjects: CellMask::empty(BINS_W, BINS_H),
                    pictures: 0,
                    moved_pictures: 0,
                });
            }
            let s = seconds.last_mut().ok_or("no second")?;
            s.pictures += 1;
            s.moved_pictures += u32::from(frame.grid.count() > 0);
            let before = s.raw.count();
            s.raw.union_with(&frame.grid);
            if s.raw.count() > before {
                writes += 1;
                if at.saturating_sub(batch_us) >= SEC / 2 || at < batch_us {
                    commits += 1;
                    batch_us = at;
                }
            }
            if !frame.regions.is_empty() {
                s.with_regions.union_with(&frame.grid);
            }
            s.kept |= !frame.subjects.is_empty();
            let mut cells = CellMask::empty(GRID_W, GRID_H);
            frame.subjects.iter().for_each(|&b| cells.add_rect(b));
            for (c, r) in (0..GRID_H).flat_map(|r| (0..GRID_W).map(move |c| (c, r))) {
                if cells.get(c, r) {
                    s.subjects.set(c / 4, r / 4, true);
                }
            }
        }
        next_us = start + (f64::from(n) / fps * SEC as f64) as Us;
        child.wait()?;
    }
    // The files in which the clutter filter kept nothing at all: the nearest to a still picture there is.
    let busy: std::collections::HashSet<usize> =
        seconds.iter().filter(|s| s.kept).map(|s| s.file).collect();
    let of = |f: &dyn Fn(&Second) -> bool| seconds.iter().filter(|s| f(s)).count();
    let mut cells: Vec<usize> = seconds
        .iter()
        .map(|s| s.raw.count())
        .filter(|&n| n > 0)
        .collect();
    cells.sort_unstable();
    let at = |share: f64| {
        let n = (cells.len() as f64 * share) as usize;
        cells
            .get(n.min(cells.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0)
    };
    // A second in which only one or two of the 240 squares moved, and no picture had a region: what noise looks like.
    let specks = of(&|s| (1..=2).contains(&s.raw.count()) && s.with_regions.count() == 0);
    let day_bytes = a_day(&seconds)?;
    let areas = [
        ("raw", areas(&seconds, 1, 3 * SEC, |s| &s.raw)),
        ("raw_2s", areas(&seconds, 2, 3 * SEC, |s| &s.raw)),
        ("raw_5s", areas(&seconds, 5, 3 * SEC, |s| &s.raw)),
        ("raw_joined_30s", areas(&seconds, 1, 30 * SEC, |s| &s.raw)),
        ("regions", areas(&seconds, 1, 3 * SEC, |s| &s.with_regions)),
        ("filter", areas(&seconds, 1, 3 * SEC, |s| &s.subjects)),
    ]
    .map(|(name, (mean, most))| format!("\"{name}\":{{\"mean\":{mean:.1},\"most\":{most:.1}}}"))
    .join(",");
    println!(
        "{{\"files\":{},\"seconds\":{},\"pictures\":{},\"moved_pictures\":{},\"seconds_raw\":{},\"seconds_with_regions\":{},\"seconds_kept_by_filter\":{},\"seconds_of_one_or_two_squares\":{specks},\"squares_median\":{},\"squares_p90\":{},\"writes\":{writes},\"commits_at_most\":{commits},\"store_bytes_a_day\":{day_bytes},\"areas\":{{{areas}}},\"still_files\":{{\"seconds\":{},\"seconds_raw\":{},\"seconds_with_regions\":{}}}}}",
        files.len(),
        seconds.len(),
        seconds.iter().map(|s| s.pictures).sum::<u32>(),
        seconds.iter().map(|s| s.moved_pictures).sum::<u32>(),
        of(&|s| s.raw.count() > 0),
        of(&|s| s.with_regions.count() > 0),
        of(&|s| s.kept),
        at(0.5),
        at(0.9),
        of(&|s| !busy.contains(&s.file)),
        of(&|s| !busy.contains(&s.file) && s.raw.count() > 0),
        of(&|s| !busy.contains(&s.file) && s.with_regions.count() > 0),
    );
    Ok(())
}

/// The bytes a day of these seconds adds to an empty store.
fn a_day(seconds: &[Second]) -> Result<u64, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("movement-record-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("analysis.sqlite");
    // Closing the store puts everything in the one file.
    let size = |ops: Vec<WriteOp>| -> Result<u64, Box<dyn std::error::Error>> {
        let mut store = AnalysisStore::open(&db, &dir.join("analysis"))?;
        store.apply(ops)?;
        drop(store);
        Ok(std::fs::metadata(&db)?.len())
    };
    let empty = size(vec![])?;
    let day = (0..86_400).zip(seconds.iter().cycle());
    let full = size(
        day.map(|(n, s)| WriteOp::Movement {
            camera: "00000000-0000-4000-8000-000000000001".into(),
            at_us: n * SEC,
            squares: s.raw.clone(),
        })
        .collect(),
    )?;
    std::fs::remove_dir_all(&dir)?;
    Ok(full - empty)
}

/// Stretches of movement an hour in the 15 boxes of 4x4 squares, of at least `least` seconds and joined over `pause`, by the squares `of` gives:
/// the mean over the boxes, and the most in one.
fn areas(
    seconds: &[Second],
    least: Us,
    pause: Us,
    of: impl Fn(&Second) -> &CellMask,
) -> (f64, f64) {
    let hours = seconds.len() as f64 / 3_600.0;
    let counts: Vec<f64> = (0..15)
        .map(|n| {
            let (left, top) = (n % 5 * 4, n / 5 * 4);
            let there = |s: &&Second| (0..16).any(|i| of(s).get(left + i % 4, top + i / 4));
            let mut stretches: Vec<(Us, Us)> = Vec::new();
            for at in seconds.iter().filter(there).map(|s| s.at) {
                match stretches.last_mut() {
                    Some(s) if at - s.1 <= pause && at >= s.0 => s.1 = at + SEC,
                    _ => stretches.push((at, at + SEC)),
                }
            }
            let long = stretches.iter().filter(|s| s.1 - s.0 >= least * SEC);
            long.count() as f64 / hours
        })
        .collect();
    let most = counts.iter().copied().fold(0.0, f64::max);
    (counts.iter().sum::<f64>() / 15.0, most)
}
