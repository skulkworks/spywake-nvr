//! The calls into libwebp: the only code in the WebP encoder allowed `unsafe`.

#![allow(unsafe_code)]

use libwebp_sys as sys;
use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;

/// Planes of a 4:2:0 picture in the layout libwebp reads: luma `width × height`, each chroma plane
/// `ceil(width / 2) × ceil(height / 2)` (libwebp reads `(height + 1) / 2` chroma rows), all tightly packed.
pub(super) struct Yuv420 {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

/// Encodes `planes` as lossy WebP at `quality` (0 to 100) with compression `method` (0 to 6).
///
/// libwebp runs on the calling thread (`thread_level` 0) and its output depends only on the planes and settings, so
/// the same input gives the same bytes. Returns libwebp's error in words if it fails.
pub(super) fn encode(planes: &mut Yuv420, quality: f32, method: c_int) -> Result<Vec<u8>, String> {
    let width = c_int::try_from(planes.width).map_err(|_| "width too large".to_string())?;
    let height = c_int::try_from(planes.height).map_err(|_| "height too large".to_string())?;
    let uv_width = planes.width.div_ceil(2);
    // These lengths are what keeps libwebp's reads inside the planes, so an overflow is a refusal, not a clamp.
    let sizes = planes
        .width
        .checked_mul(planes.height)
        .zip(uv_width.checked_mul(planes.height.div_ceil(2)));
    let Some((y_len, uv_len)) = sizes else {
        return Err("picture too large".to_string());
    };
    if planes.y.len() != y_len || planes.u.len() != uv_len || planes.v.len() != uv_len {
        return Err("plane sizes do not match the picture".to_string());
    }
    let uv_stride = c_int::try_from(uv_width).map_err(|_| "width too large".to_string())?;

    // Zeroed first: `WebPConfigInitInternal` sets the preset's fields one by one and never writes the reserved
    // `use_delta_palette`, so without this one field would stay uninitialised.
    let mut config = MaybeUninit::<sys::WebPConfig>::zeroed();
    // SAFETY: zeroing initialises every field (integers, floats and the enum `image_hint`, whose 0 is `WEBP_HINT_DEFAULT`), and
    // `WebPConfigInitInternal` then overwrites the preset's values through a pointer to that owned, aligned struct. It
    // returns 0 on an ABI mismatch or a quality outside 0 to 100 (it ends with `WebPValidateConfig`); the config is
    // initialised either way, and is used only on success.
    let config = unsafe {
        if sys::WebPConfigInitInternal(
            config.as_mut_ptr(),
            sys::WebPPreset::WEBP_PRESET_DEFAULT,
            quality,
            sys::WEBP_ENCODER_ABI_VERSION as c_int,
        ) == 0
        {
            return Err(format!(
                "libwebp refused the configuration (encoder ABI version, or quality {quality} outside 0 to 100)"
            ));
        }
        config.assume_init()
    };
    let mut config = config;
    config.method = method;
    config.thread_level = 0;
    // SAFETY: `config` is an initialised config owned by this frame; libwebp only reads it.
    if unsafe { sys::WebPValidateConfig(&config) } == 0 {
        return Err("libwebp refused the configuration".to_string());
    }

    let mut picture = MaybeUninit::<sys::WebPPicture>::uninit();
    // SAFETY: as for the config: `WebPPictureInitInternal` clears and fills the whole struct, and returns 0 only on
    // an ABI mismatch. A cleared picture is YUV420 (`colorspace` 0), with no buffers and no writer.
    let mut picture = unsafe {
        if sys::WebPPictureInitInternal(
            picture.as_mut_ptr(),
            sys::WEBP_ENCODER_ABI_VERSION as c_int,
        ) == 0
        {
            return Err("libwebp refused the encoder ABI version".to_string());
        }
        picture.assume_init()
    };
    let mut out: Vec<u8> = Vec::new();
    picture.use_argb = 0;
    picture.colorspace = sys::WebPEncCSP::WEBP_YUV420;
    picture.width = width;
    picture.height = height;
    // libwebp reads the planes from our own buffers, which outlive the call; `memory_` stays null, so
    // `WebPPictureFree` below never frees them.
    picture.y = planes.y.as_mut_ptr();
    picture.u = planes.u.as_mut_ptr();
    picture.v = planes.v.as_mut_ptr();
    picture.y_stride = width;
    picture.uv_stride = uv_stride;
    picture.writer = Some(write);
    picture.custom_ptr = (&raw mut out).cast::<c_void>();

    // SAFETY: the config is valid; the picture's planes point into `planes`, each at least `stride × rows` bytes as
    // checked above, and stay alive and unmoved until `WebPEncode` returns; `custom_ptr` points at `out`, which only
    // `write` touches during the call. `WebPPictureFree` frees what libwebp allocated in the picture (nothing it does
    // not own) and resets the plane pointers, so none of ours is kept.
    let (ok, error) = unsafe {
        let ok = sys::WebPEncode(&config, &mut picture);
        let error = picture.error_code;
        sys::WebPPictureFree(&mut picture);
        (ok, error)
    };
    if ok == 0 {
        return Err(format!("libwebp failed: {error:?}"));
    }
    Ok(out)
}

/// libwebp's writer: appends each piece of the encoded file to the `Vec<u8>` in the picture's `custom_ptr`.
unsafe extern "C" fn write(
    data: *const u8,
    size: usize,
    picture: *const sys::WebPPicture,
) -> c_int {
    if size == 0 {
        return 1;
    }
    if data.is_null() || picture.is_null() {
        return 0;
    }
    // SAFETY: libwebp calls this only during `WebPEncode` in `encode`, with the picture set up there, whose
    // `custom_ptr` is the address of a live `Vec<u8>` nothing else touches during the call; `data` points at `size`
    // readable bytes for the duration of this call.
    let (out, bytes) = unsafe {
        (
            &mut *(*picture).custom_ptr.cast::<Vec<u8>>(),
            std::slice::from_raw_parts(data, size),
        )
    };
    // A failed allocation is reported to libwebp (which then fails the encode) rather than aborting.
    if out.try_reserve(size).is_err() {
        return 0;
    }
    out.extend_from_slice(bytes);
    1
}

/// The width and height in a WebP file's header, from libwebp's own reader.
pub(crate) fn info(bytes: &[u8]) -> Option<(usize, usize)> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: `bytes` is a live slice of `bytes.len()` bytes; libwebp writes the two ints.
    let ok = unsafe { sys::WebPGetInfo(bytes.as_ptr(), bytes.len(), &mut w, &mut h) };
    if ok == 0 {
        return None;
    }
    Some((usize::try_from(w).ok()?, usize::try_from(h).ok()?))
}

/// Test only: decodes a WebP file to tightly packed Y, U and V planes, with libwebp's decoder.
#[cfg(test)]
pub(super) fn decode_yuv(bytes: &[u8]) -> Option<Yuv420> {
    let (mut w, mut h, mut stride, mut uv_stride) = (0, 0, 0, 0);
    let (mut u, mut v) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: libwebp reads `bytes` and, on success, returns one allocation holding the three planes, with `u` and `v`
    // pointing into it and the strides set; it is read row by row within those strides, then freed once with
    // `WebPFree`.
    unsafe {
        let y = sys::WebPDecodeYUV(
            bytes.as_ptr(),
            bytes.len(),
            &mut w,
            &mut h,
            &mut u,
            &mut v,
            &mut stride,
            &mut uv_stride,
        );
        if y.is_null() {
            return None;
        }
        let (width, height) = (w as usize, h as usize);
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let copy = |base: *const u8, stride: c_int, w: usize, rows: usize| {
            let mut plane = Vec::with_capacity(w * rows);
            for row in 0..rows {
                plane.extend_from_slice(std::slice::from_raw_parts(
                    base.add(row * stride as usize),
                    w,
                ));
            }
            plane
        };
        let planes = Yuv420 {
            width,
            height,
            y: copy(y, stride, width, height),
            u: copy(u, uv_stride, cw, ch),
            v: copy(v, uv_stride, cw, ch),
        };
        sys::WebPFree(y.cast());
        Some(planes)
    }
}

/// Decodes a WebP file to packed RGB with libwebp's decoder (BT.601 video range, as libwebp defines it).
pub(crate) fn decode_rgb(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: on success libwebp returns one allocation of `w × h × 3` bytes, copied here and freed once.
    unsafe {
        let rgb = sys::WebPDecodeRGB(bytes.as_ptr(), bytes.len(), &mut w, &mut h);
        if rgb.is_null() {
            return None;
        }
        let (width, height) = (w as usize, h as usize);
        let out = std::slice::from_raw_parts(rgb, width * height * 3).to_vec();
        sys::WebPFree(rgb.cast());
        Some((width, height, out))
    }
}
