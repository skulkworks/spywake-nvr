//! Thin wrappers over VideoToolbox and CoreVideo: the decode session, the scaler with its pool, and the pixel buffer.
//!
//! The decoder's `unsafe` code is in this file. The detector has its own, in `gpu.rs` (Metal and the pixel buffers it
//! fills) and `coreml.rs` (reading Core ML's output arrays); the encoder (`vt_encode.rs`) has one more block, and the test-only
//! one (`encode.rs`) two.

use cidre::{arc, cf, cm, cv, os, vt};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use sw_media::Codec;

/// Most pictures of one decoder alive at once, scaled or passed through. The scaler's pool also refuses a ninth
/// buffer instead of allocating it.
pub(crate) const POOL_SIZE: usize = 8;

/// `kCVPixelBufferLock_ReadOnly`.
const LOCK_READ_ONLY: u64 = 1;

// SAFETY: these match `CVPixelBufferLockBaseAddress` and `CVPixelBufferUnlockBaseAddress` in CoreVideo's
// CVPixelBuffer.h: a `CVPixelBufferRef` (a non-null CF object pointer, which `&cv::PixelBuf` is), `CVOptionFlags`
// (`uint64_t`) and a `CVReturn` (`int32_t`) result. They are declared here, rather than taken from cidre, because
// cidre's wrappers take `&mut`, which a picture shared between threads cannot give. Nothing here relies on CoreVideo
// tolerating two calls at once: the only callers are `PixelBuffer::lock_shared` and `SharedLock::drop`, which make
// them while holding the buffer's `readers` mutex, so for one buffer no two threads are ever inside either call.
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferLockBaseAddress(buffer: &cv::PixelBuf, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: &cv::PixelBuf, flags: u64) -> i32;
}

/// A decoded or scaled NV12 picture in an IOSurface-backed `CVPixelBuffer`.
///
/// Readers share one CoreVideo base address lock: `readers` counts the reads in progress, the lock call is made when
/// the count goes from 0 to 1 and the unlock call when it goes from 1 to 0, both while holding the mutex. So several
/// threads read the pixels at once, a read nested inside another on the same thread works, and no two threads are
/// ever inside a lock or unlock call for the same buffer at the same time.
pub(crate) struct PixelBuffer {
    buf: arc::R<cv::PixelBuf>,
    readers: Mutex<usize>,
    /// The decoder's live-picture token, set when the buffer becomes a picture. Declared after `buf` so that the
    /// buffer goes back to its pool before the token is released.
    live: Option<Arc<()>>,
}

// SAFETY: a CVPixelBuffer is a CoreFoundation object, and CoreFoundation's retain and release may be called from any
// thread, so moving the owning reference to another thread is sound. The mutex is `Send`.
unsafe impl Send for PixelBuffer {}
// SAFETY: shared access never writes the buffer and never makes two CoreVideo calls on it at once:
// - its attachments are changed only through `&mut self` (`clear_geometry`), before the buffer is shared, and once
//   the decoder hands it out nothing writes its pixels again (the pool and VideoToolbox reuse a buffer only after its
//   last reference is released);
// - `read` locks and unlocks the base address only while holding `readers`, as the type's comment explains; reading
//   the mapped bytes from several threads at once is reading immutable memory;
// - `with_cv` hands the `CVPixelBuffer` to code in this crate only while holding `readers`, so no lock or unlock
//   call of `read` can run during it. The detector may pass the buffer, inside that call, to an Apple framework that
//   reads it (Core ML, Vision), which may lock and unlock it itself. It may not write the pixels, change attachments,
//   keep the reference past the call, or call `read` on the same buffer inside it (that would wait on the mutex it
//   holds);
// - `width`, `height` and `is_420v` read immutable properties of the buffer.
unsafe impl Sync for PixelBuffer {}

/// The two planes of a locked NV12 buffer: rows are `stride` bytes apart, each plane holds `stride × rows` bytes.
pub(crate) struct Planes<'a> {
    pub y: &'a [u8],
    pub y_stride: usize,
    pub uv: &'a [u8],
    pub uv_stride: usize,
}

impl PixelBuffer {
    fn new(buf: arc::R<cv::PixelBuf>) -> Self {
        Self {
            buf,
            readers: Mutex::new(0),
            live: None,
        }
    }

    /// Wraps any pixel buffer, for tests that need a picture whose buffer is not what the decoder makes.
    #[cfg(test)]
    pub(crate) fn for_test(buf: arc::R<cv::PixelBuf>) -> Self {
        Self::new(buf)
    }

    /// Marks the buffer as one of a decoder's live pictures until it is dropped.
    pub(crate) fn hold(mut self, live: Arc<()>) -> Self {
        self.live = Some(live);
        self
    }

    /// The reader count. A panic never happens while it is held, so a poisoned mutex still holds a true count.
    fn readers(&self) -> std::sync::MutexGuard<'_, usize> {
        self.readers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Calls `f` with the CoreVideo buffer, for code in this crate that hands it to another Apple framework. See the
    /// `Sync` comment for what `f` may and may not do; above all it must not call [`read`](Self::read) on the same
    /// buffer.
    pub(crate) fn with_cv<R>(&self, f: impl FnOnce(&cv::PixelBuf) -> R) -> R {
        let _serial = self.readers();
        f(&self.buf)
    }

    pub(crate) fn width(&self) -> usize {
        self.buf.width()
    }

    pub(crate) fn height(&self) -> usize {
        self.buf.height()
    }

    pub(crate) fn is_420v(&self) -> bool {
        self.buf.pixel_format() == cv::PixelFormat::_420V && self.buf.plane_count() == 2
    }

    /// Takes a share of the read-only base address lock; `None` if CoreVideo refuses the lock.
    fn lock_shared(&self) -> Option<SharedLock<'_>> {
        let mut readers = self.readers();
        if *readers == 0 {
            // SAFETY: `buf` is a live CVPixelBuffer (we hold a reference). The call is made with `readers` held, so
            // no other lock or unlock call on this buffer runs at the same time, and a successful lock is balanced by
            // exactly one unlock in `SharedLock::drop`, when the count returns to 0.
            if unsafe { CVPixelBufferLockBaseAddress(&self.buf, LOCK_READ_ONLY) } != 0 {
                return None;
            }
        }
        *readers = readers.checked_add(1)?;
        Some(SharedLock(self))
    }

    /// Removes the clean aperture and pixel aspect attachments: analysis uses the whole coded picture, stretched to
    /// the display aspect, so nothing downstream should crop or re-stretch it.
    fn clear_geometry(&mut self) {
        self.buf
            .remove_attach(cv::image_buf_attach::keys::clean_aperture());
        self.buf
            .remove_attach(cv::image_buf_attach::keys::aspect_ratio());
    }

    /// Removes what says how the colours are meant. VideoToolbox isn't given the stream's own description of them and writes
    /// down a guess, BT.709 for every stream seen so far.
    pub(crate) fn clear_colours(&mut self) {
        use cv::image_buf_attach::keys;
        for key in [
            keys::ycbcr_matrix(),
            keys::color_primaries(),
            keys::transfer_fn(),
            keys::color_space(),
        ] {
            self.buf.remove_attach(key);
        }
    }

    /// Reads the buffer's figures under a lock, for [`check_figures`]; `None` if it cannot be locked.
    pub(crate) fn figures(&self) -> Option<BufferFigures> {
        let _lock = self.lock_shared()?;
        let plane = |i: usize| PlaneFigures {
            base: !self.buf.plane_base_address(i).is_null(),
            stride: self.buf.plane_bytes_per_row(i),
            rows: self.buf.plane_height(i),
        };
        Some(BufferFigures {
            is_420v: self.buf.pixel_format() == cv::PixelFormat::_420V,
            planes: self.buf.plane_count(),
            luma: plane(0),
            chroma: plane(1),
        })
    }

    /// Locks the buffer read-only for the call and passes its planes, or `None` if it cannot be locked or is not
    /// two-plane NV12. The lock is shared with other reads of the same buffer and released on every path, a panic in
    /// `f` included.
    pub(crate) fn read<R>(&self, f: impl FnOnce(Option<Planes<'_>>) -> R) -> R {
        let buf: &cv::PixelBuf = &self.buf;
        let Some(_lock) = self.lock_shared() else {
            return f(None);
        };
        let plane = |i: usize| -> Option<(&[u8], usize)> {
            let base = buf.plane_base_address(i);
            let stride = buf.plane_bytes_per_row(i);
            let len = stride.checked_mul(buf.plane_height(i))?;
            if base.is_null() || len == 0 || len > isize::MAX as usize {
                return None;
            }
            // SAFETY: while the base address is locked, CoreVideo guarantees plane `i` is mapped at `base` for
            // `bytes_per_row × plane_height` bytes, and `base` is not null. `len` is that product and at most
            // `isize::MAX`, as `from_raw_parts` requires. A `u8` slice needs no alignment. The slice borrows `buf` and
            // is only used inside `f`, before `_lock` drops, and nothing writes the buffer while it is shared (see
            // `Sync` above).
            Some((unsafe { std::slice::from_raw_parts(base, len) }, stride))
        };
        if !self.is_420v() {
            return f(None);
        }
        match (plane(0), plane(1)) {
            (Some((y, y_stride)), Some((uv, uv_stride))) => f(Some(Planes {
                y,
                y_stride,
                uv,
                uv_stride,
            })),
            _ => f(None),
        }
    }
}

/// One plane as `decode` sees it under a lock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlaneFigures {
    /// The base address was not null.
    pub base: bool,
    /// Bytes per row.
    pub stride: usize,
    /// Rows in the plane.
    pub rows: usize,
}

/// What `decode` checks of a buffer before it becomes a picture.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BufferFigures {
    /// Pixel format `420v`.
    pub is_420v: bool,
    pub planes: usize,
    pub luma: PlaneFigures,
    pub chroma: PlaneFigures,
}

/// Checks that a `width`×`height` picture can be read the way `with_luma` and `to_nv12` read it: two-plane `420v`,
/// both base addresses present, rows at least the width apart in both planes, and at least `height` luma rows and
/// `height / 2` chroma rows.
pub(crate) fn check_figures(
    f: &BufferFigures,
    width: usize,
    height: usize,
) -> Result<(), &'static str> {
    if !f.is_420v || f.planes != 2 {
        return Err("picture buffer is not two-plane 420v");
    }
    if !f.luma.base || !f.chroma.base {
        return Err("picture buffer has no base address");
    }
    if f.luma.stride < width || f.chroma.stride < width {
        return Err("picture buffer rows are narrower than the picture");
    }
    if f.luma.rows < height || f.chroma.rows < height / 2 {
        return Err("picture buffer has fewer rows than the picture");
    }
    Ok(())
}

/// A share of a buffer's read-only base address lock; the last share to drop unlocks it.
struct SharedLock<'a>(&'a PixelBuffer);

impl Drop for SharedLock<'_> {
    fn drop(&mut self) {
        let mut readers = self.0.readers();
        *readers = readers.saturating_sub(1);
        if *readers == 0 {
            // SAFETY: balances the one successful lock call `lock_shared` made when the count went from 0 to 1, with
            // the same flags; made with `readers` held, so no other lock or unlock call on this buffer runs at once.
            // CoreVideo asks that each lock be balanced by an unlock with the same flags and does not ask that both
            // calls come from the same thread.
            unsafe { CVPixelBufferUnlockBaseAddress(&self.0.buf, LOCK_READ_ONLY) };
        }
    }
}

/// The slot the decode callback fills: shared with VideoToolbox through the session's output reference.
#[derive(Default)]
struct Slot {
    /// Token of the decode call this result belongs to; 0 means empty.
    token: usize,
    status: i32,
    frame: Option<PixelBuffer>,
}

/// The output callback. VideoToolbox passes back the session-level pointer (`slot`) and the per-call pointer, which
/// carries a token rather than an address.
extern "C" fn on_decoded(
    slot: *mut Mutex<Slot>,
    token: *mut c_void,
    status: os::Status,
    _flags: vt::DecodeInfoFlags,
    image: Option<&cv::ImageBuf>,
    _pts: cm::Time,
    _duration: cm::Time,
) {
    // SAFETY: `slot` is `Arc::as_ptr` of the slot owned by the `DecodeSession` that created this VideoToolbox
    // session. The session is invalidated in `DecodeSession::drop` before that `Arc` is released, and after
    // invalidation VideoToolbox makes no more callbacks, so the pointer is valid whenever this runs. Only shared
    // access is taken, through the mutex.
    let Some(slot) = (unsafe { slot.cast_const().as_ref() }) else {
        return;
    };
    if let Ok(mut slot) = slot.lock() {
        slot.token = token.addr();
        slot.status = status.0;
        slot.frame = image.map(|image| PixelBuffer::new(image.retained()));
    }
}

/// What a decoded or scaled picture's buffer must be: `420v`, IOSurface-backed and, with a `size`, that wide and high. With
/// `own_range` it may be `420f` too: VideoToolbox then takes the one of the two that is the stream's own.
fn picture_attributes(size: Option<(u16, u16)>, own_range: bool) -> arc::R<cf::DictionaryMut> {
    use cv::pixel_buffer::keys;
    let mut attrs = cf::DictionaryMut::with_capacity(4);
    attrs.insert(keys::io_surf_props(), &cf::Dictionary::new());
    let video = cv::PixelFormat::_420V.to_cf_number();
    if own_range {
        let full = cv::PixelFormat::_420F.to_cf_number();
        let either = cf::ArrayOf::<cf::Number>::from_slice(&[video, full]);
        attrs.insert(keys::pixel_format(), either.as_ref());
    } else {
        attrs.insert(keys::pixel_format(), video.as_ref());
    }
    if let Some((width, height)) = size {
        attrs.insert(keys::width(), &cf::Number::from_i32(i32::from(width)));
        attrs.insert(keys::height(), &cf::Number::from_i32(i32::from(height)));
    }
    attrs
}

/// A VideoToolbox decompression session for one set of parameters, decoding synchronously to `420v`.
///
/// Two knowing differences from the prototype. The port does not check that a decoded buffer has an IOSurface: cidre
/// offers that call only with its `io_surface` feature, and both this session and the scaler's pool ask for
/// IOSurface backing. The format description carries only the `avcC` or `hvcC` box, so a `colr` box in the sample
/// entry is not passed on to VideoToolbox.
pub(crate) struct DecodeSession {
    session: arc::R<vt::DecompressionSession>,
    format: arc::R<cm::VideoFormatDesc>,
    slot: Arc<Mutex<Slot>>,
    last_token: usize,
}

// SAFETY: the session, format description and slot are only used through `&mut self` or `&self` of this one owner,
// so never from two threads at once; VideoToolbox sessions may be called from any thread. The callback reaches the
// slot only through its mutex.
unsafe impl Send for DecodeSession {}

impl DecodeSession {
    /// Makes a session for `codec` at the coded size from the stream's `avcC` or `hvcC` record. The hardware decoder
    /// is required, as in the prototype: a software fallback would cost far more CPU than the analysis budget allows.
    /// With a `size` (width, height) VideoToolbox stretches the whole coded picture to it on its way out.
    pub(crate) fn new(
        codec: Codec,
        width: u16,
        height: u16,
        record: &[u8],
        size: Option<(u16, u16)>,
    ) -> Result<Self, String> {
        Self::with(codec, width, height, record, size, false)
    }

    /// [`new`](Self::new), whose pictures keep the stream's own range: `420v`, or `420f` for a full-range one.
    pub(crate) fn in_own_range(
        codec: Codec,
        width: u16,
        height: u16,
        record: &[u8],
        size: (u16, u16),
    ) -> Result<Self, String> {
        Self::with(codec, width, height, record, Some(size), true)
    }

    fn with(
        codec: Codec,
        width: u16,
        height: u16,
        record: &[u8],
        size: Option<(u16, u16)>,
        own_range: bool,
    ) -> Result<Self, String> {
        let (codec, atom) = match codec {
            Codec::H264 => (cm::VideoCodec::H264, cf::str!(c"avcC")),
            Codec::H265 => (cm::VideoCodec::HEVC, cf::str!(c"hvcC")),
        };
        let record =
            cf::Data::from_slice(record).ok_or("decoder configuration record too large")?;
        let atoms = cf::Dictionary::with_keys_values(&[atom.as_ref()], &[record.as_ref()])
            .ok_or("could not build the format description")?;
        let ext = cf::DictionaryOf::<cm::FormatDescExtKey, cf::Type>::with_keys_values(
            &[cm::FormatDescExtKey::sample_desc_ext_atoms()],
            &[atoms.as_ref()],
        );
        let format =
            cm::VideoFormatDesc::video(codec, i32::from(width), i32::from(height), Some(&ext))
                .map_err(|e| {
                    format!("VideoToolbox refused the parameters (status {})", e.0.get())
                })?;

        let attrs = picture_attributes(size, own_range);
        let required =
            vt::decompression_properties::video_decoder_specification::require_hardware_accelerated_video_decoder();
        let spec = cf::Dictionary::with_keys_values(
            &[required.as_ref()],
            &[cf::Boolean::value_true().as_ref()],
        )
        .ok_or("could not build the decoder specification")?;

        let slot = Arc::new(Mutex::new(Slot::default()));
        let callback =
            vt::DecompressionOutputCbRecord::new(Arc::as_ptr(&slot).cast_mut(), Some(on_decoded));
        let mut session =
            vt::DecompressionSession::new(&format, Some(&spec), Some(&attrs), Some(&callback))
                .map_err(|e| {
                    format!("no hardware decoder for this stream (status {})", e.0.get())
                })?;
        if size.is_some() {
            use vt::pixel_transfer_properties::{keys, scaling_mode};
            let stretch = cf::Dictionary::with_keys_values(
                &[keys::scaling_mode().as_ref()],
                &[scaling_mode::normal().as_ref()],
            )
            .ok_or("could not build the scaling mode")?;
            session
                .set_prop(
                    vt::decompression_properties::keys::pixel_transfer_props(),
                    Some(stretch.as_ref()),
                )
                .map_err(|e| format!("could not set the scaling mode (status {})", e.0.get()))?;
        }
        Ok(Self {
            session,
            format,
            slot,
            last_token: 0,
        })
    }

    /// Tells VideoToolbox this session's work is not real time, so the hardware decoder favours sessions that are
    /// (analysis, live viewing) over it. A hint: VideoToolbox may ignore it, and refusing it is not an error.
    pub(crate) fn not_real_time(&mut self) {
        let _ = self.session.set_prop(
            vt::decompression_properties::keys::real_time(),
            Some(cf::Boolean::value_false().as_ref()),
        );
    }

    /// Decodes one length-prefixed access unit and returns its picture.
    ///
    /// With neither asynchronous decompression nor temporal processing requested, VideoToolbox calls the output
    /// callback before `VTDecompressionSessionDecodeFrame` returns, one picture per unit, in decode order.
    pub(crate) fn decode(&mut self, data: &[u8]) -> Result<PixelBuffer, String> {
        let sample = self.sample(data)?;
        // Tokens start at 1 so that 0 marks an empty slot.
        let token = self.last_token.wrapping_add(1).max(1);
        self.last_token = token;
        if let Ok(mut slot) = self.slot.lock() {
            *slot = Slot::default();
        }
        let mut info = vt::DecodeInfoFlags::default();
        // SAFETY: `sample` is a valid sample buffer for this session's format. The per-call pointer is a token made
        // without provenance and is never dereferenced: the callback only reads its address. The callback writes into
        // the heap slot shared through `Arc`, not into this stack frame, so a callback that VideoToolbox made late
        // (after this returns, which it does not do with these flags) would still write to live memory; its token
        // would not match a later call's, and that call would report "no picture" instead of taking a stale one.
        let result = unsafe {
            self.session.decode_frame(
                &sample,
                vt::DecodeFrameFlags::default(),
                std::ptr::without_provenance_mut::<c_void>(token),
                &mut info,
            )
        };
        result.map_err(|e| {
            format!(
                "VideoToolbox could not decode the unit (status {})",
                e.0.get()
            )
        })?;
        let mut slot = self
            .slot
            .lock()
            .map_err(|_| "decoder state poisoned".to_string())?;
        let slot = std::mem::take(&mut *slot);
        if slot.token != token {
            return Err("VideoToolbox returned no picture".to_string());
        }
        if slot.status != 0 {
            return Err(format!(
                "VideoToolbox could not decode the unit (status {})",
                slot.status
            ));
        }
        let mut frame = slot.frame.ok_or("VideoToolbox returned no picture")?;
        frame.clear_geometry();
        Ok(frame)
    }

    /// Wraps a copy of `data` (the compressed unit, not a picture) in a one-sample `CMSampleBuffer`.
    fn sample(&self, data: &[u8]) -> Result<arc::R<cm::SampleBuf>, String> {
        let fail = |e: os::Error| {
            format!(
                "could not wrap the unit for VideoToolbox (status {})",
                e.0.get()
            )
        };
        let mut block = cm::BlockBuf::with_mem_block(data.len()).map_err(fail)?;
        block
            .as_mut_slice()
            .map_err(fail)?
            .get_mut(..data.len())
            .ok_or("could not wrap the unit for VideoToolbox")?
            .copy_from_slice(data);
        let sizes = [data.len()];
        let mut out = None;
        // SAFETY: CMSampleBufferCreate with one sample, no timing entries and one size entry: `sizes` outlives the
        // call and holds exactly `num_sample_size_entries` values, the block buffer and format description are valid,
        // and `out` is a valid place for the result.
        unsafe {
            cm::SampleBuf::create_in(
                None,
                Some(&block),
                true,
                None,
                std::ptr::null(),
                Some(&self.format),
                1,
                0,
                std::ptr::null(),
                1,
                sizes.as_ptr(),
                &mut out,
            )
        }
        .map_err(fail)?;
        out.ok_or_else(|| "could not wrap the unit for VideoToolbox".to_string())
    }
}

impl Drop for DecodeSession {
    fn drop(&mut self) {
        // Tear the session down before `slot` is released, so no callback can follow.
        self.session.invalidate();
    }
}

/// Scales decoded pictures to the analysis size with a pixel transfer session, into a pool of at most 8 buffers.
pub(crate) struct Scaler {
    session: arc::R<vt::PixelTransferSession>,
    pool: arc::R<cv::PixelBufPool>,
    limit: arc::R<cf::Dictionary>,
    width: usize,
    height: usize,
}

// SAFETY: the transfer session, pool and dictionary are used only through `&mut self` of this one owner, never from
// two threads at once; CoreVideo pools and VideoToolbox sessions may be called from any thread.
unsafe impl Send for Scaler {}

/// What [`Scaler::scale`] or [`Scaler::scale_ref`] made.
pub(crate) enum Scaled {
    /// The picture at the analysis size.
    Picture(PixelBuffer),
    /// The source is already at the analysis size (only from [`Scaler::scale_ref`]).
    Same,
    /// All 8 pool buffers are still held by pictures.
    PoolFull,
}

impl Scaler {
    pub(crate) fn new(width: u16, height: u16) -> Result<Self, String> {
        let attrs = picture_attributes(Some((width, height)), false);
        let pool = cv::PixelBufPool::new(None, Some(&attrs))
            .map_err(|e| format!("could not make the picture pool (status {})", e.0.get()))?;
        let limit = cf::Dictionary::with_keys_values(
            &[cv::pixel_buffer_pool::aux_attr_keys::allocation_threashold().as_ref()],
            &[cf::Number::from_i32(POOL_SIZE as i32).as_ref()],
        )
        .ok_or("could not build the pool limit")?;
        let mut session = vt::PixelTransferSession::new().map_err(|e| {
            format!(
                "could not make the pixel transfer session (status {})",
                e.0.get()
            )
        })?;
        session
            .set_scaling_normal()
            .map_err(|e| format!("could not set the scaling mode (status {})", e.0.get()))?;
        Ok(Self {
            session,
            pool,
            limit,
            width: usize::from(width),
            height: usize::from(height),
        })
    }

    /// Returns `src` itself if it is already at the analysis size, otherwise a scaled copy made on the GPU.
    pub(crate) fn scale(&mut self, src: PixelBuffer) -> Result<Scaled, String> {
        match self.scale_ref(&src)? {
            Scaled::Same => Ok(Scaled::Picture(src)),
            other => Ok(other),
        }
    }

    /// Scales `src` without consuming it: returns [`Scaled::Same`] if `src` is already at the analysis size,
    /// otherwise a scaled copy from the pool.
    pub(crate) fn scale_ref(&mut self, src: &PixelBuffer) -> Result<Scaled, String> {
        if (src.width(), src.height()) == (self.width, self.height) {
            return Ok(Scaled::Same);
        }
        let dst = match self.pool.pixel_buf_with_aux_attrs(Some(&self.limit)) {
            Ok(dst) => dst,
            Err(e) if e == cv::err::WOULD_EXCEED_ALLOCATION_THRESHOLD => {
                return Ok(Scaled::PoolFull);
            }
            Err(e) => {
                return Err(format!(
                    "could not take a pool buffer (status {})",
                    e.0.get()
                ));
            }
        };
        src.with_cv(|src| self.session.transfer(src, &dst))
            .map_err(|e| format!("could not scale the picture (status {})", e.0.get()))?;
        let mut dst = PixelBuffer::new(dst);
        dst.clear_geometry();
        Ok(Scaled::Picture(dst))
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        self.session.invalidate();
    }
}
