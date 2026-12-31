//! What asking cameras for their sound costs with nobody listening: connects to one RTSP path as so many cameras, main and
//! sub each, all at once, and prints one JSON line. `tests/sound_cost.py` runs it both ways and compares.
//!
//! `sound_cost <rtsp url> <cameras> <seconds> <off|live>`
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sw_ingest::{
    AuthState, CameraAuth, Endpoint, Event, Monitor, SoundItem, SoundSwitch, supervise_camera,
};
use sw_media::StreamKind;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [url, cameras, seconds, mode] = &args[..] else {
        return Err("usage: sound_cost <rtsp url> <cameras> <seconds> <off|live>".into());
    };
    let url: url::Url = url.parse()?;
    let first = Arc::new(Mutex::new(vec![]));
    let picture_bytes = Arc::new(Mutex::new(0));
    let start = Instant::now();
    let mut switches = vec![];
    for _ in 0..cameras.parse()? {
        let auth = Arc::new(CameraAuth::new(AuthState::default(), |_| true));
        for kind in [StreamKind::Main, StreamKind::Sub] {
            let switch = SoundSwitch::new(mode == "live");
            switches.push(switch.clone());
            let (auth, url) = (auth.clone(), url.clone());
            let (first, picture_bytes) = (first.clone(), picture_bytes.clone());
            tokio::spawn(async move {
                let endpoint = Endpoint { url, login: None };
                let mut seen = false;
                let emit = |event| {
                    if let Event::Picture(picture) = event {
                        *picture_bytes.lock().unwrap_or_else(|e| e.into_inner()) +=
                            picture.data.len();
                        if !std::mem::replace(&mut seen, true) {
                            let mut first = first.lock().unwrap_or_else(|e| e.into_inner());
                            first.push(start.elapsed().as_secs_f64() * 1000.);
                        }
                    }
                };
                let monitor = Arc::new(Monitor::default());
                supervise_camera(endpoint, monitor, None, &auth, kind, switch, emit).await;
            });
        }
    }
    // One listener on one stream, to tell how much sound there is; the others are what a server has with nobody listening.
    let mut bus = switches[0].bus().subscribe();
    let (mut blocks, mut bytes) = (0, 0);
    let end = tokio::time::Instant::now() + Duration::from_secs(seconds.parse()?);
    while let Ok(Some(item)) = tokio::time::timeout_at(end, bus.next()).await {
        if let SoundItem::Block(unit) = item {
            (blocks, bytes) = (blocks + 1, bytes + unit.data.len());
        }
    }
    let mut first = first.lock().unwrap_or_else(|e| e.into_inner()).clone();
    first.sort_by(f64::total_cmp);
    let picture_bytes = *picture_bytes.lock().unwrap_or_else(|e| e.into_inner());
    println!(
        r#"{{"streams":{},"with_picture":{},"first_picture_ms":{first:?},"sound_blocks":{blocks},"sound_bytes":{bytes},"picture_bytes":{picture_bytes}}}"#,
        switches.len(),
        first.len(),
    );
    Ok(())
}
