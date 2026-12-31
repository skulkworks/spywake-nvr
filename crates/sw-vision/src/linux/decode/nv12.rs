//! NV12 pictures in memory: stretching one to the analysis size, and bringing full-range samples to video range.

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

/// Tightly packed NV12: `width × height` bytes of luma, half as many of interleaved chroma. Both sides are even.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Nv12 {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) y: Vec<u8>,
    pub(super) uv: Vec<u8>,
}

impl Nv12 {
    /// A `width`×`height` picture from its two planes one after the other; `None` when the length is not that.
    pub(super) fn from_packed(width: usize, height: usize, mut data: Vec<u8>) -> Option<Self> {
        let luma = width.checked_mul(height)?;
        if data.len() != luma.checked_add(luma / 2)? {
            return None;
        }
        let uv = data.split_off(luma);
        // The chroma's half would stay reserved for as long as the picture lives.
        data.shrink_to_fit();
        Some(Self {
            width,
            height,
            y: data,
            uv,
        })
    }

    /// Full-range samples (0 to 255) to video range (luma 16 to 235, chroma 16 to 240), which every reader of an
    /// analysis picture expects and VideoToolbox gives on the Mac.
    pub(super) fn limit_range(&mut self) {
        for v in &mut self.y {
            *v = (16 + (u32::from(*v) * 219 + 127) / 255) as u8;
        }
        for v in &mut self.uv {
            *v = (16 + (u32::from(*v) * 224 + 127) / 255) as u8;
        }
    }
}

/// Scales on the processor. Keeps its coefficients and buffers between pictures.
pub(super) struct Scaler {
    resizer: Resizer,
    options: ResizeOptions,
}

impl Scaler {
    pub(super) fn new() -> Self {
        Self {
            resizer: Resizer::new(),
            // A triangle as wide as the reduction: every source pixel counts, so 4K does not turn into noise.
            // Two bytes a pixel would be taken for grey and alpha, and the first weighed by the second: these are Cb and Cr.
            options: ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
                .use_alpha(false),
        }
    }

    /// `from` stretched to `to` (width and height, both even).
    pub(super) fn scale(&mut self, from: &Nv12, to: (usize, usize)) -> Result<Nv12, String> {
        let size = (from.width, from.height);
        let half = |(w, h): (usize, usize)| (w / 2, h / 2);
        Ok(Nv12 {
            width: to.0,
            height: to.1,
            y: self.plane(&from.y, size, to, PixelType::U8)?,
            uv: self.plane(&from.uv, half(size), half(to), PixelType::U8x2)?,
        })
    }

    fn plane(
        &mut self,
        data: &[u8],
        from: (usize, usize),
        to: (usize, usize),
        kind: PixelType,
    ) -> Result<Vec<u8>, String> {
        if from == to {
            return Ok(data.to_vec());
        }
        let side = |v: usize| u32::try_from(v).map_err(|_| "picture too large".to_string());
        let source = ImageRef::new(side(from.0)?, side(from.1)?, data, kind)
            .map_err(|e| format!("could not scale the picture: {e}"))?;
        let mut out = Image::new(side(to.0)?, side(to.1)?, kind);
        self.resizer
            .resize(&source, &mut out, &self.options)
            .map_err(|e| format!("could not scale the picture: {e}"))?;
        Ok(out.into_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: usize, height: usize, y: u8, u: u8, v: u8) -> Nv12 {
        Nv12 {
            width,
            height,
            y: vec![y; width * height],
            uv: [u, v].repeat(width * height / 4),
        }
    }

    #[test]
    fn a_flat_picture_stays_flat_whichever_way_it_is_stretched() {
        let to = (640, 360);
        // A sub stream shrunk, a small one enlarged, and one already that size.
        for (w, h) in [(704, 480), (320, 240), (640, 360)] {
            let got = Scaler::new()
                .scale(&picture(w, h, 90, 40, 200), to)
                .unwrap();
            let want = picture(to.0, to.1, 90, 40, 200);
            let near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1);
            assert_eq!((got.y.len(), got.uv.len()), (want.y.len(), want.uv.len()));
            assert!(near(&got.y, &want.y) && near(&got.uv, &want.uv), "{w}x{h}");
        }
    }

    /// Chroma scaled as two planes of their own is the reference: Cr must not change Cb.
    #[test]
    fn a_colour_edge_is_scaled_the_same_for_both_chroma_samples() {
        let (from, to) = ((704, 480), (640, 360));
        let mut picture = picture(from.0, from.1, 90, 200, 3);
        for (i, pair) in picture.uv.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if i % (from.0 / 2) >= 100 {
                *pair = [60, 180];
            }
        }
        let mut scaler = Scaler::new();
        let got = scaler.scale(&picture, to).unwrap().uv;
        for side in 0..2 {
            let every_other =
                |v: &[u8]| v.iter().skip(side).step_by(2).copied().collect::<Vec<_>>();
            let half = |(w, h): (usize, usize)| (w / 2, h / 2);
            let alone = every_other(&picture.uv);
            let want = scaler
                .plane(&alone, half(from), half(to), PixelType::U8)
                .unwrap();
            let near = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= 1;
            assert!(every_other(&got).iter().zip(&want).all(near), "{side}");
        }
    }

    #[test]
    fn full_range_ends_become_the_ends_of_video_range() {
        for (full, limited) in [
            ((0, 0, 255), (16, 16, 240)),
            ((255, 128, 128), (235, 128, 128)),
        ] {
            let mut got = picture(4, 4, full.0, full.1, full.2);
            got.limit_range();
            assert_eq!(got, picture(4, 4, limited.0, limited.1, limited.2));
        }
    }

    #[test]
    fn packed_bytes_of_the_wrong_length_are_refused() {
        assert!(Nv12::from_packed(4, 4, vec![0; 23]).is_none());
        let got = Nv12::from_packed(4, 4, (0..24).collect()).unwrap();
        assert_eq!((got.y.len(), &got.uv[..2]), (16, &[16u8, 17][..]));
    }
}
