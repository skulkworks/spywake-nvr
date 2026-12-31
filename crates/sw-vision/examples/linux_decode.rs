//! What the Linux decoder costs on this machine: one JSON line for each load, in about a minute.
//!
//! ```text
//! cargo run --release -p sw-vision --example linux_decode -- [--streams N] [--seconds S] [--fps F] [--native] CLIP.mp4...
//! ```
//!
//! The clips, plain MP4 files that do not reorder pictures, are shared out over the streams, each decoded over and over on
//! its own thread at live pace with the threads spread over the time between pictures. CPU is the whole process's, the
//! driver's threads included. `--native` asks for the full-size picture too and reads it once in ten, as a camera with
//! tiles has it read. Then, on the first clip, what is made while nobody waits: a decoder's first picture, and the last
//! picture of the longest group at full size. `SPYWAKE_RENDER_NODE=none` measures the processor.

#[cfg(target_os = "linux")]
#[path = "../src/test_mp4.rs"]
mod test_mp4;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("this measures the Linux decoder");
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use super::test_mp4::mp4_units;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use sw_media::AccessUnit;
    use sw_vision::{Decoder, LinuxDecoder, decode_group};

    struct Options {
        streams: usize,
        seconds: f64,
        fps: f64,
        native: bool,
        clips: Vec<std::path::PathBuf>,
    }

    fn options() -> Options {
        let mut o = Options {
            streams: 9,
            seconds: 10.0,
            fps: 20.0,
            native: false,
            clips: Vec::new(),
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().and_then(|v| v.parse::<f64>().ok());
            match arg.as_str() {
                "--streams" => o.streams = value().expect("--streams N") as usize,
                "--seconds" => o.seconds = value().expect("--seconds S"),
                "--fps" => o.fps = value().expect("--fps F"),
                "--native" => o.native = true,
                _ => o.clips.push(arg.into()),
            }
        }
        assert!(!o.clips.is_empty(), "name at least one clip");
        o
    }

    /// This process's CPU time in seconds, from `/proc/self/stat` (clock ticks are 100 a second on Linux).
    fn cpu() -> f64 {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let after = stat.rsplit_once(')').unwrap().1;
        let field = |n: usize| -> f64 { after.split_whitespace().nth(n).unwrap().parse().unwrap() };
        (field(11) + field(12)) / 100.0
    }

    fn resident_mb() -> f64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        let kb: f64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        kb / 1024.0
    }

    fn at(sorted: &[f64], q: f64) -> f64 {
        sorted[((sorted.len() - 1) as f64 * q).round() as usize]
    }

    pub fn main() {
        let o = options();
        let clips: Vec<Arc<Vec<AccessUnit>>> =
            o.clips.iter().map(|p| Arc::new(mp4_units(p))).collect();
        live(&o, &clips);
        alone(&clips[0]);
    }

    fn live(o: &Options, clips: &[Arc<Vec<AccessUnit>>]) {
        let on = Arc::new(Mutex::new(String::new()));
        let each = Duration::from_secs_f64(1.0 / o.fps);
        let pictures = (o.seconds * o.fps) as usize;
        let start = Instant::now() + Duration::from_millis(500);
        let before = cpu();
        let threads: Vec<_> = (0..o.streams)
            .map(|n| {
                let units = Arc::clone(&clips[n % clips.len()]);
                let on = Arc::clone(&on);
                let begin = start + each * n as u32 / o.streams as u32;
                let native = o.native;
                std::thread::spawn(move || {
                    let mut decoder = LinuxDecoder::new(None)
                        .unwrap()
                        .on_change(move |now| *on.lock().unwrap() = format!("{now:?}"));
                    let (mut took, mut late, mut failed) = (Vec::new(), 0u32, 0u32);
                    for i in 0..pictures {
                        let due = begin + each * i as u32;
                        std::thread::sleep(due.saturating_duration_since(Instant::now()));
                        let unit = &units[i % units.len()];
                        let called = Instant::now();
                        if native {
                            match decoder.decode_with_native(unit) {
                                Ok(Some((_, Some(full)))) if i % 10 == 0 => {
                                    full.with_luma(|y, _, _, _| std::hint::black_box(y.len()));
                                }
                                Ok(Some(_)) => {}
                                _ => failed += 1,
                            }
                        } else if !matches!(decoder.decode(unit), Ok(Some(_))) {
                            failed += 1;
                        }
                        took.push(called.elapsed().as_secs_f64() * 1000.0);
                        late += u32::from(due.elapsed() > each);
                    }
                    (took, late, failed)
                })
            })
            .collect();
        let done: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let spent = cpu() - before;
        let all = pictures * o.streams;
        let mut took: Vec<f64> = done.iter().flat_map(|d| d.0.clone()).collect();
        took.sort_by(f64::total_cmp);
        println!(
            "{}",
            serde_json::json!({
                "load": "live",
                "on": *on.lock().unwrap(),
                "streams": o.streams,
                "size": [clips[0][0].parameters.width, clips[0][0].parameters.height],
                "codec": format!("{:?}", clips[0][0].parameters.codec),
                "native": o.native,
                "pictures": all,
                "failed": done.iter().map(|d| d.2).sum::<u32>(),
                "late": done.iter().map(|d| d.1).sum::<u32>(),
                "cpu_us_per_picture": (spent * 1e6 / all as f64).round(),
                "cpu_percent_of_a_core": (spent * 1000.0 / o.seconds).round() / 10.0,
                "ms": {"median": at(&took, 0.5), "p95": at(&took, 0.95), "worst": at(&took, 1.0)},
                "resident_mb": resident_mb().round(),
            })
        );
    }

    /// Five times each: a decoder opened for one key picture, and the longest group's last picture at full size.
    fn alone(units: &[AccessUnit]) {
        let mut keys: Vec<usize> = (0..units.len()).filter(|&i| units[i].key).collect();
        keys.push(units.len());
        let group = keys.windows(2).max_by_key(|w| w[1] - w[0]).unwrap();
        let group = &units[group[0]..group[1]];
        let time = |f: &dyn Fn()| {
            let mut took: Vec<(f64, f64)> = (0..5)
                .map(|_| {
                    let (started, before) = (Instant::now(), cpu());
                    f();
                    (
                        started.elapsed().as_secs_f64() * 1000.0,
                        (cpu() - before) * 1000.0,
                    )
                })
                .collect();
            took.sort_by(|a, b| a.0.total_cmp(&b.0));
            serde_json::json!({"ms": took[2].0, "worst_ms": took[4].0, "cpu_ms": took[2].1})
        };
        let first = time(&|| {
            let mut decoder = LinuxDecoder::new(None).unwrap();
            decoder.decode(&group[0]).unwrap().unwrap();
        });
        let last = time(&|| {
            decode_group(group, group.len() - 1, 16.0 / 9.0, None).unwrap();
        });
        println!(
            "{}",
            serde_json::json!({"load": "alone", "first_picture": first, "group": last, "group_pictures": group.len()})
        );
    }
}
