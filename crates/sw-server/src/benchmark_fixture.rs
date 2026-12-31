//! Opt-in private test producer for measuring a real writer beside attached network clients.
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use sw_media::{AccessUnit, Parameters, StreamKey, StreamKind, UnitSink};
use sw_store::Archive;

pub(crate) fn peer(archive: &mut Archive, root: &Path) -> Result<Vec<f64>> {
    let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
    let at = init
        .windows(4)
        .rposition(|x| x == b"avc1")
        .context("missing fixture entry")?
        - 4;
    let len = u32::from_be_bytes(init[at..at + 4].try_into()?) as usize;
    let p = Arc::new(Parameters {
        codec: sw_media::Codec::H264,
        width: 640,
        height: 360,
        sample_entry: init[at..at + len].to_vec().into(),
    });
    let mut timings = vec![];
    for i in 0..9 {
        let key = StreamKey::new(&format!("benchmark-peer-{i}"), StreamKind::Main)?;
        let w = archive.writer(&key, false)?;
        let unit = |seq: u64| AccessUnit {
            data: seq.to_be_bytes().to_vec().into(),
            parameters: p.clone(),
            key: seq == 0,
            wall_us: 1_000_000 + seq as i64 * 50_000,
            arrival_us: 1_000_000 + seq as i64 * 50_000,
            camera_tick: seq as i64 * 4500,
            sequence: seq + 1,
            nominal_ticks: 4500,
        };
        for seq in 0..=20 {
            w.push(unit(seq))?;
        }
        let file = root
            .join(key.to_string())
            .join("1970-01-01/1000000_0~s1.mp4");
        let wait = Instant::now();
        while !file.metadata().is_ok_and(|m| m.len() > 700)
            || archive.reader().keyframe_before(&key, 3_000_000)?.is_none()
        {
            ensure!(
                wait.elapsed() < Duration::from_secs(5),
                "fixture append did not start"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let before = file.metadata()?.len();
        let at = Instant::now();
        w.push(unit(21))?;
        while file.metadata()?.len() == before {
            ensure!(
                at.elapsed() < Duration::from_secs(5),
                "fixture append did not finish"
            );
            std::thread::yield_now();
        }
        timings.push(at.elapsed().as_secs_f64() * 1000.);
        archive.close_writer(&key)?;
    }
    Ok(timings)
}
