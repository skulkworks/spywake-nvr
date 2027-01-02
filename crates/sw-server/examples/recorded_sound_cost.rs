//! What recording sound costs beside recording the pictures alone: nine pretend cameras, main and sub each, recorded by the
//! product's own archive as fast as they would send, without their sound and with it in turns. Nothing is decoded and nothing
//! goes over the network. Prints one JSON object; takes about a minute.
//!
//! `cargo run --release -p sw-server --example recorded_sound_cost [<folder to record in>]`
#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    measure::main()
}
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Only measured on a Mac.");
}

#[cfg(target_os = "macos")]
mod measure {
    use anyhow::{Result, ensure};
    use std::{
        path::Path,
        sync::Arc,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use sw_media::{
        AccessUnit, Parameters, SoundCodec, SoundFormat, SoundUnit, StreamKey, StreamKind, UnitSink,
    };

    const CAMERAS: usize = 9;
    const SECONDS: u64 = 12;
    const TURNS: usize = 2;
    const PICTURE_US: i64 = 50_000;
    /// A block of AAC at 16 kHz, 256 bytes of it: 32 kbit/s.
    const BLOCK_US: i64 = 64_000;
    const BLOCK_BYTES: usize = 256;
    /// Bytes of a picture, and of a key one every two seconds: about 4 Mbit/s and 0.5 Mbit/s.
    const MAIN: (usize, usize) = (22_000, 150_000);
    const SUB: (usize, usize) = (2_600, 20_000);

    #[derive(Clone, Copy)]
    struct Used {
        processor_s: f64,
        written: u64,
    }

    fn used() -> Result<Used> {
        // SAFETY: plain numbers, for which zeros are valid; each call fills the type it is given.
        let (times, disk) = unsafe {
            let mut times: libc::rusage = std::mem::zeroed();
            ensure!(
                libc::getrusage(libc::RUSAGE_SELF, &mut times) == 0,
                "no processor time"
            );
            let mut disk: libc::rusage_info_v4 = std::mem::zeroed();
            let pid = std::process::id() as i32;
            let at = (&raw mut disk).cast();
            ensure!(
                libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, at) == 0,
                "no disk figures"
            );
            (times, disk)
        };
        let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        Ok(Used {
            processor_s: s(times.ru_utime) + s(times.ru_stime),
            written: disk.ri_logical_writes,
        })
    }

    fn parameters() -> Result<Arc<Parameters>> {
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1");
        let at = at.ok_or(anyhow::anyhow!("no avc1 in the fixture"))? - 4;
        let len = u32::from_be_bytes(init[at..at + 4].try_into()?) as usize;
        Ok(Arc::new(Parameters {
            codec: sw_media::Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + len].to_vec().into(),
        }))
    }

    fn picture((plain, key): (usize, usize), is_key: bool) -> bytes::Bytes {
        let size = if is_key { key } else { plain };
        let mut data = (size as u32).to_be_bytes().to_vec();
        data.push(if is_key { 0x65 } else { 0x41 });
        // Not one byte over and over, which a drive could store for nothing.
        let mut n = size as u32 | 1;
        data.extend((1..size).map(|_| {
            n ^= n << 13;
            n ^= n >> 17;
            n ^= n << 5;
            n as u8
        }));
        data.into()
    }

    /// The fragments in all files of a kind, each of which was one write, and the bytes of the files.
    fn fragments(dir: &Path, kind: &str) -> Result<(usize, u64)> {
        let (mut count, mut bytes) = (0, 0);
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                let (more, size) = fragments(&path, kind)?;
                (count, bytes) = (count + more, bytes + size);
            } else if path.extension().is_some_and(|e| e == kind) {
                let data = std::fs::read(&path)?;
                bytes += data.len() as u64;
                let mut at = 0;
                while let Some(head) = data.get(at..at + 8) {
                    count += usize::from(&head[4..] == b"moof");
                    let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
                    ensure!(size >= 8, "not a box in {path:?}");
                    at += size as usize;
                }
            }
        }
        Ok((count, bytes))
    }

    /// Records for a while, and says what it took from the first picture until the archive is closed.
    fn run(dir: &Path, sound: bool) -> Result<serde_json::Value> {
        let root = dir.join("footage");
        std::fs::create_dir_all(&root)?;
        let mut archive = sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(&root)?),
            root: root.clone(),
            index: dir.join("index.db"),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })?;
        let parameters = parameters()?;
        let format = Arc::new(SoundFormat {
            codec: SoundCodec::Aac,
            rate: 16_000,
            channels: 1,
            config: vec![0x14, 0x08].into(),
        });
        let mut keys = vec![];
        let mut streams = vec![];
        for camera in 0..CAMERAS {
            for (kind, sizes) in [(StreamKind::Main, MAIN), (StreamKind::Sub, SUB)] {
                let key = StreamKey::new(&format!("pretend{camera}"), kind)?;
                streams.push((
                    archive.writer(&key, false)?,
                    picture(sizes, false),
                    picture(sizes, true),
                ));
                keys.push(key);
            }
        }
        let block: bytes::Bytes = picture((BLOCK_BYTES - 5, 0), false);
        let base = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as i64;
        let (start, before) = (Instant::now(), used()?);
        let mut blocks = 0i64;
        for n in 0..(SECONDS * 1_000_000) as i64 / PICTURE_US {
            let at = n * PICTURE_US;
            std::thread::sleep(Duration::from_micros(at as u64).saturating_sub(start.elapsed()));
            let key = n % 40 == 0;
            for (writer, plain, whole) in &streams {
                writer.push(AccessUnit {
                    parameters: parameters.clone(),
                    key,
                    wall_us: base + at,
                    arrival_us: base + at,
                    sequence: n as u64,
                    camera_tick: at * 9 / 100,
                    nominal_ticks: 4_500,
                    data: if key { whole } else { plain }.clone(),
                })?;
            }
            while sound && (blocks + 1) * BLOCK_US <= at {
                for (writer, ..) in &streams {
                    writer.sound(SoundUnit {
                        data: block.clone(),
                        format: format.clone(),
                        wall_us: base + blocks * BLOCK_US,
                        duration_us: BLOCK_US as u32,
                        sequence: blocks as u64,
                    });
                }
                blocks += 1;
            }
        }
        drop(streams);
        for key in &keys {
            archive.close_writer(key)?;
        }
        let status = archive.status()?;
        archive.shutdown()?;
        let after = used()?;
        let (pictures, _) = fragments(&root, "mp4")?;
        let (sounds, sound_bytes) = fragments(&root, "m4a")?;
        let seconds = SECONDS as f64;
        Ok(serde_json::json!({
            "processor_percent_of_one_core": (after.processor_s - before.processor_s) / seconds * 100.,
            "written_mb_s": (after.written - before.written) as f64 / seconds / 1e6,
            "picture_writes_s": pictures as f64 / seconds,
            "sound_writes_s": sounds as f64 / seconds,
            "sound_kb_s": sound_bytes as f64 / seconds / 1e3,
            "sound_blocks_dropped": status.sound_dropped,
            "picture_queue_overflows": status.queue_overflows,
        }))
    }

    pub fn main() -> Result<()> {
        let place = std::env::args_os().nth(1);
        let (mut without, mut with) = (vec![], vec![]);
        for _ in 0..TURNS {
            for (sound, runs) in [(false, &mut without), (true, &mut with)] {
                let dir = match &place {
                    Some(place) => tempfile::tempdir_in(place)?,
                    None => tempfile::tempdir()?,
                };
                runs.push(run(dir.path(), sound)?);
            }
        }
        let out = serde_json::json!({
            "cameras": CAMERAS, "streams": CAMERAS * 2, "seconds_each": SECONDS,
            "without_sound": without, "with_sound": with,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        Ok(())
    }
}
