//! The WebP encoder on decoder pictures: a picture held in a `CVPixelBuffer` encodes to the same bytes as a CPU copy
//! of its pixels, and the encoder keeps none of the decoder's pictures.

use super::encode::{Spec, encode};
use super::*;
use crate::{StillEncoder, WebpEncoder};
use sw_media::Codec;

/// More pictures than a decoder keeps alive (8), so a picture the encoder held on to would fill the pool.
const PICTURES: u32 = 12;

#[test]
fn decoder_and_cpu_copies_of_a_picture_encode_the_same() {
    let stream = encode(Spec {
        codec: Codec::H264,
        width: 704,
        height: 480,
        count: PICTURES,
        key_every: 20,
        reorder: false,
    });
    let mut dec = VtDecoder::new(None).unwrap();
    let pool_full = dec.pool_full_counter();
    let mut enc = WebpEncoder::new();
    let mut encoded = 0;
    for unit in &stream.units {
        // `Ok(None)` here would mean the pool was full: some earlier picture was still alive.
        let decoded = dec.decode(unit).unwrap().unwrap();
        assert!(decoded.pixel_buffer().is_some());
        let (y, uv) = decoded.to_nv12();
        let copy = Picture::from_nv12(0, 0, 640, 360, decoded.aspect(), y, uv).unwrap();
        for (width, quality) in [(320, 60), (640, 70)] {
            let from_buffer = enc.encode(&decoded, width, quality).unwrap();
            let from_cpu = enc.encode(&copy, width, quality).unwrap();
            assert_eq!(from_buffer, from_cpu, "{width} at {quality}");
        }
        encoded += 1;
    }
    assert_eq!(encoded, PICTURES);
    // Every unit gave a picture: the encoder kept none of the decoder's buffers alive.
    assert_eq!(pool_full.load(Ordering::Relaxed), 0);
    // Process-wide, as in `ordinary_reads_are_never_unreadable`: no test in this crate reads an unreadable buffer.
    assert_eq!(unreadable_reads(), 0);
}
