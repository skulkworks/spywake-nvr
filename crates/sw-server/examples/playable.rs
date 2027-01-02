//! Makes a recording into the version every browser plays, as the server does for a clip sent with a link, and prints one line
//! of JSON: how long it took, the processor's time, the most memory and both sizes. Measured again on another Mac with the same
//! command:
//!
//!   cargo run --release -p sw-server --example playable -- IN.mp4 OUT.mp4 [--beside N]
//!
//! IN is an MP4 with H.264 or H.265, fragmented or not, read from the disk a picture at a time.
//!
//! `--beside N` decodes IN as N live cameras meanwhile, each at the recording's own pace with the decoder analysis uses, for
//! 10 seconds before the work and then during it, and says how long their decodes took without it and with it.
//!
//! The processor's time and the memory are this process's. VideoToolbox works partly in processes of its own, which aren't in
//! them.

#[cfg(target_os = "macos")]
#[path = "../src/giving_way.rs"]
mod giving_way;
#[cfg(target_os = "macos")]
#[path = "../src/playable.rs"]
mod playable;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    mac::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("only a Mac makes one so far");
}

#[cfg(target_os = "macos")]
mod mac {
    use anyhow::{Context, Result, bail, ensure};
    use mp4_atom::{
        Atom, Codec as Entry, Encode, Header, Moof, Moov, ReadAtom, ReadFrom, StszSamples,
    };
    use std::collections::HashSet;
    use std::fs::File;
    use std::io::{BufWriter, Read, Seek, SeekFrom, Write as _};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::{Duration, Instant};
    use sw_media::{AccessUnit, Codec, Parameters, Recorded};
    use sw_vision::Decoder as _;

    pub fn main() -> Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let (input, output, beside) = match args.as_slice() {
            [input, output] => (input, output, 0),
            [input, output, flag, n] if flag == "--beside" => (input, output, n.parse()?),
            _ => bail!("playable IN.mp4 OUT.mp4 [--beside N]"),
        };
        let recording = Recording::open(Path::new(input))?;
        let maker = crate::playable::maker();
        let asked = Instant::now();
        let available = maker.available();
        let asked = asked.elapsed();
        ensure!(available, "this Mac has no hardware encoder for it");

        let phase = Arc::new(AtomicU8::new(BEFORE));
        let cameras: Vec<_> = (0..beside)
            .map(|n| {
                let (recording, phase) = (recording.clone(), phase.clone());
                std::thread::spawn(move || live(&recording, n, beside, &phase))
            })
            .collect();
        if beside > 0 {
            std::thread::sleep(Duration::from_secs(10));
            phase.store(DURING, Ordering::Relaxed);
        }
        let (cpu, started) = (processor_s(), Instant::now());
        let mut out = BufWriter::new(File::create(output).context(output.clone())?);
        let mut pictures = recording.units()?.map(|unit| unit.map(Recorded::Picture));
        let made = maker.make(&mut pictures, None, &mut out, &Default::default())?;
        out.flush()?;
        let (took, cpu) = (started.elapsed().as_secs_f64(), processor_s() - cpu);
        phase.store(OVER, Ordering::Relaxed);

        let (mut without, mut with) = (vec![], vec![]);
        for camera in cameras {
            let (before, during) = match camera.join() {
                Ok(figures) => figures?,
                Err(panic) => std::panic::resume_unwind(panic),
            };
            without.extend(before);
            with.extend(during);
        }
        let p = &recording.parameters;
        let seconds = made.duration_us as f64 / 1e6;
        let report = serde_json::json!({
            "source": {
                "bytes": std::fs::metadata(input)?.len(), "codec": format!("{:?}", p.codec),
                "width": p.width, "height": p.height, "pictures": recording.samples.len(),
            },
            "made": {
                "bytes": std::fs::metadata(output)?.len(), "codec": made.codec,
                "width": made.width, "height": made.height, "duration_s": seconds,
            },
            "available_ms": asked.as_secs_f64() * 1e3,
            "took_s": took, "times_real_time": seconds / took,
            // With live cameras beside it, theirs is in it too.
            "processor_s": cpu, "peak_memory_mb": peak_memory()? as f64 / 1e6,
            "live_cameras": beside,
            "live_decode_ms_without": spread(without), "live_decode_ms_with": spread(with),
        });
        println!("{report}");
        Ok(())
    }

    const BEFORE: u8 = 0;
    const DURING: u8 = 1;
    const OVER: u8 = 2;

    /// Decodes the recording over and over at its own pace; how long each picture took, before the work and during it.
    fn live(
        recording: &Recording,
        n: u32,
        of: u32,
        phase: &AtomicU8,
    ) -> Result<(Vec<f64>, Vec<f64>)> {
        let mut decoder = sw_vision::VtDecoder::new(None)?;
        let (mut before, mut during) = (vec![], vec![]);
        // Cameras don't all send at the same moment.
        let mut due = Instant::now() + Duration::from_millis(50) * n / of;
        loop {
            for unit in recording.units()? {
                let unit = unit?;
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                let phase = phase.load(Ordering::Relaxed);
                if phase == OVER {
                    return Ok((before, during));
                }
                let started = Instant::now();
                decoder.decode(&unit)?;
                let took = started.elapsed().as_secs_f64() * 1e3;
                match phase {
                    BEFORE => before.push(took),
                    _ => during.push(took),
                }
                due += Duration::from_secs(1) * unit.nominal_ticks / 90_000;
            }
            decoder.reset();
        }
    }

    fn spread(mut ms: Vec<f64>) -> serde_json::Value {
        ms.sort_by(f64::total_cmp);
        let at = |share: f64| ms.get(((ms.len() as f64 - 1.0) * share).round() as usize);
        serde_json::json!({
            "pictures": ms.len(), "median": at(0.5), "p95": at(0.95), "p99": at(0.99), "most": ms.last(),
        })
    }

    /// Processor time of this process so far, in seconds.
    fn processor_s() -> f64 {
        // SAFETY: plain numbers, for which zeros are valid, filled by the call.
        let usage = unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut usage);
            usage
        };
        let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        s(usage.ru_utime) + s(usage.ru_stime)
    }

    /// The most memory this process had, as Activity Monitor counts it.
    fn peak_memory() -> Result<u64> {
        // SAFETY: plain numbers, for which zeros are valid; the call fills the version asked for, which this type is.
        unsafe {
            let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
            let at = (&raw mut usage).cast();
            let pid = std::process::id() as i32;
            ensure!(
                libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, at) == 0,
                "no figures"
            );
            Ok(usage.ri_lifetime_max_phys_footprint)
        }
    }

    #[derive(Clone, Copy)]
    struct Sample {
        at: u64,
        size: usize,
        /// When it is shown and for how long, in the track's own units.
        shown: i64,
        long: u32,
        key: bool,
    }

    #[derive(Clone)]
    struct Recording {
        path: PathBuf,
        parameters: Arc<Parameters>,
        samples: Arc<Vec<Sample>>,
        rate: i64,
    }

    impl Recording {
        /// Reads where the pictures of the first video track are.
        fn open(path: &Path) -> Result<Recording> {
            let mut file = File::open(path).with_context(|| path.display().to_string())?;
            let (mut moov, mut samples, mut time) = (None, vec![], 0i64);
            loop {
                let at = file.stream_position()?;
                let Some(header) = Option::<Header>::read_from(&mut file)? else {
                    break;
                };
                let body = file.stream_position()?;
                let size = header.size.map(|n| n as u64);
                if header.kind == Moov::KIND {
                    moov = Some(Moov::read_atom(&header, &mut file)?);
                } else if header.kind == Moof::KIND {
                    let moov = moov.as_ref().context("a fragment before its track")?;
                    let moof = Moof::read_atom(&header, &mut file)?;
                    fragment(
                        &moof,
                        at,
                        video(moov)?.tkhd.track_id,
                        &mut samples,
                        &mut time,
                    )?;
                }
                let Some(size) = size else { break };
                file.seek(SeekFrom::Start(body + size))?;
            }
            let moov = moov.context("no moov")?;
            let track = video(&moov)?;
            if samples.is_empty() {
                samples = table(track)?;
            }
            let entry = &track.mdia.minf.stbl.stsd.codecs[0];
            let codec = match entry {
                Entry::Avc1(_) => Codec::H264,
                Entry::Hvc1(_) => Codec::H265,
                _ => bail!("neither avc1 nor hvc1"),
            };
            let mut bytes = vec![];
            entry.encode(&mut bytes)?;
            let side = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
            let (width, height) = (side(32), side(34));
            let parameters = Parameters {
                codec,
                sample_entry: bytes.into(),
                width,
                height,
            };
            Ok(Recording {
                path: path.to_owned(),
                parameters: Arc::new(parameters),
                samples: Arc::new(samples),
                rate: i64::from(track.mdia.mdhd.timescale),
            })
        }

        fn units(&self) -> Result<impl Iterator<Item = std::io::Result<AccessUnit>> + use<>> {
            let mut file = File::open(&self.path)?;
            let (recording, mut next) = (self.clone(), 0);
            Ok(std::iter::from_fn(move || {
                let s = *recording.samples.get(next)?;
                next += 1;
                let mut data = vec![0; s.size];
                let read = file.seek(SeekFrom::Start(s.at));
                let wall_us = s.shown * 1_000_000 / recording.rate;
                Some(
                    read.and_then(|_| file.read_exact(&mut data))
                        .map(|()| AccessUnit {
                            data: data.into(),
                            parameters: recording.parameters.clone(),
                            key: s.key,
                            wall_us,
                            arrival_us: wall_us,
                            camera_tick: 0,
                            sequence: next as u64,
                            nominal_ticks: (i64::from(s.long) * 90_000 / recording.rate) as u32,
                        }),
                )
            }))
        }
    }

    fn video(moov: &Moov) -> Result<&mp4_atom::Trak> {
        let video = |t: &&mp4_atom::Trak| t.mdia.minf.vmhd.is_some();
        moov.trak.iter().find(video).context("no video track")
    }

    /// How much later than it is decoded a picture is shown. Some files have negative numbers in a box whose version says that
    /// there are none.
    fn signed(offset: i64) -> i64 {
        i64::from(offset as i32)
    }

    /// The pictures of a file that isn't fragmented, from its tables.
    fn table(track: &mp4_atom::Trak) -> Result<Vec<Sample>> {
        let t = &track.mdia.minf.stbl;
        let sizes: Vec<u32> = match &t.stsz.samples {
            StszSamples::Identical { count, size } => vec![*size; *count as usize],
            StszSamples::Different { sizes } => sizes.clone(),
        };
        let chunks: Vec<u64> = match (&t.stco, &t.co64) {
            (Some(stco), _) => stco.entries.iter().map(|at| u64::from(*at)).collect(),
            (_, Some(co64)) => co64.entries.clone(),
            _ => bail!("no chunks"),
        };
        let keys: Option<HashSet<u32>> =
            t.stss.as_ref().map(|s| s.entries.iter().copied().collect());
        let mut long = t.stts.entries.iter();
        let mut long = std::iter::from_fn(|| long.next())
            .flat_map(|e| std::iter::repeat_n(e.sample_delta, e.sample_count as usize));
        let later = t.ctts.iter().flat_map(|c| &c.entries);
        let mut later = later
            .flat_map(|e| std::iter::repeat_n(signed(e.sample_offset), e.sample_count as usize));
        let (mut out, mut time) = (Vec::with_capacity(sizes.len()), 0);
        for (n, at) in chunks.iter().enumerate() {
            let run = t
                .stsc
                .entries
                .iter()
                .rfind(|e| e.first_chunk as usize <= n + 1);
            let mut at = *at;
            for _ in 0..run.context("no chunk runs")?.samples_per_chunk {
                let Some(size) = sizes.get(out.len()) else {
                    break;
                };
                let lasts = long.next().unwrap_or(0);
                out.push(Sample {
                    at,
                    size: *size as usize,
                    shown: time + later.next().unwrap_or(0),
                    long: lasts,
                    key: keys
                        .as_ref()
                        .is_none_or(|k| k.contains(&(out.len() as u32 + 1))),
                });
                at += u64::from(*size);
                time += i64::from(lasts);
            }
        }
        Ok(out)
    }

    /// The pictures of a fragment whose `moof` is at `at`.
    fn fragment(
        moof: &Moof,
        at: u64,
        id: u32,
        out: &mut Vec<Sample>,
        time: &mut i64,
    ) -> Result<()> {
        for traf in moof.traf.iter().filter(|t| t.tfhd.track_id == id) {
            if let Some(tfdt) = &traf.tfdt {
                *time = tfdt.base_media_decode_time as i64;
            }
            let (head, mut from) = (&traf.tfhd, at);
            for run in &traf.trun {
                if let Some(offset) = run.data_offset {
                    from = at.checked_add_signed(offset.into()).context("bad offset")?;
                }
                for s in run.samples.iter() {
                    let size = s.size.or(head.default_sample_size).context("no size")?;
                    let long = s.duration.or(head.default_sample_duration).unwrap_or(0);
                    let flags = s.flags.or(head.default_sample_flags).unwrap_or(0);
                    out.push(Sample {
                        at: from,
                        size: size as usize,
                        shown: *time + signed(s.cts.unwrap_or(0)),
                        long,
                        key: flags & 0x1_0000 == 0,
                    });
                    from += u64::from(size);
                    *time += i64::from(long);
                }
            }
        }
        Ok(())
    }
}
