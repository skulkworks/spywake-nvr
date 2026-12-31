//! How long the retention estimate takes on a large archive, as one JSON line.
//!
//! cargo run --release -p sw-store --example retention_estimate -- [--cameras 9] [--days 30] [--segment-seconds 60]
//! [--current-days 0] [--keep-days 14] [--dir DIR]
//!
//! Builds an index of `cameras` cameras, main and sub, each recording one segment every `segment-seconds` for `days`
//! days up to now (no media files: the estimate reads only the index). A main segment is 2.5 MB and a sub one 250 kB,
//! so at the default one-minute segments 9 cameras for 60 days stand for about 2.1 TB. It then estimates every
//! stream's maximum age going from `current-days` days (0 for none) to `keep-days` days. With a current age limit the
//! current run deletes footage too, so both of the estimator's scratch tables fill: the 2 TB case with `--days 60
//! --current-days 30 --keep-days 1` puts nearly all of a stream's rows in one or the other.
//!
//! The archive is made in a new temporary directory, removed afterwards, or in `--dir`, kept, which must be empty or
//! hold an index this example filled earlier with the same `--cameras`, `--days` and `--segment-seconds`. That one is
//! estimated as it is, without filling it again, so the peak memory of such a second run (`/usr/bin/time -l`) is the
//! estimate's own.
use std::time::Instant;
use sw_media::{StreamKey, StreamKind};
use sw_store::{Archive, ArchiveReader, Config, Limits, Proposal, initialize};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut cameras = 9u32;
    let mut days = 30i64;
    let mut segment_seconds = 60i64;
    let mut keep_days = 14u64;
    let mut current_days = 0u64;
    let mut dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or("each option takes a value")?;
        match arg.as_str() {
            "--cameras" => cameras = value.parse()?,
            "--days" => days = value.parse()?,
            "--segment-seconds" => segment_seconds = value.parse()?,
            "--keep-days" => keep_days = value.parse()?,
            "--current-days" => current_days = value.parse()?,
            "--dir" => dir = Some(std::path::PathBuf::from(value)),
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    let temporary = match &dir {
        Some(_) => None,
        None => Some(tempfile::tempdir()?),
    };
    let root = dir
        .clone()
        .or_else(|| temporary.as_ref().map(|t| t.path().to_owned()))
        .ok_or("no directory")?;
    let config = Config {
        volume: Some(initialize(&root)?),
        root: root.clone(),
        index: root.join("index.db"),
        quota_bytes: None,
        segment_seconds,
        retention: Default::default(),
        removing: Default::default(),
    };
    let filled = config.index.exists();
    if !filled {
        // Opened and shut once to make the index, then filled directly.
        Archive::open(config.clone())?.shutdown()?;
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1_000_000;
    let length = segment_seconds * 1_000_000;
    let per_stream = days * 86_400 / segment_seconds;
    let started = Instant::now();
    let mut streams = vec![];
    for c in 0..cameras {
        for kind in [StreamKind::Main, StreamKind::Sub] {
            streams.push(StreamKey::new(&format!("camera-{c}"), kind)?);
        }
    }
    if !filled {
        let mut db = rusqlite::Connection::open(&config.index)?;
        let tx = db.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES(?,?,?,0,?,1,?)",
            )?;
            for key in &streams {
                let name = key.to_string();
                let bytes: i64 = if key.kind() == StreamKind::Main {
                    2_500_000
                } else {
                    250_000
                };
                for i in 0..per_stream {
                    let wall = now - (per_stream - i) * length;
                    insert.execute(rusqlite::params![
                        name,
                        format!("{name}/day/{i}.mp4"),
                        wall,
                        bytes,
                        wall + length
                    ])?;
                }
            }
        }
        tx.commit()?;
    }
    let filled_ms = started.elapsed().as_millis();
    let proposals: Vec<Proposal> = streams
        .into_iter()
        .map(|stream| Proposal {
            stream,
            current: Limits {
                age_us: current_days * 86_400_000_000,
                bytes: 0,
            },
            proposed: Limits {
                age_us: keep_days * 86_400_000_000,
                bytes: 0,
            },
        })
        .collect();
    let reader = ArchiveReader::open_read_only(config)?;
    let started = Instant::now();
    let estimate = reader.retention_estimate(&proposals, now)?;
    let estimate_ms = started.elapsed().as_millis();
    let going: u64 = estimate.iter().map(|e| e.segments).sum();
    let index_bytes = std::fs::metadata(root.join("index.db"))?.len();
    println!(
        "{{\"cameras\":{cameras},\"days\":{days},\"segment_seconds\":{segment_seconds},\"current_days\":{current_days},\
         \"keep_days\":{keep_days},\"filled_now\":{},\
         \"segments\":{},\"segments_going\":{going},\"index_bytes\":{index_bytes},\"fill_ms\":{filled_ms},\
         \"estimate_ms\":{estimate_ms}}}",
        !filled,
        per_stream * i64::from(cameras) * 2
    );
    drop(temporary);
    Ok(())
}
