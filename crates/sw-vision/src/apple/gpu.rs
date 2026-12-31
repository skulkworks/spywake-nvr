//! The detector's input on the GPU: an NV12 picture letterboxed into the square BGRA input of a model, by a Metal
//! compute kernel (`letterbox.metal`, compiled from source once per process, at the first load that succeeds).
//!
//! What is shared between detectors: the Metal device and the compiled compute pipeline, which Apple documents as
//! safe to use from several threads at once. Everything that changes per run (command queue, command buffers,
//! textures, the BGRA input buffer and the staging buffer for CPU pictures) belongs to one [`LetterboxPass`].

use crate::Picture;
use crate::outputs::Letterbox;
use cidre::{arc, cf, cv, io, mtl, ns};
use std::sync::{Mutex, OnceLock, PoisonError};

/// The kernel's source, compiled at run time so that no build step or Xcode toolchain is needed.
const SOURCE: &str = include_str!("letterbox.metal");
const KERNEL: &str = "letterbox_nv12_to_bgra";

/// Largest width or height of a 2D Metal texture on every Apple GPU family the server runs on (16,384 from Apple 4
/// to Apple 9, the M4 Mac mini's; the M5 allows 32,768). A larger plane makes Metal abort the process instead of
/// returning an error, so it is refused before any texture or staging buffer is made.
const MAX_TEXTURE_SIDE: usize = 16_384;

/// Refuses a texture of zero size or one larger than [`MAX_TEXTURE_SIDE`] on either side.
fn check_texture_size(width: usize, height: usize) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_TEXTURE_SIDE || height > MAX_TEXTURE_SIDE {
        return Err(format!(
            "a {width}×{height} plane is outside Metal's texture limits (1 to {MAX_TEXTURE_SIDE} a side)"
        ));
    }
    Ok(())
}

/// The process-wide Metal device and compiled pipeline.
struct Shared {
    device: arc::R<mtl::Device>,
    pipeline: arc::R<mtl::ComputePipelineState>,
}

// SAFETY: `MTLDevice` and `MTLComputePipelineState` are documented by Apple as thread-safe: a device may be called
// from any thread, and a pipeline state is immutable once made and may be bound by encoders on several threads at
// once. `Shared` holds nothing else and is never changed after `Shared::new`.
unsafe impl Send for Shared {}
// SAFETY: as for `Send`: only `&self` methods of thread-safe Metal objects are ever called through it.
unsafe impl Sync for Shared {}

impl Shared {
    fn new() -> Result<Shared, String> {
        let device = mtl::Device::sys_default().ok_or("no Metal device")?;
        let lib = device
            .new_lib_with_src_blocking(&ns::String::with_str(SOURCE), None)
            .map_err(|e| {
                one_line(&format!(
                    "the letterbox kernel did not compile: {}",
                    e.localized_desc()
                ))
            })?;
        let function = lib
            .new_fn(&ns::String::with_str(KERNEL))
            .ok_or("the letterbox kernel is missing from its library")?;
        let pipeline = device.new_compute_ps_with_fn(&function).map_err(|e| {
            one_line(&format!(
                "no pipeline for the letterbox kernel: {}",
                e.localized_desc()
            ))
        })?;
        Ok(Shared { device, pipeline })
    }

    /// The shared resources, made by the first caller that succeeds and kept for the life of the process.
    ///
    /// A failure is returned to its caller and not stored: compiling the kernel goes through the Metal compiler
    /// service, which can fail for a moment, and the analysis runtime retries a model load every minute, which must
    /// be able to succeed later. The mutex makes callers that find nothing stored take turns, so the pipeline is
    /// compiled once when it succeeds.
    fn get() -> Result<&'static Shared, String> {
        static SHARED: OnceLock<Shared> = OnceLock::new();
        static MAKING: Mutex<()> = Mutex::new(());
        if let Some(shared) = SHARED.get() {
            return Ok(shared);
        }
        // Nothing panics while the guard is held, so a poisoned mutex still serialises correctly.
        let _making = MAKING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shared) = SHARED.get() {
            return Ok(shared);
        }
        let shared = Shared::new()?;
        Ok(SHARED.get_or_init(|| shared))
    }
}

/// Collapses a message to one line, for errors built from framework descriptions.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// An IOSurface-backed pixel buffer, which Metal can wrap as a texture without a copy.
pub(crate) fn surface_buffer(
    width: usize,
    height: usize,
    format: cv::PixelFormat,
) -> Result<arc::R<cv::PixelBuf>, String> {
    let attrs = cf::Dictionary::with_keys_values(
        &[cv::pixel_buffer::keys::io_surf_props()],
        &[cf::Dictionary::new().as_ref()],
    )
    .ok_or("could not build the pixel buffer attributes")?;
    let buf = cv::PixelBuf::new(width, height, format, Some(&attrs))
        .map_err(|e| format!("could not make a pixel buffer (status {})", e.0.get()))?;
    if buf.io_surf().is_none() {
        return Err("the pixel buffer has no IOSurface".to_string());
    }
    Ok(buf)
}

/// One detector's GPU letterbox: its own command queue, its BGRA input buffer and a staging buffer for CPU pictures.
pub(crate) struct LetterboxPass {
    shared: &'static Shared,
    queue: arc::R<mtl::CmdQueue>,
    /// The model input, `side`×`side` BGRA, written by the kernel and read by Core ML.
    input: arc::R<cv::PixelBuf>,
    /// A texture over `input`'s IOSurface, made once.
    target: arc::R<mtl::Texture>,
    /// An NV12 buffer that CPU pictures are copied into, kept while pictures keep the same size.
    staging: Option<arc::R<cv::PixelBuf>>,
    side: usize,
}

// SAFETY: every Metal and CoreVideo object here is owned by this pass and used only through `&self` or `&mut self` of
// its one owner, so never from two threads at once; Metal command queues, CoreVideo buffers and their textures may be
// used from any thread. `shared` is `Sync` (see above).
unsafe impl Send for LetterboxPass {}

impl LetterboxPass {
    /// Makes the pass for a `side`×`side` input, with the input cleared to black.
    pub(crate) fn new(side: u32) -> Result<LetterboxPass, String> {
        let shared = Shared::get()?;
        let side = usize::try_from(side).map_err(|_| "input side too large")?;
        if side == 0 {
            return Err("input side is zero".to_string());
        }
        let queue = shared
            .device
            .new_cmd_queue()
            .ok_or("no Metal command queue")?;
        let mut input = surface_buffer(side, side, cv::PixelFormat::_32_BGRA)?;
        clear(&mut input)?;
        let target = plane_texture(
            shared,
            &input,
            0,
            mtl::PixelFormat::Bgra8UNorm,
            mtl::TextureUsage::SHADER_WRITE,
        )?;
        Ok(LetterboxPass {
            shared,
            queue,
            input,
            target,
            staging: None,
            side,
        })
    }

    /// The model input buffer, as the last [`run`](Self::run) left it.
    pub(crate) fn input(&self) -> &cv::PixelBuf {
        &self.input
    }

    /// Letterboxes `picture` into the input and waits for the GPU to finish.
    ///
    /// A decoder picture's buffer is reached only through `PixelBuffer::with_cv`, and all GPU work reading it is done
    /// before that call returns; the textures over it are dropped there too. A CPU picture is copied once into the
    /// staging buffer first.
    pub(crate) fn run(&mut self, picture: &Picture, letterbox: &Letterbox) -> Result<(), String> {
        let view_size = (usize::from(picture.width()), usize::from(picture.height()));
        let (ox, oy) = picture.crop_origin();
        let (src_w, src_h) = picture.source_size();
        if let Some(buffer) = picture.pixel_buffer() {
            let full_size = (usize::from(src_w), usize::from(src_h));
            check_texture_size(full_size.0, full_size.1)?;
            let crop = [
                f32::from(ox),
                f32::from(oy),
                f32::from(picture.width()),
                f32::from(picture.height()),
            ];
            return buffer.with_cv(|src| {
                if (src.width(), src.height()) != full_size {
                    return Err("picture buffer size differs from the picture".to_string());
                }
                self.encode(src, letterbox, crop)
            });
        }
        check_texture_size(view_size.0, view_size.1)?;
        let crop = [
            0.0,
            0.0,
            f32::from(picture.width()),
            f32::from(picture.height()),
        ];
        if !picture.is_cropped() {
            let (y, uv) = picture
                .cpu_planes()
                .ok_or("picture has neither a pixel buffer nor planes")?;
            let staging = self.stage(view_size, y, uv)?;
            return self.encode(&staging, letterbox, crop);
        }
        let (y, uv) = picture.to_nv12();
        let staging = self.stage(view_size, &y, &uv)?;
        self.encode(&staging, letterbox, crop)
    }

    /// The staging buffer's identity, to tell a kept buffer from a new one; for tests.
    #[cfg(test)]
    pub(crate) fn staging_id(&self) -> Option<*const cv::PixelBuf> {
        self.staging.as_ref().map(|s| &**s as *const cv::PixelBuf)
    }

    /// Copies packed CPU planes into the staging buffer, making it first if there is none of this size.
    fn stage(
        &mut self,
        (width, height): (usize, usize),
        y: &[u8],
        uv: &[u8],
    ) -> Result<arc::R<cv::PixelBuf>, String> {
        let reusable = self
            .staging
            .as_ref()
            .is_some_and(|s| (s.width(), s.height()) == (width, height));
        let mut buf = match (&self.staging, reusable) {
            (Some(s), true) => s.retained(),
            _ => surface_buffer(width, height, cv::PixelFormat::_420V)?,
        };
        let rows = [height, height / 2];
        let planes = [y, uv];
        // SAFETY: the buffer is locked for writing for the whole copy and unlocked after, on every path. While it is
        // locked, CoreVideo maps plane `i` at its base address for `bytes_per_row × plane_height` bytes; each slice
        // covers exactly that and is checked for null and size first. Nothing else uses the staging buffer: the GPU
        // work that read it last time was waited for before `run` returned.
        unsafe {
            if buf.lock_base_addr(cv::pixel_buffer::LockFlags::DEFAULT).0 != 0 {
                return Err("could not lock the staging buffer".to_string());
            }
            let mut copied = true;
            for (i, (src, rows)) in planes.iter().zip(rows).enumerate() {
                let stride = buf.plane_bytes_per_row(i);
                let base = buf.plane_base_address(i).cast_mut();
                let len = stride.checked_mul(buf.plane_height(i));
                let fits = buf.plane_height(i) >= rows && stride >= width;
                match len {
                    Some(len) if !base.is_null() && fits && len <= isize::MAX as usize => {
                        let dst = std::slice::from_raw_parts_mut(base, len);
                        for (src_row, dst_row) in src
                            .chunks_exact(width)
                            .take(rows)
                            .zip(dst.chunks_mut(stride))
                        {
                            if let Some(dst_row) = dst_row.get_mut(..width) {
                                dst_row.copy_from_slice(src_row);
                            }
                        }
                    }
                    _ => copied = false,
                }
            }
            buf.unlock_lock_base_addr(cv::pixel_buffer::LockFlags::DEFAULT);
            if !copied {
                return Err("the staging buffer does not fit the picture".to_string());
            }
        }
        self.staging = Some(buf.retained());
        Ok(buf)
    }

    /// Runs the kernel from `src` (two-plane `420v` with an IOSurface) into the input and waits for it.
    fn encode(
        &self,
        src: &cv::PixelBuf,
        letterbox: &Letterbox,
        crop: [f32; 4],
    ) -> Result<(), String> {
        if src.pixel_format() != cv::PixelFormat::_420V || src.plane_count() != 2 {
            return Err("picture buffer is not two-plane 420v".to_string());
        }
        let read = mtl::TextureUsage::SHADER_READ;
        let luma = plane_texture(self.shared, src, 0, mtl::PixelFormat::R8UNorm, read)?;
        let chroma = plane_texture(self.shared, src, 1, mtl::PixelFormat::Rg8UNorm, read)?;
        let (ox, oy) = letterbox.origin();
        let (w, h) = letterbox.size();
        let mut params = [0u8; 32];
        for (chunk, value) in params
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip([ox, oy, w, h, crop[0], crop[1], crop[2], crop[3]])
        {
            chunk.copy_from_slice(&value.to_ne_bytes());
        }
        let cmd = self.queue.new_cmd_buf().ok_or("no Metal command buffer")?;
        let mut enc = cmd
            .new_compute_cmd_enc()
            .ok_or("no Metal compute encoder")?;
        enc.set_compute_ps(&self.shared.pipeline);
        enc.set_texture_at(Some(&luma), 0);
        enc.set_texture_at(Some(&chroma), 1);
        enc.set_texture_at(Some(&self.target), 2);
        enc.set_bytes_at(&params, 0);
        enc.dispatch_threads(mtl::Size::_2d(self.side, self.side), mtl::Size::_2d(8, 8));
        enc.end();
        cmd.commit();
        cmd.wait_until_completed();
        if cmd.status() != mtl::CmdBufStatus::Completed {
            let reason = cmd
                .error()
                .map(|e| e.localized_desc().to_string())
                .unwrap_or_else(|| "no reason given".to_string());
            return Err(one_line(&format!("the GPU letterbox failed: {reason}")));
        }
        Ok(())
    }
}

/// A texture over plane `plane` of `buf`'s IOSurface.
fn plane_texture(
    shared: &Shared,
    buf: &cv::PixelBuf,
    plane: usize,
    format: mtl::PixelFormat,
    usage: mtl::TextureUsage,
) -> Result<arc::R<mtl::Texture>, String> {
    let surface: &io::Surf = buf.io_surf().ok_or("picture buffer has no IOSurface")?;
    let (width, height) = if buf.plane_count() == 0 {
        (buf.width(), buf.height())
    } else {
        (buf.plane_width(plane), buf.plane_height(plane))
    };
    check_texture_size(width, height)?;
    let mut desc = mtl::TextureDesc::new_2d(format, width, height, false);
    desc.set_storage_mode(mtl::StorageMode::Shared);
    desc.set_usage(usage);
    shared
        .device
        .new_texture_with_surf(&desc, surface, plane)
        .ok_or_else(|| "Metal could not wrap the picture buffer".to_string())
}

/// Fills a BGRA buffer with opaque black.
fn clear(buf: &mut cv::PixelBuf) -> Result<(), String> {
    // SAFETY: locked for writing for the fill and unlocked after; while locked, CoreVideo maps the buffer at its base
    // address for `bytes_per_row × height` bytes, which the slice covers exactly after the null and size checks.
    // Nothing else holds the buffer yet.
    unsafe {
        if buf.lock_base_addr(cv::pixel_buffer::LockFlags::DEFAULT).0 != 0 {
            return Err("could not lock the input buffer".to_string());
        }
        let base = buf.base_address_mut().cast::<u8>();
        let len = buf.bytes_per_row().checked_mul(buf.height());
        let filled = match len {
            Some(len) if !base.is_null() && len <= isize::MAX as usize => {
                for px in std::slice::from_raw_parts_mut(base, len)
                    .as_chunks_mut::<4>()
                    .0
                {
                    px.copy_from_slice(&[0, 0, 0, 255]);
                }
                true
            }
            _ => false,
        };
        buf.unlock_lock_base_addr(cv::pixel_buffer::LockFlags::DEFAULT);
        if filled {
            Ok(())
        } else {
            Err("could not clear the input buffer".to_string())
        }
    }
}

/// Copies a BGRA buffer's pixels out, `width × 4` bytes per row; for tests and the comparison with the prototype.
#[cfg(test)]
pub(crate) fn read_bgra(buf: &cv::PixelBuf) -> Vec<u8> {
    let mut buf = buf.retained();
    let (w, h) = (buf.width(), buf.height());
    let mut out = Vec::with_capacity(w * h * 4);
    // SAFETY: as in `clear`, read-only.
    unsafe {
        assert_eq!(
            buf.lock_base_addr(cv::pixel_buffer::LockFlags::READ_ONLY).0,
            0
        );
        let stride = buf.bytes_per_row();
        let base = buf.base_address().cast::<u8>();
        assert!(!base.is_null());
        let all = std::slice::from_raw_parts(base, stride * h);
        for row in all.chunks(stride).take(h) {
            out.extend_from_slice(&row[..w * 4]);
        }
        buf.unlock_lock_base_addr(cv::pixel_buffer::LockFlags::READ_ONLY);
    }
    out
}
