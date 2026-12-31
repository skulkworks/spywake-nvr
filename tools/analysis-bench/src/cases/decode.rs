//! The decode case: ten paced streams decoded by `VtDecoder`, each on its own thread as the runtime's camera
//! threads do, with every picture dropped as soon as it is out (or after motion detection, in the motion case).

use super::Window;
use super::streams::{self, Paced};
use crate::report::{DecoderCounters, Measured, Source};
use crate::stats::Summary;
use anyhow::{Context, Result};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};
use sw_motion::{Luma, MotionDetector, MotionParams};
use sw_vision::{Decoder, VtDecoder};

/// The decode case, set up.
pub struct DecodeCase {
    streams: Vec<(String, Arc<crate::mp4::Clip>)>,
    motion: bool,
    /// Decoders kept until the case process exits, so their helper processes are still there for the last sample.
    keep: Vec<VtDecoder>,
}

struct StreamOut {
    decoder: VtDecoder,
    counters: DecoderCounters,
    ages: Vec<f64>,
    motion_ms: Vec<f64>,
    decode_ms: Vec<f64>,
}

impl DecodeCase {
    /// Reads the clips.
    pub fn prepare(sources: &[Source], motion: bool) -> Result<DecodeCase> {
        let streams = streams::load(sources)?;
        let keep = streams
            .iter()
            .map(|(_, c)| warmed(c))
            .collect::<Result<_>>()?;
        Ok(DecodeCase {
            streams,
            motion,
            keep,
        })
    }

    /// Decodes for `seconds`.
    pub fn run(&mut self, seconds: f64) -> Result<Measured> {
        let start = Instant::now() + Duration::from_millis(20);
        let end = start + Duration::from_secs_f64(seconds);
        let count = self.streams.len();
        let decoders = std::mem::take(&mut self.keep);
        let handles: Vec<_> = self
            .streams
            .iter()
            .zip(decoders)
            .enumerate()
            .map(|(i, ((label, clip), decoder))| {
                let clip = Arc::clone(clip);
                let label = label.clone();
                let motion = self.motion;
                thread::spawn(move || {
                    decode_stream(i, label, clip, decoder, start, end, count, motion)
                })
            })
            .collect();
        // The threads are running; the window opens when the first picture is due.
        let window = Window::open_at(start);
        let mut ages = Vec::new();
        let mut motion_ms = Vec::new();
        let mut decode_ms = Vec::new();
        let mut decoders = Vec::new();
        let mut first_error = None;
        for h in handles {
            match h.join() {
                Ok(Ok(out)) => {
                    ages.extend(out.ages);
                    motion_ms.extend(out.motion_ms);
                    decode_ms.extend(out.decode_ms);
                    decoders.push(out.counters);
                    self.keep.push(out.decoder);
                }
                Ok(Err(e)) => first_error = first_error.or(Some(e)),
                Err(_) => {
                    first_error = first_error.or(Some(anyhow::anyhow!("a stream thread panicked")))
                }
            }
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        let pictures: u64 = decoders.iter().map(|d| d.pictures).sum();
        let errors: u64 = decoders.iter().map(|d| d.errors).sum();
        // The streams stop at their last unit due before `end`; the window closes at `end` itself.
        super::sleep_until(end);
        let mut m = window.finish();
        if pictures == 0 && errors > 0 {
            m.failure = Some("no picture decoded: the decoder refused every unit".into());
        }
        m.ready_age_ms = Some(Summary::of(&ages));
        m.details = json!({
            "streams": count,
            "pictures": pictures,
            "pictures_per_s": pictures as f64 / m.measured_s,
            "decode_ms_per_picture": Summary::of(&decode_ms),
            "decode_ms_per_camera_per_s": decode_ms.iter().sum::<f64>() / count.max(1) as f64 / m.measured_s,
            "motion": self.motion,
            "motion_ms_per_picture": self.motion.then(|| Summary::of(&motion_ms)),
            "motion_share_of_one_core_pct": self.motion.then(|| 100.0 * motion_ms.iter().sum::<f64>() / 1000.0 / m.measured_s),
        });
        m.decoders = decoders;
        Ok(m)
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_stream(
    index: usize,
    source: String,
    clip: Arc<crate::mp4::Clip>,
    mut decoder: VtDecoder,
    start: Instant,
    end: Instant,
    count: usize,
    motion: bool,
) -> Result<StreamOut> {
    let pool_full = decoder.pool_full_counter();
    let mut detector = if motion {
        Some(MotionDetector::new(MotionParams::default()).context("motion")?)
    } else {
        None
    };
    let mut paced = Paced::new(clip, start, index, count);
    let mut counters = DecoderCounters {
        stream: format!("stream-{}", index + 1),
        source,
        ..DecoderCounters::default()
    };
    let mut ages = Vec::new();
    let mut motion_ms = Vec::new();
    let mut decode_ms = Vec::new();
    while let Some(due) = paced.next(end) {
        let started = Instant::now();
        let decoded = decoder.decode(&due.unit);
        decode_ms.push(streams::ms_since(started));
        match decoded {
            Ok(Some(picture)) => {
                counters.pictures += 1;
                if let Some(d) = &mut detector {
                    let t = Instant::now();
                    let at = picture.at_us();
                    // A motion error (a picture of another size) is counted like a decode error.
                    let ok = picture.with_luma(|data, width, height, stride| {
                        d.update(
                            at,
                            Luma {
                                data,
                                width,
                                height,
                                stride,
                            },
                        )
                        .is_ok()
                    });
                    motion_ms.push(streams::ms_since(t));
                    counters.errors += u64::from(!ok);
                }
                ages.push(streams::ms_since(due.due));
                drop(picture);
            }
            Ok(None) => {}
            Err(_) => counters.errors += 1,
        }
    }
    counters.pool_full_counter = pool_full.load(Ordering::Relaxed);
    Ok(StreamOut {
        decoder,
        counters,
        ages,
        motion_ms,
        decode_ms,
    })
}

/// A decoder that has decoded its clip's first unit (a key picture, dropped at once), so the first picture in the
/// measured window does not pay for making the decoding session: a camera thread in the server decodes a stream
/// that is already running.
pub(super) fn warmed(clip: &crate::mp4::Clip) -> Result<VtDecoder> {
    let mut decoder = VtDecoder::new(None).context("cannot make a decoder")?;
    if let Some(u) = clip.units.first() {
        let unit = sw_media::AccessUnit {
            data: u.data.clone(),
            parameters: Arc::clone(&clip.parameters),
            key: u.key,
            wall_us: 0,
            arrival_us: 0,
            camera_tick: 0,
            sequence: 0,
            nominal_ticks: 0,
        };
        drop(decoder.decode(&unit));
    }
    Ok(decoder)
}
