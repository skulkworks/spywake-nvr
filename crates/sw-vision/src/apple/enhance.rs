//! Enhance's model (`crate::enhance`) run by Core ML, on the Neural Engine or else on the GPU, and the JPEG files its pictures
//! come and go as.

use super::coreml::{message, without_paths};
use super::gpu::{one_line, surface_buffer};
use crate::enhance::{
    self, Cut, Enlarged, Enlarger, FACTOR, Matrix, Pixels, Plan, Ready, Source, enhance_manifest,
};
use crate::package::CORE_ML;
use crate::{Picture, VisionError};
use cidre::ml::FeatureProvider as _;
use cidre::{arc, cf, cg, cv, ml, ns, objc};
use std::path::Path;
use std::time::Duration;

/// The names of the model's two pictures.
const INPUT: &str = "image";
const OUTPUT: &str = "enlarged";
/// The quality of an answer, on ImageIO's own scale: about 86 on the one most programs use, and colours at half size (4:2:0).
/// Side by side at twice their size it can't be told from 0.92, which takes twice the bytes, and somebody waits for them.
const JPEG_QUALITY: f64 = 0.6;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    // cidre's own declaration of this passes the attachment's mode as a value, where the function takes a place to write
    // it to: it crashes on every buffer that has the attachment.
    fn CVBufferCopyAttachment(
        buffer: &cv::PixelBuf,
        key: &cf::String,
        mode: *mut u32,
    ) -> Option<arc::R<cf::Type>>;
}

/// The model, loaded. It takes some 0.1 GB, and a second or three to load.
pub struct EnhanceModel {
    model: arc::R<ml::Model>,
    /// The model's input, held by `provider` and written before each piece.
    input: arc::R<cv::PixelBuf>,
    provider: arc::R<ml::DictionaryFeatureProvider>,
    side: usize,
}

// SAFETY: the Core ML model, its provider and the pixel buffer are owned by this value and used only through `&mut self`,
// so never from two threads at once; Core ML models and CoreVideo buffers may be used from any thread.
unsafe impl Send for EnhanceModel {}

impl std::fmt::Debug for EnhanceModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EnhanceModel({})", self.side)
    }
}

impl EnhanceModel {
    /// Loads the model of the package in `dir` for the Neural Engine, or else for the GPU, and runs it once. The package's files
    /// are not checked here ([`crate::enhance::load_enhance_package`]). `next` is called before each of the two, as
    /// [`enhance`](Self::enhance) calls it before a piece: once it says no, that is not begun.
    pub fn load(
        dir: &Path,
        neural_engine: bool,
        next: &dyn Fn() -> bool,
    ) -> Result<EnhanceModel, VisionError> {
        let go_on = || {
            next()
                .then_some(())
                .ok_or_else(|| VisionError::Failed("nobody waits for the model".to_string()))
        };
        let side = enhance_manifest(dir)?.input as usize;
        let _pool = objc::AutoreleasePoolPage::push();
        let path = dir.join(CORE_ML);
        let path = path
            .to_str()
            .ok_or_else(|| VisionError::BadPackage("package path is not UTF-8".to_string()))?;
        let not_loaded = |why: String| VisionError::NotLoaded(without_paths(&why, dir));
        let mut cfg = ml::ModelCfg::new();
        cfg.set_compute_units(if neural_engine {
            ml::ComputeUnits::CpuNe
        } else {
            ml::ComputeUnits::CpuGpu
        });
        go_on()?;
        let model = ml::Model::with_cfg(&ns::Url::with_fs_path_str(path, true), &cfg)
            .map_err(|e| not_loaded(format!("Core ML did not load the model: {}", message(e))))?;
        let input = surface_buffer(side, side, cv::PixelFormat::_32_BGRA)
            .map_err(VisionError::NotLoaded)?;
        let value = ml::FeatureValue::with_pixel_buf(&input);
        let dict = ns::Dictionary::with_keys_values(
            &[&*ns::String::with_str(INPUT)],
            &[value.as_id_ref()],
        );
        let provider = ml::DictionaryFeatureProvider::with_dictionary(&dict)
            .map_err(|e| not_loaded(format!("no input for Core ML: {}", message(e))))?;
        let mut loaded = EnhanceModel {
            model,
            input,
            provider,
            side,
        };
        // The first piece is slower than the rest, and proves that the result can be read.
        go_on()?;
        let mut made = vec![0; side * side * 4 * FACTOR * FACTOR];
        loaded
            .enlarge(&vec![0; side * side * 4], &mut made)
            .map_err(|e| not_loaded(e.to_string()))?;
        Ok(loaded)
    }

    /// Enlarges the pixels `cut` of a decoded picture. Blocks for as long as it takes. `next` is called before every piece: it
    /// may wait there, and once it says no, no other is started and the call fails with [`VisionError::Failed`]. `more` is
    /// asked in its place before every piece that is made a second time, at its full size, because the first lost something:
    /// once it says no, the picture itself, plainly enlarged, is taken there.
    pub fn enhance(
        &mut self,
        picture: &Picture,
        cut: &Cut,
        next: &dyn Fn() -> bool,
        more: &dyn Fn(Duration) -> bool,
    ) -> Result<Enlarged, VisionError> {
        let (width, height) = (usize::from(picture.width()), usize::from(picture.height()));
        let inside = cut.x + cut.width <= width && cut.y + cut.height <= height;
        if !cut.fits() || !inside || cut.width == 0 || cut.height == 0 || picture.is_cropped() {
            return Err(VisionError::BadGeometry);
        }
        let buffer = picture.pixel_buffer().ok_or(VisionError::BadGeometry)?;
        let matrix = buffer.with_cv(matrix);
        let plan = cut.plan(width, height);
        let ready = buffer.read(|planes| {
            let planes = planes
                .ok_or_else(|| VisionError::Failed("the picture cannot be read".to_string()))?;
            let source = Source {
                width,
                height,
                pixels: Pixels::Nv12 {
                    y: planes.y,
                    y_stride: planes.y_stride,
                    uv: planes.uv,
                    uv_stride: planes.uv_stride,
                    matrix,
                },
            };
            Ready::new(&source, &plan, self.side)
        })?;
        enhance::enlarge(&ready, self, next, more)
    }

    /// [`enhance`](Self::enhance) for all of a photo, which is a part of a picture of `width`x`height`.
    pub fn enhance_photo(
        &mut self,
        photo: &Photo,
        width: usize,
        height: usize,
        next: &dyn Fn() -> bool,
        more: &dyn Fn(Duration) -> bool,
    ) -> Result<Enlarged, VisionError> {
        let plan: Plan = Cut {
            x: 0,
            y: 0,
            width: photo.width,
            height: photo.height,
        }
        .plan(width, height);
        let source = Source {
            width: photo.width,
            height: photo.height,
            pixels: Pixels::Rgbx(&photo.rgbx),
        };
        let ready = Ready::new(&source, &plan, self.side)?;
        enhance::enlarge(&ready, self, next, more)
    }
}

impl Enlarger for EnhanceModel {
    fn enlarge(&mut self, picture: &[u8], out: &mut [u8]) -> Result<(), VisionError> {
        let failed = |why: String| VisionError::Failed(one_line(&why));
        let _pool = objc::AutoreleasePoolPage::push();
        let side = self.side;
        // Red and blue change places on the way in and out.
        with_rows(&mut self.input, side, side, |row, y| {
            let from = &picture[y * side * 4..][..side * 4];
            swap(from, row);
        })?;
        let made = self
            .model
            .prediction_from_features(&*self.provider)
            .map_err(|e| failed(format!("Core ML prediction failed: {}", message(e))))?;
        let value = made
            .feature_value_for_name(&ns::String::with_str(OUTPUT))
            .ok_or_else(|| failed("the model gave no picture".into()))?;
        let mut buffer = value
            .image_buf()
            .ok_or_else(|| failed("the model gave no picture".into()))?
            .retained();
        let side = side * FACTOR;
        with_rows(&mut buffer, side, side, |row, y| {
            swap(row, &mut out[y * side * 4..][..side * 4]);
        })
    }
}

fn swap(from: &[u8], to: &mut [u8]) {
    for ([a, b, c, _], to) in from
        .as_chunks::<4>()
        .0
        .iter()
        .zip(to.as_chunks_mut::<4>().0)
    {
        *to = [*c, *b, *a, 255];
    }
}

/// Calls `f` with every row of a `width`x`height` BGRA buffer, and which it is.
fn with_rows(
    buffer: &mut cv::PixelBuf,
    width: usize,
    height: usize,
    mut f: impl FnMut(&mut [u8], usize),
) -> Result<(), VisionError> {
    let failed = |why: &str| Err(VisionError::Failed(why.to_string()));
    if (buffer.width(), buffer.height()) != (width, height)
        || buffer.pixel_format() != cv::PixelFormat::_32_BGRA
    {
        return failed("a picture of the model has another size or form");
    }
    // SAFETY: the buffer is the model's own input or what it has just given, and the model isn't running, so nothing else uses
    // it. It is locked for the whole of the call and unlocked after it. While it is locked its one plane is mapped at the base
    // address for `bytes_per_row × height` bytes; the address is checked for null and the row's length for the width.
    unsafe {
        let flags = cv::pixel_buffer::LockFlags::DEFAULT;
        if buffer.lock_base_addr(flags).0 != 0 {
            return failed("could not lock a picture of the model");
        }
        let stride = buffer.bytes_per_row();
        let base = buffer.base_address_mut().cast::<u8>();
        let there = !base.is_null() && stride >= width * 4;
        if there {
            let rows = std::slice::from_raw_parts_mut(base, stride * height);
            for (y, row) in rows.chunks_exact_mut(stride).enumerate() {
                f(&mut row[..width * 4], y);
            }
        }
        buffer.unlock_lock_base_addr(flags);
        if there {
            Ok(())
        } else {
            failed("a picture of the model has no pixels")
        }
    }
}

/// The matrix the stream says its colours are in, BT.709 when it doesn't, as in the clients.
fn matrix(buffer: &cv::PixelBuf) -> Matrix {
    use cv::image_buf_attach::{keys, ycbcr_matrix};
    // SAFETY: a live buffer and key; without a place for the mode it isn't told. The reference returned is ours.
    let said =
        unsafe { CVBufferCopyAttachment(buffer, keys::ycbcr_matrix(), std::ptr::null_mut()) };
    match said {
        Some(m) if m.equal(ycbcr_matrix::itu_r_601_4()) => Matrix::BT601,
        Some(m) if m.equal(ycbcr_matrix::itu_r_2020()) => Matrix::BT2020,
        _ => Matrix::BT709,
    }
}

/// A context that draws into `rgbx`, four bytes a pixel, in sRGB.
fn context(rgbx: &mut [u8], width: usize, height: usize) -> Option<arc::R<cg::Context>> {
    if rgbx.len() != width * height * 4 {
        return None;
    }
    let space = cg::ColorSpace::with_name(cg::color_space::names::srgb())?;
    cg::Context::new_bitmap(
        rgbx.as_mut_ptr().cast(),
        width,
        height,
        8,
        width * 4,
        &space,
        cg::BitmapInfo::with_alpha(cg::ImageAlphaInfo::NoneSkipLast),
    )
}

/// The kind of file pictures come and go as.
const JPEG: &str = "public.jpeg";

/// A picture a client sent: a part of one that was on its screen.
pub struct Photo {
    width: usize,
    height: usize,
    rgbx: Vec<u8>,
}

impl std::fmt::Debug for Photo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Photo({}x{})", self.width, self.height)
    }
}

impl Photo {
    /// Reads a JPEG file. `None` for anything else, and for one with a side longer than [`enhance::LARGEST_PART`], whose pixels
    /// are not read. Nor is one that doesn't end as a JPEG file does: the rest of it is missing, and would be grey or black.
    pub fn from_jpeg(file: &[u8]) -> Option<Photo> {
        let _pool = objc::AutoreleasePoolPage::push();
        // Before the system's reader, which knows many kinds of file, is given it.
        if !file.starts_with(&[0xff, 0xd8, 0xff]) || !file.ends_with(&[0xff, 0xd9]) {
            return None;
        }
        let source = cg::ImageSrc::with_data(&*cf::Data::from_slice(file)?, None)?;
        if !source.get_type()?.equal(&cf::String::from_str(JPEG)) {
            return None;
        }
        // Its size is in the file's first bytes; the pixels are read when it is drawn.
        let image = source.image_at(0, None)?;
        let (width, height) = (image.width(), image.height());
        if width == 0 || height == 0 || width.max(height) > enhance::LARGEST_PART {
            return None;
        }
        let mut rgbx = vec![0; width * height * 4];
        let mut context = context(&mut rgbx, width, height)?;
        let all = cg::Rect::new(0.0, 0.0, width as f64, height as f64);
        context.draw_image(all, &image);
        drop(context);
        Some(Photo {
            width,
            height,
            rgbx,
        })
    }

    /// The width and the height.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

impl Enlarged {
    /// The picture as a JPEG file, in sRGB.
    pub fn jpeg(&mut self) -> Result<Vec<u8>, VisionError> {
        self.jpeg_of(JPEG_QUALITY)
    }

    fn jpeg_of(&mut self, quality: f64) -> Result<Vec<u8>, VisionError> {
        let failed = || VisionError::Failed("the picture could not be written".to_string());
        // The image has pixels of its own; the context goes at the end of this line, before `rgbx` can change.
        let image = context(&mut self.rgbx, self.width, self.height)
            .and_then(|context| context.bitmap_image())
            .ok_or_else(failed)?;
        let mut data = cf::DataMut::with_capacity(0);
        let kind = cf::String::from_str(JPEG);
        let mut file = cg::ImageDst::with_data(&mut data, &kind, 1).ok_or_else(failed)?;
        let key: &cf::String = cg::image::destination::OptKey::lossy_compression_quality();
        let quality = cf::Number::from_f64(quality);
        let how = cf::DictionaryOf::with_keys_values(&[key], &[quality.as_type_ref()]);
        // SAFETY: the same dictionary under another type: cidre gives the keys of this call a type of their own, which
        // is a `CFString` too, and leaves the quality out of them, though ImageIO takes it here.
        let how = unsafe {
            &*std::ptr::from_ref(&*how)
                .cast::<cf::DictionaryOf<cg::image::destination::AddOptKey, cf::Type>>()
        };
        file.add_image(&image, Some(how));
        if !file.finalize() {
            return Err(failed());
        }
        Ok(data.as_slice().to_vec())
    }
}

#[cfg(test)]
#[path = "enhance_tests.rs"]
mod tests;
