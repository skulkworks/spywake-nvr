//! Analysis pictures in 4:2:0 NV12 layout.

use crate::VisionError;
use std::fmt;
use std::sync::Arc;
use sw_geom::Us;

/// Where a picture's pixels live.
enum Nv12Data {
    /// Planes in memory, tightly packed (stride = width).
    Cpu { y: Vec<u8>, uv: Vec<u8> },
    /// A `CVPixelBuffer` from the VideoToolbox decoder; read under a lock, never copied on the way out of `decode`.
    #[cfg(target_os = "macos")]
    Apple(crate::apple::PixelBuffer),
    /// Planes from the Linux decoder, tightly packed, which may still be in the graphics card's memory.
    #[cfg(target_os = "linux")]
    Decoded(crate::linux::DecodedPicture),
}

/// A 4:2:0 analysis picture (NV12), normally 640×360, with the time of its access unit.
///
/// Pictures are immutable and cheap to clone because the pixel planes live behind an [`Arc`].
/// On macOS a picture from the VideoToolbox decoder holds its `CVPixelBuffer` instead of planes in memory.
#[derive(Clone)]
pub struct Picture {
    at_us: Us,
    sequence: u64,
    width: u16,
    height: u16,
    aspect: f32,
    origin_x: u16,
    origin_y: u16,
    source_width: u16,
    source_height: u16,
    data: Arc<Nv12Data>,
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Picture")
            .field("at_us", &self.at_us)
            .field("sequence", &self.sequence)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("aspect", &self.aspect)
            .field("origin_x", &self.origin_x)
            .field("origin_y", &self.origin_y)
            .field("source_width", &self.source_width)
            .field("source_height", &self.source_height)
            .finish()
    }
}

impl Picture {
    /// Portable constructor used by fakes and tests: `y` is `width×height`, `uv` is `width×height/2`.
    ///
    /// Returns [`VisionError::BadGeometry`] if `width` or `height` is zero or odd, if `aspect` is
    /// not finite or not strictly positive, or if `y` or `uv` does not match the expected byte count.
    pub fn from_nv12(
        at_us: Us,
        sequence: u64,
        width: u16,
        height: u16,
        aspect: f32,
        y: Vec<u8>,
        uv: Vec<u8>,
    ) -> Result<Picture, VisionError> {
        if width == 0
            || height == 0
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || !aspect.is_finite()
            || aspect <= 0.0
        {
            return Err(VisionError::BadGeometry);
        }
        let w = usize::from(width);
        let h = usize::from(height);
        let expected_y = w.checked_mul(h).ok_or(VisionError::BadGeometry)?;
        let expected_uv = w.checked_mul(h / 2).ok_or(VisionError::BadGeometry)?;
        if y.len() != expected_y || uv.len() != expected_uv {
            return Err(VisionError::BadGeometry);
        }
        Ok(Picture {
            at_us,
            sequence,
            width,
            height,
            aspect,
            origin_x: 0,
            origin_y: 0,
            source_width: width,
            source_height: height,
            data: Arc::new(Nv12Data::Cpu { y, uv }),
        })
    }

    /// Wraps a decoded `width`×`height` NV12 pixel buffer without copying it.
    #[cfg(target_os = "macos")]
    pub(crate) fn from_pixel_buffer(
        at_us: Us,
        sequence: u64,
        width: u16,
        height: u16,
        aspect: f32,
        buffer: crate::apple::PixelBuffer,
    ) -> Picture {
        Picture {
            at_us,
            sequence,
            width,
            height,
            aspect,
            origin_x: 0,
            origin_y: 0,
            source_width: width,
            source_height: height,
            data: Arc::new(Nv12Data::Apple(buffer)),
        }
    }

    /// Wraps a picture from the Linux decoder, whose planes are `size` (width, height), without reading it.
    #[cfg(target_os = "linux")]
    pub(crate) fn from_decoded(
        at_us: Us,
        sequence: u64,
        (width, height): (u16, u16),
        aspect: f32,
        planes: crate::linux::DecodedPicture,
    ) -> Picture {
        Picture {
            at_us,
            sequence,
            width,
            height,
            aspect,
            origin_x: 0,
            origin_y: 0,
            source_width: width,
            source_height: height,
            data: Arc::new(Nv12Data::Decoded(planes)),
        }
    }

    /// The pixel buffer of a picture made by the VideoToolbox decoder, for the detector in this crate.
    #[cfg(target_os = "macos")]
    #[cfg_attr(not(test), allow(dead_code))] // The detector is its first user outside tests.
    pub(crate) fn pixel_buffer(&self) -> Option<&crate::apple::PixelBuffer> {
        match &*self.data {
            Nv12Data::Apple(buffer) => Some(buffer),
            Nv12Data::Cpu { .. } => None,
        }
    }

    /// The packed planes of the whole backing picture (the size is [`source_size`](Self::source_size), whatever part of
    /// it this picture is), for the detector in this crate. `None` for an Apple decoder's picture, and for a Linux
    /// decoder's that cannot be read.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[cfg_attr(target_os = "linux", allow(dead_code))] // The Linux detector is its first user there.
    pub(crate) fn cpu_planes(&self) -> Option<(&[u8], &[u8])> {
        match &*self.data {
            Nv12Data::Cpu { y, uv } => Some((y, uv)),
            #[cfg(target_os = "macos")]
            Nv12Data::Apple(_) => None,
            #[cfg(target_os = "linux")]
            Nv12Data::Decoded(picture) => picture.planes(),
        }
    }

    /// Picture timestamp in Unix microseconds (`AccessUnit::wall_us`).
    pub fn at_us(&self) -> Us {
        self.at_us
    }

    /// Monotonic stream sequence number of the source access unit.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Picture width in pixels.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// Picture height in pixels.
    pub fn height(&self) -> u16 {
        self.height
    }

    /// Display aspect ratio (`width / height`).
    pub fn aspect(&self) -> f32 {
        self.aspect
    }

    /// Origin of this picture inside its backing buffer (0, 0 for an uncropped picture).
    pub fn crop_origin(&self) -> (u16, u16) {
        (self.origin_x, self.origin_y)
    }

    /// Width and height of the backing buffer in pixels.
    pub fn source_size(&self) -> (u16, u16) {
        (self.source_width, self.source_height)
    }

    /// Whether this picture is a sub-rectangle of its backing buffer.
    pub fn is_cropped(&self) -> bool {
        self.origin_x != 0
            || self.origin_y != 0
            || self.width != self.source_width
            || self.height != self.source_height
    }

    /// Returns a view of the even-aligned `(x, y, width, height)` sub-rectangle without copying pixels.
    pub fn crop(&self, x: u16, y: u16, width: u16, height: u16) -> Result<Picture, VisionError> {
        if width == 0
            || height == 0
            || !x.is_multiple_of(2)
            || !y.is_multiple_of(2)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err(VisionError::BadGeometry);
        }
        let end_x = u32::from(x) + u32::from(width);
        let end_y = u32::from(y) + u32::from(height);
        if end_x > u32::from(self.width) || end_y > u32::from(self.height) {
            return Err(VisionError::BadGeometry);
        }
        let origin_x = self
            .origin_x
            .checked_add(x)
            .ok_or(VisionError::BadGeometry)?;
        let origin_y = self
            .origin_y
            .checked_add(y)
            .ok_or(VisionError::BadGeometry)?;
        let par = f64::from(self.aspect) * (f64::from(self.height) / f64::from(self.width));
        let aspect = ((f64::from(width) / f64::from(height)) * par) as f32;
        if !aspect.is_finite() || aspect <= 0.0 {
            return Err(VisionError::BadGeometry);
        }
        Ok(Picture {
            at_us: self.at_us,
            sequence: self.sequence,
            width,
            height,
            aspect,
            origin_x,
            origin_y,
            source_width: self.source_width,
            source_height: self.source_height,
            data: Arc::clone(&self.data),
        })
    }

    /// Calls `f` with `(luma, width, height, stride)`; Apple pictures lock their buffer for the call, and the first call
    /// on a full-size picture from the Linux decoder reads it out of the graphics card's memory.
    ///
    /// The luma slice holds `stride × height` bytes. The decoder checks every buffer before returning it, so an Apple
    /// picture can fail to read only if CoreVideo refuses the lock later; such a read gets video-range black rather
    /// than failing, and is counted in `apple::unreadable_reads` on macOS.
    pub fn with_luma<R>(&self, f: impl FnOnce(&[u8], usize, usize, usize) -> R) -> R {
        let width = usize::from(self.width);
        let height = usize::from(self.height);
        match &*self.data {
            Nv12Data::Cpu { y, .. } => self.packed_luma(y, f),
            #[cfg(target_os = "linux")]
            Nv12Data::Decoded(picture) => match picture.planes() {
                Some((y, _)) => self.packed_luma(y, f),
                None => {
                    let black = vec![BLACK_Y; width.saturating_mul(height)];
                    f(&black, width, height, width)
                }
            },
            #[cfg(target_os = "macos")]
            Nv12Data::Apple(buffer) => buffer.read(|planes| {
                let (ox, oy) = (usize::from(self.origin_x), usize::from(self.origin_y));
                if !self.is_cropped() {
                    // Exactly `stride × height` bytes, even when the plane has extra rows below the picture.
                    let luma = planes.and_then(|p| {
                        let len = p.y_stride.checked_mul(height)?;
                        (p.y_stride >= width).then_some(())?;
                        p.y.get(..len).map(|y| (y, p.y_stride))
                    });
                    return match luma {
                        Some((y, stride)) => f(y, width, height, stride),
                        _ => {
                            crate::apple::note_unreadable();
                            f(
                                &vec![BLACK_Y; width.saturating_mul(height)],
                                width,
                                height,
                                width,
                            )
                        }
                    };
                }
                let packed = planes.and_then(|p| pack_rect(p.y, p.y_stride, ox, oy, width, height));
                match packed {
                    Some(y) => f(&y, width, height, width),
                    None => {
                        crate::apple::note_unreadable();
                        f(
                            &vec![BLACK_Y; width.saturating_mul(height)],
                            width,
                            height,
                            width,
                        )
                    }
                }
            }),
        }
    }

    /// [`with_luma`](Self::with_luma) for a packed luma plane of the backing picture.
    fn packed_luma<R>(&self, y: &[u8], f: impl FnOnce(&[u8], usize, usize, usize) -> R) -> R {
        let (width, height) = (usize::from(self.width), usize::from(self.height));
        let (ox, oy) = (usize::from(self.origin_x), usize::from(self.origin_y));
        let src_w = usize::from(self.source_width);
        if ox == 0 && width == src_w {
            let start = oy.saturating_mul(src_w);
            let end = start.saturating_add(height.saturating_mul(src_w));
            if let Some(slice) = y.get(start..end) {
                return f(slice, width, height, src_w);
            }
        }
        let packed = pack_rect(y, src_w, ox, oy, width, height)
            .unwrap_or_else(|| vec![0; width.saturating_mul(height)]);
        f(&packed, width, height, width)
    }

    /// [`to_nv12`](Self::to_nv12) for the packed planes of the backing picture.
    fn packed_nv12(&self, y: &[u8], uv: &[u8]) -> (Vec<u8>, Vec<u8>) {
        if !self.is_cropped() {
            return (y.to_vec(), uv.to_vec());
        }
        let (width, height) = (usize::from(self.width), usize::from(self.height));
        let (ox, oy) = (usize::from(self.origin_x), usize::from(self.origin_y));
        let src_w = usize::from(self.source_width);
        let cy = pack_rect(y, src_w, ox, oy, width, height)
            .unwrap_or_else(|| vec![0; width.saturating_mul(height)]);
        let cuv = pack_rect(uv, src_w, ox, oy / 2, width, height / 2)
            .unwrap_or_else(|| vec![128; width.saturating_mul(height / 2)]);
        (cy, cuv)
    }

    /// Copies the picture into planar NV12 bytes (`y`, interleaved `uv`) for portable encoders.
    ///
    /// The planes are tightly packed: `width × height` and `width × height / 2` bytes, whatever the source stride. An
    /// Apple picture whose buffer cannot be read gives black planes, counted as in [`with_luma`](Self::with_luma).
    pub fn to_nv12(&self) -> (Vec<u8>, Vec<u8>) {
        let width = usize::from(self.width);
        let height = usize::from(self.height);
        match &*self.data {
            Nv12Data::Cpu { y, uv } => self.packed_nv12(y, uv),
            #[cfg(target_os = "linux")]
            Nv12Data::Decoded(picture) => match picture.planes() {
                Some((y, uv)) => self.packed_nv12(y, uv),
                None => (
                    vec![BLACK_Y; width.saturating_mul(height)],
                    vec![NEUTRAL_UV; width.saturating_mul(height / 2)],
                ),
            },
            #[cfg(target_os = "macos")]
            Nv12Data::Apple(buffer) => buffer
                .read(|planes| {
                    let p = planes?;
                    let (ox, oy) = (usize::from(self.origin_x), usize::from(self.origin_y));
                    Some((
                        pack_rect(p.y, p.y_stride, ox, oy, width, height)?,
                        pack_rect(p.uv, p.uv_stride, ox, oy / 2, width, height / 2)?,
                    ))
                })
                .unwrap_or_else(|| {
                    crate::apple::note_unreadable();
                    (
                        vec![BLACK_Y; width.saturating_mul(height)],
                        vec![NEUTRAL_UV; width.saturating_mul(height / 2)],
                    )
                }),
        }
    }
}

/// Video-range black luma and neutral chroma, used for a decoder's picture that cannot be read.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const BLACK_Y: u8 = 16;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const NEUTRAL_UV: u8 = 128;

/// Copies a `width`×`rows` rectangle starting at byte column `ox` and row `oy` from a `stride`-strided plane.
fn pack_rect(
    plane: &[u8],
    stride: usize,
    ox: usize,
    oy: usize,
    width: usize,
    rows: usize,
) -> Option<Vec<u8>> {
    if ox.checked_add(width)? > stride {
        return None;
    }
    let mut out = Vec::with_capacity(width.checked_mul(rows)?);
    for row in 0..rows {
        let at = oy.checked_add(row)?.checked_mul(stride)?.checked_add(ox)?;
        out.extend_from_slice(plane.get(at..at.checked_add(width)?)?);
    }
    Some(out)
}

// Pictures cross threads (decoder to detector to still encoder) and are cloned freely.
const _: fn() = || {
    fn check<T: Send + Sync + Clone>() {}
    check::<Picture>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_nv12_rejects_bad_dimensions_and_aspect() {
        // Zero dimensions
        assert_eq!(
            Picture::from_nv12(0, 0, 0, 2, 1.0, vec![], vec![]).unwrap_err(),
            VisionError::BadGeometry
        );
        assert_eq!(
            Picture::from_nv12(0, 0, 2, 0, 1.0, vec![], vec![]).unwrap_err(),
            VisionError::BadGeometry
        );
        // Odd dimensions
        assert_eq!(
            Picture::from_nv12(0, 0, 3, 2, 1.5, vec![0; 6], vec![0; 3]).unwrap_err(),
            VisionError::BadGeometry
        );
        assert_eq!(
            Picture::from_nv12(0, 0, 2, 3, 2.0 / 3.0, vec![0; 6], vec![0; 2]).unwrap_err(),
            VisionError::BadGeometry
        );
        // Bad aspect ratios
        for bad_aspect in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                Picture::from_nv12(0, 0, 4, 4, bad_aspect, vec![0; 16], vec![0; 8]).unwrap_err(),
                VisionError::BadGeometry
            );
        }
        // Wrong luma length
        assert_eq!(
            Picture::from_nv12(0, 0, 4, 4, 1.0, vec![0; 15], vec![0; 8]).unwrap_err(),
            VisionError::BadGeometry
        );
        // Oversized UV length
        assert_eq!(
            Picture::from_nv12(0, 0, 4, 4, 1.0, vec![0; 16], vec![0; 9]).unwrap_err(),
            VisionError::BadGeometry
        );
    }

    #[test]
    fn accessors_clone_and_nv12_roundtrip() {
        let y: Vec<u8> = (0..16).collect();
        let uv: Vec<u8> = (100..108).collect();
        let pic = Picture::from_nv12(42_000, 7, 4, 4, 1.25, y.clone(), uv.clone()).unwrap();
        assert_eq!(pic.at_us(), 42_000);
        assert_eq!(pic.sequence(), 7);
        assert_eq!(pic.width(), 4);
        assert_eq!(pic.height(), 4);
        assert_eq!(pic.aspect(), 1.25);

        let cloned = pic.clone();
        let orig_ptr = pic.with_luma(|buf, _, _, _| buf.as_ptr());
        let clone_ptr = cloned.with_luma(|buf, _, _, _| buf.as_ptr());
        assert_eq!(orig_ptr, clone_ptr);

        assert_eq!(pic.to_nv12(), (y, uv));
    }

    #[test]
    fn crop_validates_geometry_shares_backing_and_reads_exact_pixels() {
        let (w, h) = (16usize, 12usize);
        let mut y = vec![0u8; w * h];
        for row in 0..h {
            for col in 0..w {
                y[row * w + col] = (row * 16 + col) as u8;
            }
        }
        let mut uv = vec![0u8; w * (h / 2)];
        for row in 0..h / 2 {
            for col in 0..w {
                uv[row * w + col] = (100 + row * 16 + col) as u8;
            }
        }
        let pic = Picture::from_nv12(500, 3, w as u16, h as u16, 16.0 / 9.0, y, uv).unwrap();

        // Reject odd coordinates, zero size, or out-of-bounds crop.
        for bad in [
            (1, 0, 4, 4),
            (0, 1, 4, 4),
            (0, 0, 3, 4),
            (0, 0, 0, 4),
            (14, 0, 4, 4),
            (0, 10, 4, 4),
        ] {
            assert_eq!(
                pic.crop(bad.0, bad.1, bad.2, bad.3).unwrap_err(),
                VisionError::BadGeometry,
                "{bad:?}"
            );
        }

        let crop = pic.crop(4, 2, 6, 4).unwrap();
        assert_eq!((crop.width(), crop.height()), (6, 4));
        assert_eq!(crop.crop_origin(), (4, 2));
        assert_eq!(crop.source_size(), (16, 12));
        assert_eq!((crop.at_us(), crop.sequence()), (500, 3));
        // Pixel aspect ratio is (16/9) / (16/12) = 4/3, so 6x4 crop has display aspect (6/4)*(4/3) = 2.0.
        assert!((crop.aspect() - 2.0).abs() < 1e-6);
        // Zero-copy backing share.
        assert!(Arc::ptr_eq(&pic.data, &crop.data));

        let (cy, cuv) = crop.to_nv12();
        let mut want_y = Vec::new();
        for row in 2..6 {
            for col in 4..10 {
                want_y.push((row * 16 + col) as u8);
            }
        }
        let mut want_uv = Vec::new();
        for row in 1..3 {
            for col in 4..10 {
                want_uv.push((100 + row * 16 + col) as u8);
            }
        }
        assert_eq!(cy, want_y);
        assert_eq!(cuv, want_uv);

        crop.with_luma(|buf, cw, ch, stride| {
            assert_eq!((cw, ch), (6, 4));
            assert_eq!(buf.len(), stride * ch);
            for row in 0..ch {
                assert_eq!(
                    &buf[row * stride..row * stride + cw],
                    &want_y[row * cw..(row + 1) * cw]
                );
            }
        });
    }
}
