//! Deterministic fake decoder, detector, and still encoder for tests and downstream crates.

use super::{
    Decoder, Detector, ModelInfo, Picture, RawDetection, Still, StillEncoder, VisionError,
};
use std::time::Duration;
use sw_geom::Us;

type PaintFn = Box<dyn FnMut(Us, &mut [u8]) + Send>;
type PictureScriptFn = Box<dyn FnMut(&Picture) -> Result<Vec<RawDetection>, VisionError> + Send>;

/// Turns every access unit into a picture whose luma is produced by `paint(at_us, &mut y)`.
///
/// The luma buffer is zeroed before `paint` is called, chroma (`uv`) is filled with neutral `128`,
/// and the picture aspect ratio is `width / height`. `FakeDecoder` never returns
/// [`VisionError::NeedKey`], even on non-key access units, and [`Decoder::reset`] is a no-op.
/// If `width` or `height` is zero or odd, [`Decoder::decode`] returns [`VisionError::BadGeometry`].
pub struct FakeDecoder {
    width: u16,
    height: u16,
    paint: PaintFn,
    native: Option<(u16, u16, PaintFn)>,
}

impl FakeDecoder {
    /// Creates a fake decoder producing `width×height` NV12 pictures painted by `paint`.
    #[allow(clippy::type_complexity)]
    pub fn new(
        width: u16,
        height: u16,
        paint: Box<dyn FnMut(Us, &mut [u8]) + Send>,
    ) -> FakeDecoder {
        FakeDecoder {
            width,
            height,
            paint,
            native: None,
        }
    }

    /// Configures a native-resolution picture returned alongside the analysis picture by
    /// [`Decoder::decode_with_native`], for replay tile tests.
    #[allow(clippy::type_complexity)]
    pub fn with_native(
        mut self,
        width: u16,
        height: u16,
        paint: Box<dyn FnMut(Us, &mut [u8]) + Send>,
    ) -> FakeDecoder {
        self.native = Some((width, height, paint));
        self
    }
}

fn build_fake_picture(
    unit: &sw_media::AccessUnit,
    width: u16,
    height: u16,
    paint: &mut PaintFn,
) -> Result<Picture, VisionError> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(VisionError::BadGeometry);
    }
    let w = usize::from(width);
    let h = usize::from(height);
    let y_len = w.checked_mul(h).ok_or(VisionError::BadGeometry)?;
    let uv_len = w.checked_mul(h / 2).ok_or(VisionError::BadGeometry)?;

    let mut y = vec![0u8; y_len];
    paint(unit.wall_us, &mut y);
    let uv = vec![128u8; uv_len];
    let aspect = f32::from(width) / f32::from(height);

    Picture::from_nv12(unit.wall_us, unit.sequence, width, height, aspect, y, uv)
}

impl Decoder for FakeDecoder {
    fn decode(&mut self, unit: &sw_media::AccessUnit) -> Result<Option<Picture>, VisionError> {
        let picture = build_fake_picture(unit, self.width, self.height, &mut self.paint)?;
        Ok(Some(picture))
    }

    fn decode_with_native(
        &mut self,
        unit: &sw_media::AccessUnit,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        let scaled = build_fake_picture(unit, self.width, self.height, &mut self.paint)?;
        let native = match &mut self.native {
            Some((nw, nh, paint)) => Some(build_fake_picture(unit, *nw, *nh, paint)?),
            None => None,
        };
        Ok(Some((scaled, native)))
    }

    fn reset(&mut self) {}
}

/// Returns the detections the script gives for a picture; can fail on chosen pictures or times.
///
/// Reports a synthetic [`ModelInfo`] with `name = "fake"`, `version = "0"`, `family = "fake"`,
/// `input = 512`, `compute = "gpu"`, `licence = "MIT"`, and a 64-zero `package_sha256`.
pub struct FakeDetector {
    script: PictureScriptFn,
    delay: Duration,
    model: ModelInfo,
}

impl FakeDetector {
    /// Creates a fake detector backed by `script` (keyed by timestamp) with zero per-call delay.
    #[allow(clippy::type_complexity)]
    pub fn new(
        mut script: Box<dyn FnMut(Us) -> Result<Vec<RawDetection>, VisionError> + Send>,
    ) -> FakeDetector {
        Self::with_picture(Box::new(move |pic| script(pic.at_us())))
    }

    /// Creates a fake detector backed by `script` receiving the full [`Picture`] (including crop origin and size),
    /// for tests that distinguish full-picture calls from tile calls.
    #[allow(clippy::type_complexity)]
    pub fn with_picture(
        script: Box<dyn FnMut(&Picture) -> Result<Vec<RawDetection>, VisionError> + Send>,
    ) -> FakeDetector {
        FakeDetector {
            script,
            delay: Duration::ZERO,
            model: ModelInfo {
                name: "fake".to_string(),
                version: "0".to_string(),
                family: "fake".to_string(),
                input: 512,
                compute: "gpu".to_string(),
                licence: "MIT".to_string(),
                package_sha256: "0".repeat(64),
            },
        }
    }

    /// The fake sleeps this long per call (for queue and runtime tests).
    ///
    /// `detect` blocks the calling thread until it finishes, so a caller on an async runtime runs
    /// it on a dedicated thread or in `spawn_blocking`.
    pub fn with_delay(mut self, delay: Duration) -> FakeDetector {
        self.delay = delay;
        self
    }
}

impl Detector for FakeDetector {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        (self.script)(picture)
    }
}

/// Deterministic bytes: `b"FAKE"`, width and height as `u16` LE, `at_us` as `i64` LE; media type `"image/x-fake"`.
///
/// Computes `height` from `width / picture.aspect()`, rounded to the nearest positive even `u16`
/// (at least `2`). Returns [`VisionError::BadGeometry`] if `width == 0` or the rounded even height
/// exceeds `u16::MAX`, and [`VisionError::Unsupported`] if `quality > 100`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FakeEncoder;

impl StillEncoder for FakeEncoder {
    fn encode(&mut self, picture: &Picture, width: u16, quality: u8) -> Result<Still, VisionError> {
        if width == 0 {
            return Err(VisionError::BadGeometry);
        }
        if quality > 100 {
            return Err(VisionError::Unsupported(format!(
                "quality {quality} exceeds 100"
            )));
        }

        let raw_height = f64::from(width) / f64::from(picture.aspect());
        let pairs = (raw_height / 2.0).round();
        if !pairs.is_finite() || pairs > f64::from(u16::MAX / 2) {
            return Err(VisionError::BadGeometry);
        }
        let height = (pairs.max(1.0) as u16)
            .checked_mul(2)
            .ok_or(VisionError::BadGeometry)?;

        let mut bytes = Vec::with_capacity(16);
        bytes.extend_from_slice(b"FAKE");
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&picture.at_us().to_le_bytes());

        Ok(Still {
            width,
            height,
            media_type: "image/x-fake",
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;
    use sw_media::{AccessUnit, Codec, Parameters};

    fn test_unit(wall_us: i64, sequence: u64, key: bool) -> AccessUnit {
        AccessUnit {
            data: Default::default(),
            parameters: Arc::new(Parameters {
                codec: Codec::H264,
                sample_entry: Default::default(),
                width: 640,
                height: 360,
            }),
            key,
            wall_us,
            arrival_us: wall_us,
            camera_tick: 0,
            sequence,
            nominal_ticks: 3000,
        }
    }

    #[test]
    fn fake_decoder_paints_luma_and_never_needs_key() {
        let mut dec = FakeDecoder::new(
            640,
            360,
            Box::new(|at_us, y| {
                let fill = (at_us as u8).wrapping_add(1);
                y.fill(fill);
            }),
        );

        let pic = dec.decode(&test_unit(10, 5, false)).unwrap().unwrap();
        assert_eq!(pic.at_us(), 10);
        assert_eq!(pic.sequence(), 5);
        assert_eq!(pic.width(), 640);
        assert_eq!(pic.height(), 360);
        assert!((pic.aspect() - 640.0 / 360.0).abs() < 1e-6);
        pic.with_luma(|y, w, h, stride| {
            assert_eq!((w, h, stride), (640, 360, 640));
            assert!(y.iter().all(|&b| b == 11));
        });

        dec.reset();
        let after_reset = dec.decode(&test_unit(20, 6, false)).unwrap().unwrap();
        assert_eq!(after_reset.at_us(), 20);
        after_reset.with_luma(|y, _, _, _| assert!(y.iter().all(|&b| b == 21)));
    }

    #[test]
    fn fake_decoder_rejects_bad_geometry() {
        let mut odd = FakeDecoder::new(641, 360, Box::new(|_, _| {}));
        assert_eq!(
            odd.decode(&test_unit(0, 1, true)).unwrap_err(),
            VisionError::BadGeometry
        );
        let mut zero = FakeDecoder::new(0, 360, Box::new(|_, _| {}));
        assert_eq!(
            zero.decode(&test_unit(0, 1, true)).unwrap_err(),
            VisionError::BadGeometry
        );
    }

    #[test]
    fn fake_detector_model_and_delay() {
        let mut det =
            FakeDetector::new(Box::new(|_| Ok(vec![]))).with_delay(Duration::from_millis(5));
        assert_eq!(det.model().id(), "fake@0");
        assert_eq!(det.model().family, "fake");
        assert_eq!(det.model().input, 512);
        assert_eq!(det.model().compute, "gpu");
        assert_eq!(det.model().licence, "MIT");
        assert_eq!(det.model().package_sha256.len(), 64);

        let pic = Picture::from_nv12(0, 1, 4, 4, 1.0, vec![0; 16], vec![128; 8]).unwrap();
        let start = Instant::now();
        assert!(det.detect(&pic).unwrap().is_empty());
        assert!(start.elapsed() >= Duration::from_millis(4));
    }

    #[test]
    fn fake_decoder_with_native_and_detector_with_picture() {
        let mut dec = FakeDecoder::new(640, 360, Box::new(|_, y| y.fill(10))).with_native(
            1920,
            1080,
            Box::new(|_, y| y.fill(99)),
        );
        let (scaled, native) = dec
            .decode_with_native(&test_unit(100, 1, true))
            .unwrap()
            .unwrap();
        assert_eq!((scaled.width(), scaled.height()), (640, 360));
        let native = native.unwrap();
        assert_eq!((native.width(), native.height()), (1920, 1080));
        let tile = native.crop(640, 200, 640, 640).unwrap();

        let mut seen = Vec::new();
        let mut det = FakeDetector::with_picture(Box::new(move |pic| {
            seen.push((
                pic.crop_origin(),
                pic.width(),
                pic.height(),
                pic.is_cropped(),
            ));
            Ok(vec![])
        }));
        det.detect(&scaled).unwrap();
        det.detect(&tile).unwrap();
    }

    #[test]
    fn fake_encoder_bytes_and_validation() {
        let pic = Picture::from_nv12(
            0x0102_0304_0506_0708,
            1,
            640,
            360,
            640.0 / 360.0,
            vec![0; 640 * 360],
            vec![128; 640 * 180],
        )
        .unwrap();
        let mut enc = FakeEncoder;
        let still = enc.encode(&pic, 320, 100).unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(b"FAKE");
        expected.extend_from_slice(&320u16.to_le_bytes());
        expected.extend_from_slice(&180u16.to_le_bytes());
        expected.extend_from_slice(&0x0102_0304_0506_0708_i64.to_le_bytes());
        assert_eq!(still.bytes, expected);
        assert_eq!(still.media_type, "image/x-fake");

        // Width 0 rejected as BadGeometry
        assert_eq!(
            enc.encode(&pic, 0, 80).unwrap_err(),
            VisionError::BadGeometry
        );
        // Quality > 100 rejected as Unsupported
        assert!(matches!(
            enc.encode(&pic, 320, 101).unwrap_err(),
            VisionError::Unsupported(_)
        ));
        // Small width clamps height to minimum positive even height 2
        let tiny = enc.encode(&pic, 1, 50).unwrap();
        assert_eq!(tiny.height, 2);
        // Extreme aspect overflowing u16 height rejected as BadGeometry
        let tall = Picture::from_nv12(0, 1, 4, 4, 1e-6, vec![0; 16], vec![128; 8]).unwrap();
        assert_eq!(
            enc.encode(&tall, 100, 50).unwrap_err(),
            VisionError::BadGeometry
        );
    }
}
