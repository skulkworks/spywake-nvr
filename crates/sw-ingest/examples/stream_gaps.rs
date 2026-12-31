//! Watch one RTSP path as a camera's main and sub streams through the product's supervisor, and print each stream's
//! gaps in arriving pictures and its state changes as JSON lines. `tests/relay_gap.py` measures reconnects with it.
//!
//! `stream_gaps <rtsp url> <seconds>`
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sw_ingest::{
    AuthState, CameraAuth, Endpoint, Event, Monitor, SoundSwitch, supervise_camera, wall_clock_us,
};
use sw_media::StreamKind;

/// Pictures further apart than this are a gap.
const GAP: Duration = Duration::from_secs(1);

fn say(stream: &str, what: &str, value: impl std::fmt::Display) {
    println!(
        r#"{{"at_us":{},"stream":"{stream}","{what}":{value}}}"#,
        wall_clock_us()
    );
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(url), Some(seconds)) = (args.next(), args.next()) else {
        return Err("usage: stream_gaps <rtsp url> <seconds>".into());
    };
    let url: url::Url = url.parse()?;
    let run = Duration::from_secs(seconds.parse()?);
    let auth = Arc::new(CameraAuth::new(AuthState::default(), |_| true));
    for (name, kind) in [("main", StreamKind::Main), ("sub", StreamKind::Sub)] {
        let monitor = Arc::new(Monitor::default());
        let last = Arc::new(Mutex::new(None::<Instant>));
        let (watched, auth, url) = (monitor.clone(), auth.clone(), url.clone());
        tokio::spawn(async move {
            let endpoint = Endpoint { url, login: None };
            supervise_camera(
                endpoint,
                monitor,
                None,
                &auth,
                kind,
                SoundSwitch::new(false),
                |event| {
                    if let Event::Picture(_) = event {
                        let now = Instant::now();
                        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
                        match last.replace(now) {
                            None => say(name, "first_picture", true),
                            Some(before) if now - before > GAP => {
                                say(name, "gap_s", (now - before).as_secs_f64());
                            }
                            Some(_) => {}
                        }
                    }
                },
            )
            .await;
        });
        tokio::spawn(async move {
            let mut shown = None;
            loop {
                let state = watched.status().state;
                if shown.replace(state) != Some(state) {
                    say(name, "state", format_args!("\"{state:?}\""));
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
    }
    tokio::time::sleep(run).await;
    Ok(())
}
