//! The WebP still encoder: scales an analysis picture on the CPU and encodes it with libwebp (portable code).
//!
//! The picture's NV12 planes go to libwebp as they are, as 4:2:0 Y, U and V planes, without a round trip through
//! RGB: WebP's lossy format is itself video-range 4:2:0 Y'CbCr, decoded with the BT.601 matrix, which is the matrix
//! the detector reads analysis pictures with. Each plane is scaled with an area-average filter ([`scale`]), which
//! copies exactly at 1:1 and takes the mean of each 2×2 block at 2:1 (640 to 320 wide).

mod libwebp;
mod png;
mod scale;

pub(crate) use libwebp::{decode_rgb, info};
pub use png::webp_to_png;

#[cfg(test)]
mod tests;

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod measure;

use crate::{Picture, Still, StillEncoder, VisionError};
use std::ffi::c_int;

/// libwebp's compression effort (0 fastest to 6 smallest).
const METHOD: c_int = 4;

/// libwebp's limit on either side of a picture.
const MAX_SIDE: u16 = 16383;

/// Media type of every still this encoder makes.
const MEDIA_TYPE: &str = "image/webp";

/// Encodes analysis pictures as lossy WebP stills with libwebp, scaling them on the CPU.
///
/// `encode` scales the picture to the requested width (the height follows the picture's display aspect, rounded to
/// an even number of at least 2, as [`FakeEncoder`](crate::fake::FakeEncoder) computes it) and encodes it at the
/// requested quality, on the calling thread; it blocks for a few milliseconds, so the server calls it on its image
/// thread. It reads the picture's pixels once, at the start, and keeps nothing of the picture afterwards.
///
/// Errors: [`VisionError::BadGeometry`] for a width of 0, or an output wider or taller than the picture (stills are
/// never enlarged); [`VisionError::Unsupported`] for a quality above 100 or a side above libwebp's 16383;
/// [`VisionError::Failed`] if libwebp fails. The same picture, width and quality always give the same bytes, from
/// any instance.
#[derive(Clone, Debug)]
pub struct WebpEncoder {
    method: c_int,
}

impl WebpEncoder {
    /// Makes an encoder. It holds no picture and no libwebp state between calls.
    pub fn new() -> WebpEncoder {
        WebpEncoder { method: METHOD }
    }
}

impl Default for WebpEncoder {
    fn default() -> Self {
        WebpEncoder::new()
    }
}

impl StillEncoder for WebpEncoder {
    fn encode(&mut self, picture: &Picture, width: u16, quality: u8) -> Result<Still, VisionError> {
        if width == 0 {
            return Err(VisionError::BadGeometry);
        }
        if quality > 100 {
            return Err(VisionError::Unsupported(format!(
                "quality {quality} exceeds 100"
            )));
        }
        let height = still_height(width, picture.aspect())?;
        if width > picture.width() || height > picture.height() {
            return Err(VisionError::BadGeometry);
        }
        if width > MAX_SIDE || height > MAX_SIDE {
            return Err(VisionError::Unsupported(format!(
                "WebP sides are at most {MAX_SIDE} pixels"
            )));
        }
        let mut planes = scaled_planes(picture, width, height)?;
        let bytes = libwebp::encode(&mut planes, f32::from(quality), self.method)
            .map_err(VisionError::Failed)?;
        Ok(Still {
            width,
            height,
            media_type: MEDIA_TYPE,
            bytes,
        })
    }
}

/// The height of a still `width` wide at `aspect`: `width / aspect` rounded to the nearest even number, at least 2.
fn still_height(width: u16, aspect: f32) -> Result<u16, VisionError> {
    let pairs = (f64::from(width) / f64::from(aspect) / 2.0).round();
    if !pairs.is_finite() || pairs > f64::from(u16::MAX / 2) {
        return Err(VisionError::BadGeometry);
    }
    // `pairs` is finite and between 0 and u16::MAX / 2 here, so the conversion cannot truncate.
    (pairs.max(1.0) as u16)
        .checked_mul(2)
        .ok_or(VisionError::BadGeometry)
}

/// Copies the picture's planes out (for a decoder picture, under the buffer's lock, which is released before
/// encoding) and scales them to `width`×`height`: luma directly, chroma after splitting NV12's interleaved CbCr
/// into U and V.
fn scaled_planes(
    picture: &Picture,
    width: u16,
    height: u16,
) -> Result<libwebp::Yuv420, VisionError> {
    let (src_w, src_h) = (usize::from(picture.width()), usize::from(picture.height()));
    let (dst_w, dst_h) = (usize::from(width), usize::from(height));
    let (y, uv) = picture.to_nv12();
    let (u, v) = split_chroma(&uv);
    let (src_cw, src_ch) = (src_w / 2, src_h / 2);
    let (dst_cw, dst_ch) = (dst_w.div_ceil(2), dst_h / 2);
    let scale = |plane: &[u8], sw, sh, dw, dh| {
        scale::scale_plane(plane, sw, sh, dw, dh).ok_or(VisionError::BadGeometry)
    };
    Ok(libwebp::Yuv420 {
        width: dst_w,
        height: dst_h,
        y: scale(&y, src_w, src_h, dst_w, dst_h)?,
        u: scale(&u, src_cw, src_ch, dst_cw, dst_ch)?,
        v: scale(&v, src_cw, src_ch, dst_cw, dst_ch)?,
    })
}

/// Splits NV12's interleaved chroma (Cb, Cr, Cb, Cr, …) into a Cb (U) plane and a Cr (V) plane.
fn split_chroma(uv: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let pairs = uv.as_chunks::<2>().0;
    (
        pairs.iter().map(|&[cb, _]| cb).collect(),
        pairs.iter().map(|&[_, cr]| cr).collect(),
    )
}
