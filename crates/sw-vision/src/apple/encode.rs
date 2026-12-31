//! Test-only: synthetic H.264 and HEVC streams, encoded in the test with VideoToolbox's own encoders.
//!
//! Each picture is a grid of flat blocks whose luma is a function of the picture number and the block, so the value
//! expected at any block centre of any decoded picture can be computed independently of the decoder.

use cidre::{arc, cf, cm, cv, os, vt};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use sw_media::{AccessUnit, Codec, Parameters};

/// Columns and rows of pattern blocks over the coded picture.
pub(super) const COLS: usize = 8;
pub(super) const ROWS: usize = 4;

/// Luma of block (`bx`, `by`) in picture `n`: video range 16..=235, and at least 11 levels from the same block in the
/// pictures either side, so an off-by-one picture cannot pass. The step is kept small because a picture that changes
/// everywhere at once looks like a scene cut, and the hardware encoders then add key pictures of their own.
pub(super) fn luma(n: u32, bx: usize, by: usize) -> u8 {
    let block = (by * COLS + bx) as u32;
    (16 + (n * STEP + block * 53) % 220) as u8
}

/// Change of every block's luma from one picture to the next (modulo 220).
pub(super) const STEP: u32 = 11;

/// What to encode.
#[derive(Clone, Copy)]
pub(super) struct Spec {
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    pub count: u32,
    /// A key picture is forced at every multiple of this picture number.
    pub key_every: u32,
    /// Lets the encoder use B pictures (coded out of display order).
    pub reorder: bool,
}

/// An encoded stream: units in decode order, with the picture number (display order) of each.
pub(super) struct Stream {
    pub units: Vec<AccessUnit>,
    pub numbers: Vec<u32>,
}

#[derive(Default)]
struct Out {
    /// (length-prefixed data, key, picture number)
    units: Vec<(Vec<u8>, bool, u32)>,
    record: Option<Vec<u8>>,
    failed: Option<i32>,
}

extern "C" fn on_encoded(
    out: *mut Mutex<Out>,
    _frame: *mut c_void,
    status: os::Status,
    _flags: vt::EncodeInfoFlags,
    sample: Option<&cm::SampleBuf>,
) {
    // SAFETY: `out` is `Arc::as_ptr` of the collector that `encode` keeps alive until after the session is
    // invalidated, after which VideoToolbox makes no more callbacks. Only shared access is taken, through the mutex.
    let Some(out) = (unsafe { out.cast_const().as_ref() }) else {
        return;
    };
    let Ok(mut out) = out.lock() else {
        return;
    };
    let Some(sample) = sample.filter(|_| status.0 == 0) else {
        out.failed = Some(status.0);
        return;
    };
    let Some(block) = sample.data_buf() else {
        out.failed = Some(-1);
        return;
    };
    let mut data = vec![0u8; block.data_len()];
    if block.copy_to(0, &mut data).is_err() {
        out.failed = Some(-2);
        return;
    }
    if out.record.is_none() {
        out.record = sample
            .format_desc()
            .and_then(|f| f.avcc().or_else(|| f.hvcc()));
    }
    let number = u32::try_from(sample.pts().value).unwrap_or(u32::MAX);
    out.units.push((data, sample.is_key_frame(), number));
}

fn frame(width: usize, height: usize, n: u32) -> arc::R<cv::PixelBuf> {
    let attrs = cf::Dictionary::with_keys_values(
        &[cv::pixel_buffer::keys::io_surf_props()],
        &[cf::Dictionary::new().as_ref()],
    )
    .unwrap();
    let mut buf = cv::PixelBuf::new(width, height, cv::PixelFormat::_420V, Some(&attrs)).unwrap();
    let (bw, bh) = (width / COLS, height / ROWS);
    // SAFETY: the buffer is locked for writing for the whole fill and unlocked after; each plane slice covers exactly
    // `bytes_per_row × plane_height` bytes of a plane CoreVideo has mapped at its base address, and nothing else holds
    // the buffer yet.
    unsafe {
        assert_eq!(
            buf.lock_base_addr(cv::pixel_buffer::LockFlags::DEFAULT).0,
            0
        );
        for plane in 0..2 {
            let stride = buf.plane_bytes_per_row(plane);
            let rows = buf.plane_height(plane);
            let base = buf.plane_base_address(plane).cast_mut();
            let bytes = std::slice::from_raw_parts_mut(base, stride * rows);
            for (y, row) in bytes.chunks_mut(stride).enumerate() {
                for (x, px) in row.iter_mut().enumerate().take(width) {
                    *px = if plane == 0 {
                        luma(n, (x / bw).min(COLS - 1), (y / bh).min(ROWS - 1))
                    } else {
                        128
                    };
                }
            }
        }
        assert_eq!(
            buf.unlock_lock_base_addr(cv::pixel_buffer::LockFlags::DEFAULT)
                .0,
            0
        );
    }
    buf
}

/// Builds an `avc1` or `hvc1` sample entry around a decoder configuration record, as an MP4 muxer would.
pub(super) fn sample_entry(codec: Codec, width: u16, height: u16, record: &[u8]) -> Vec<u8> {
    let (kind, config) = match codec {
        Codec::H264 => (b"avc1", b"avcC"),
        Codec::H265 => (b"hvc1", b"hvcC"),
    };
    let mut e = Vec::new();
    e.extend_from_slice(&((86 + 8 + record.len()) as u32).to_be_bytes());
    e.extend_from_slice(kind);
    e.extend_from_slice(&[0; 6]);
    e.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    e.extend_from_slice(&[0; 16]);
    e.extend_from_slice(&width.to_be_bytes());
    e.extend_from_slice(&height.to_be_bytes());
    e.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    e.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    e.extend_from_slice(&[0; 4]);
    e.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    e.extend_from_slice(&[0; 32]); // compressorname
    e.extend_from_slice(&0x0018u16.to_be_bytes());
    e.extend_from_slice(&(-1i16).to_be_bytes());
    assert_eq!(e.len(), 86);
    e.extend_from_slice(&((8 + record.len()) as u32).to_be_bytes());
    e.extend_from_slice(config);
    e.extend_from_slice(record);
    e
}

/// Encodes `spec.count` pattern pictures at 20 per second.
pub(super) fn encode(spec: Spec) -> Stream {
    let (width, height) = (usize::from(spec.width), usize::from(spec.height));
    let codec = match spec.codec {
        Codec::H264 => cm::VideoCodec::H264,
        Codec::H265 => cm::VideoCodec::HEVC,
    };
    let out = Arc::new(Mutex::new(Out::default()));
    let mut session = vt::CompressionSession::new(
        u32::from(spec.width),
        u32::from(spec.height),
        codec,
        None,
        None,
        None,
        Some(on_encoded),
        Arc::as_ptr(&out).cast_mut(),
    )
    .unwrap();
    use vt::compression_props::keys;
    let set = |s: &mut arc::R<vt::CompressionSession>, key: &cf::String, value: &cf::Type| {
        s.set_prop(key, Some(value)).unwrap();
    };
    set(&mut session, keys::real_time(), cf::Boolean::value_false());
    set(
        &mut session,
        keys::allow_frame_reordering(),
        if spec.reorder {
            cf::Boolean::value_true()
        } else {
            cf::Boolean::value_false()
        },
    );
    set(
        &mut session,
        keys::max_key_frame_interval(),
        &cf::Number::from_i32(spec.key_every as i32),
    );
    set(
        &mut session,
        keys::avarage_bit_rate(),
        &cf::Number::from_i32(4_000_000),
    );
    set(
        &mut session,
        keys::expected_frame_rate(),
        &cf::Number::from_i32(20),
    );
    if spec.reorder && spec.codec == Codec::H264 {
        set(
            &mut session,
            keys::profile_lvl(),
            vt::compression_props::profile_level::h264::high_auto_lvl(),
        );
    }
    session.prepare().unwrap();
    let force = cf::DictionaryOf::<cf::String, cf::Type>::with_keys_values(
        &[vt::compression_props::frame_keys::force_key_frame()],
        &[cf::Boolean::value_true().as_ref()],
    );
    for n in 0..spec.count {
        let image = frame(width, height, n);
        let props = (n % spec.key_every == 0).then_some(force.as_ref());
        session
            .encode_frame(
                &image,
                cm::Time::new(i64::from(n), 20),
                cm::Time::new(1, 20),
                props,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
            .unwrap();
    }
    session.complete_all().unwrap();
    session.invalidate();
    drop(session);

    let out = std::mem::take(&mut *out.lock().unwrap());
    assert_eq!(out.failed, None, "encoder failed");
    let record = out.record.expect("encoder gave no parameter sets");
    let parameters = Arc::new(Parameters {
        codec: spec.codec,
        sample_entry: sample_entry(spec.codec, spec.width, spec.height, &record).into(),
        width: spec.width,
        height: spec.height,
    });
    let mut stream = Stream {
        units: Vec::new(),
        numbers: Vec::new(),
    };
    for (i, (data, key, number)) in out.units.into_iter().enumerate() {
        let i = i as i64;
        stream.units.push(AccessUnit {
            data: data.into(),
            parameters: Arc::clone(&parameters),
            key,
            wall_us: 1_700_000_000_000_000 + i * 50_000,
            arrival_us: 1_700_000_000_000_000 + i * 50_000,
            camera_tick: i * 4_500,
            sequence: 1_000 + i as u64,
            nominal_ticks: 4_500,
        });
        stream.numbers.push(number);
    }
    assert_eq!(
        stream.units.len(),
        spec.count as usize,
        "encoder dropped pictures"
    );
    stream
}
