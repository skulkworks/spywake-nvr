//! The VideoToolbox decoder and scaler, and the Core ML detector with its Metal letterbox (macOS only).
//!
//! [`CoreMlDetector`] runs a model package on the GPU or the Neural Engine: `gpu.rs` letterboxes a picture into the
//! model's square BGRA input with Metal, `coreml.rs` runs the model and decodes its outputs.
//!
//! [`VtDecoder`] turns H.264 and HEVC access units from `sw-media` into analysis [`Picture`]s: VideoToolbox decodes
//! each unit synchronously on the hardware decoder to video-range NV12 (`420v`), stretching the whole coded picture to
//! 640 pixels wide at the camera's display aspect (640×360 for 16:9) on its way out. For a camera with tiles it comes
//! out at the coded size, and a pixel transfer session makes the 640-wide one from it: the same picture, for three
//! times the CPU. Pictures keep their `CVPixelBuffer`; nothing is copied on the CPU on the way out of
//! [`Decoder::decode`].
//!
//! [`make_playable`] makes a recording over into H.264 that every browser plays, with the hardware's decoder and encoder.

mod coreml;
mod enhance;
mod gpu;
mod group;
mod playable;
mod search;
mod vt;
mod vt_encode;

#[cfg(test)]
mod coreml_tests;
#[cfg(test)]
mod detector_tests;
#[cfg(test)]
mod encode;
#[cfg(test)]
mod group_tests;
#[cfg(test)]
mod letterbox_tests;
#[cfg(test)]
mod playable_tests;
// Linux's letterbox, compiled here to be held against the kernel.
#[cfg(test)]
#[path = "../linux/detect/letterbox.rs"]
mod processor_letterbox;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod webp_tests;

pub use coreml::{CoreMlDetector, has_neural_engine};
pub use enhance::{EnhanceModel, Photo};
pub use group::{decode_group, decode_group_until};
pub use playable::{can_make_playable, make_playable};
pub(crate) use search::{PictureModel, WordsModel};
pub(crate) use vt::PixelBuffer;

use crate::{Decoder, Picture, VisionError, stream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use sw_media::{AccessUnit, Parameters};

/// Reads of an Apple picture that found its buffer unreadable and returned the black fallback, in this process.
static UNREADABLE_READS: AtomicU64 = AtomicU64::new(0);

/// Count, across the whole process, of `Picture::with_luma` and `Picture::to_nv12` calls on decoder pictures that
/// could not lock the buffer and returned video-range black instead. `decode` checks every buffer before returning
/// it, so this stays 0 unless CoreVideo refuses a lock later; the runtime reports it in health.
pub fn unreadable_reads() -> u64 {
    UNREADABLE_READS.load(Ordering::Relaxed)
}

/// Counts one read that returned the black fallback.
pub(crate) fn note_unreadable() {
    UNREADABLE_READS.fetch_add(1, Ordering::Relaxed);
}

/// Width of every analysis picture.
pub const OUTPUT_WIDTH: u16 = 640;

/// Display aspect used when analysis settings give none: the 640×480 and 704×480 sub streams of the cameras this
/// was built for carry a 16:9 picture without declaring a pixel aspect.
pub const DEFAULT_ASPECT: f32 = 16.0 / 9.0;

/// Smallest and largest display aspect accepted, which keeps the picture height between 160 and 1280.
const ASPECTS: std::ops::RangeInclusive<f32> = 0.5..=4.0;

/// Decodes H.264 and HEVC access units with VideoToolbox into 640-wide NV12 analysis pictures.
///
/// States: after construction, after [`Decoder::reset`], after a change of parameters and after a failed decode,
/// every unit up to the next key unit returns [`VisionError::NeedKey`] and is not decoded. A stream that reorders
/// pictures returns [`VisionError::Reordered`] for every unit until its parameters change. A codec or configuration
/// VideoToolbox refuses returns [`VisionError::Unsupported`]; a unit it cannot decode returns [`VisionError::Failed`].
///
/// For H.264 the first B slice decides that a stream reorders, so a few pictures may be returned before `Reordered`;
/// HEVC streams are refused at their first key unit, from the sequence parameter set.
///
/// A decoder has at most 8 pictures alive at once, scaled or passed through at the coded size. A picture is alive
/// from when `decode` returns it until its last clone is dropped. When 8 are alive, `decode` still decodes the unit
/// (so later pictures stay correct), releases the decoded buffer at once, returns `Ok(None)` and adds one to the
/// [`pool_full_counter`](Self::pool_full_counter).
pub struct VtDecoder {
    height: u16,
    aspect: f32,
    scaler: vt::Scaler,
    state: State,
    /// The last parameters found to reorder, kept across `reset` so their next key unit is refused at once.
    reordering: Option<Arc<Parameters>>,
    pool_full: Arc<AtomicU64>,
    /// Held by every live picture of this decoder; its count less one is the number alive.
    live: Arc<()>,
}

enum State {
    NeedKey,
    Reordered(Arc<Parameters>),
    Decoding(Active),
}

struct Active {
    parameters: Arc<Parameters>,
    session: vt::DecodeSession,
    /// The session's pictures come out at the coded size, for tiles; otherwise at the analysis size.
    native: bool,
    nal_len: usize,
}

impl VtDecoder {
    /// Makes a decoder whose pictures are 640 wide at `display_aspect` (width / height), 16:9 when `None`.
    ///
    /// The height is `640 / display_aspect` rounded to an even number: 360 for 16:9, 480 for 4:3. Returns
    /// [`VisionError::BadGeometry`] for an aspect that is not finite or is outside 0.5 to 4.0, and
    /// [`VisionError::Unsupported`] if the scaler cannot be made.
    pub fn new(display_aspect: Option<f32>) -> Result<Self, VisionError> {
        let aspect = display_aspect.unwrap_or(DEFAULT_ASPECT);
        if !aspect.is_finite() || !ASPECTS.contains(&aspect) {
            return Err(VisionError::BadGeometry);
        }
        // Within ASPECTS the value is between 80 and 640, so the conversion cannot truncate.
        let half = (f32::from(OUTPUT_WIDTH) / aspect / 2.0).round() as u16;
        let height = half.saturating_mul(2);
        let scaler = vt::Scaler::new(OUTPUT_WIDTH, height).map_err(VisionError::Unsupported)?;
        Ok(Self {
            height,
            aspect,
            scaler,
            state: State::NeedKey,
            reordering: None,
            pool_full: Arc::new(AtomicU64::new(0)),
            live: Arc::new(()),
        })
    }

    /// Height of the pictures this decoder makes.
    pub fn output_height(&self) -> u16 {
        self.height
    }

    /// Count of units decoded but not output because 8 pictures of this decoder were alive. The counter is shared, so it can
    /// still be read after the decoder is boxed as a `dyn Decoder`; read it with `load(Ordering::Relaxed)`.
    pub fn pool_full_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.pool_full)
    }

    /// Starts decoding at a key unit with new parameters.
    fn start(&mut self, parameters: &Arc<Parameters>, native: bool) -> Result<(), VisionError> {
        if self
            .reordering
            .as_ref()
            .is_some_and(|known| same(known, parameters))
        {
            self.state = State::Reordered(Arc::clone(parameters));
            return Err(VisionError::Reordered);
        }
        let config = stream::stream_config(parameters)
            .map_err(|e| VisionError::Unsupported(e.to_string()))?;
        if config.reorders {
            self.reordering = Some(Arc::clone(parameters));
            self.state = State::Reordered(Arc::clone(parameters));
            return Err(VisionError::Reordered);
        }
        let session = vt::DecodeSession::new(
            parameters.codec,
            parameters.width,
            parameters.height,
            config.record,
            (!native).then_some((OUTPUT_WIDTH, self.height)),
        )
        .map_err(VisionError::Unsupported)?;
        self.state = State::Decoding(Active {
            parameters: Arc::clone(parameters),
            session,
            native,
            nal_len: config.nal_len,
        });
        Ok(())
    }
}

/// True if two units share their parameters: the same `Arc`, or equal contents.
fn same(a: &Arc<Parameters>, b: &Arc<Parameters>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

impl Decoder for VtDecoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, VisionError> {
        let result = self.decode_unit(unit, false).map(|o| o.map(|(p, _)| p));
        // The one place a failure sends the decoder back to waiting for a key: every `Failed` and `Unsupported` that
        // `decode_unit` returns, from wherever in it, passes here.
        if matches!(
            result,
            Err(VisionError::Failed(_) | VisionError::Unsupported(_))
        ) {
            self.state = State::NeedKey;
        }
        result
    }

    fn decode_with_native(
        &mut self,
        unit: &AccessUnit,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        let result = self.decode_unit(unit, true);
        if matches!(
            result,
            Err(VisionError::Failed(_) | VisionError::Unsupported(_))
        ) {
            self.state = State::NeedKey;
        }
        result
    }

    fn reset(&mut self) {
        self.state = State::NeedKey;
    }
}

impl VtDecoder {
    /// Decodes one unit. Failures need not reset the state: [`Decoder::decode`] does that for all of them.
    fn decode_unit(
        &mut self,
        unit: &AccessUnit,
        keep_native: bool,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        let changed = match &self.state {
            State::NeedKey => true,
            State::Reordered(p) => !same(p, &unit.parameters),
            // Turning tiles on or off takes effect at a key, so no picture is lost to it.
            State::Decoding(active) => {
                !same(&active.parameters, &unit.parameters)
                    || unit.key && active.native != keep_native
            }
        };
        if changed {
            self.state = State::NeedKey;
            if !unit.key {
                return Err(VisionError::NeedKey);
            }
            self.start(&unit.parameters, keep_native)?;
        }
        let active = match &mut self.state {
            State::Decoding(active) => active,
            State::Reordered(_) => return Err(VisionError::Reordered),
            State::NeedKey => return Err(VisionError::NeedKey),
        };
        let b_slice = stream::scan_unit(&unit.data, active.nal_len, unit.parameters.codec)
            .map_err(|reason| VisionError::Failed(reason.to_string()))?;
        if b_slice {
            // H.264 parameter sets need not say whether a stream reorders, so the first B slice decides.
            self.reordering = Some(Arc::clone(&unit.parameters));
            self.state = State::Reordered(Arc::clone(&unit.parameters));
            return Err(VisionError::Reordered);
        }
        let frame = active
            .session
            .decode(&unit.data)
            .map_err(VisionError::Failed)?;
        if !frame.is_420v() {
            return Err(VisionError::Unsupported(
                "decoder output is not 420v NV12".to_string(),
            ));
        }
        // Pictures are made only here, on the decoding thread, so the count cannot rise between this check and the
        // new picture; pictures dropped on other threads can only lower it.
        if Arc::strong_count(&self.live).saturating_sub(1) >= vt::POOL_SIZE {
            drop(frame);
            self.pool_full.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        let keep_native = keep_native && active.native;
        let (buffer, native_buf) = if keep_native {
            match self.scaler.scale_ref(&frame).map_err(VisionError::Failed)? {
                vt::Scaled::Picture(buffer) => (buffer, Some(frame)),
                vt::Scaled::Same => (frame, None),
                vt::Scaled::PoolFull => {
                    drop(frame);
                    self.pool_full.fetch_add(1, Ordering::Relaxed);
                    return Ok(None);
                }
            }
        } else {
            match self.scaler.scale(frame).map_err(VisionError::Failed)? {
                vt::Scaled::Picture(buffer) => (buffer, None),
                vt::Scaled::Same => {
                    return Err(VisionError::Failed(
                        "scaler returned Same on consuming scale".to_string(),
                    ));
                }
                vt::Scaled::PoolFull => {
                    self.pool_full.fetch_add(1, Ordering::Relaxed);
                    return Ok(None);
                }
            }
        };
        if (buffer.width(), buffer.height())
            != (usize::from(OUTPUT_WIDTH), usize::from(self.height))
        {
            return Err(VisionError::Failed(
                "scaled picture has the wrong size".to_string(),
            ));
        }
        // Everything `with_luma` and `to_nv12` rely on, checked once here so that they cannot meet a bad buffer.
        let figures = buffer
            .figures()
            .ok_or_else(|| VisionError::Failed("picture buffer cannot be locked".to_string()))?;
        vt::check_figures(
            &figures,
            usize::from(OUTPUT_WIDTH),
            usize::from(self.height),
        )
        .map_err(|reason| VisionError::Failed(reason.to_string()))?;
        let scaled = Picture::from_pixel_buffer(
            unit.wall_us,
            unit.sequence,
            OUTPUT_WIDTH,
            self.height,
            self.aspect,
            buffer.hold(Arc::clone(&self.live)),
        );
        let native = if !keep_native {
            None
        } else if let Some(native_buf) = native_buf {
            let nw = native_buf.width();
            let nh = native_buf.height();
            let native_ok = u16::try_from(nw)
                .ok()
                .zip(u16::try_from(nh).ok())
                .filter(|&(w, h)| w >= 2 && h >= 2 && w.is_multiple_of(2) && h.is_multiple_of(2));
            match native_ok {
                Some((w, h)) => {
                    let nf = native_buf.figures().ok_or_else(|| {
                        VisionError::Failed("native picture buffer cannot be locked".to_string())
                    })?;
                    vt::check_figures(&nf, nw, nh)
                        .map_err(|reason| VisionError::Failed(reason.to_string()))?;
                    Some(Picture::from_pixel_buffer(
                        unit.wall_us,
                        unit.sequence,
                        w,
                        h,
                        self.aspect,
                        native_buf,
                    ))
                }
                None => None,
            }
        } else {
            // Coded size already matched the analysis size: reuse the same buffer without copying.
            Some(scaled.clone())
        };
        Ok(Some((scaled, native)))
    }
}
