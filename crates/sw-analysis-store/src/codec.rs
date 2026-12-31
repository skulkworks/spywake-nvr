use crate::{SampleRow, StoreError};
use sw_geom::Us;

/// Encoded byte length of a single sample entry.
pub(crate) const SAMPLE_BYTES: usize = 15;

/// Encodes `samples` into the 15-byte-per-sample little-endian chunk format relative to `start_us`.
///
/// Each entry holds `dt_us` (`u32`, `sample.at_us - start_us`), `x`, `y`, `w`, `h`, `confidence`
/// (`u16` each), and `flags` (`u8`, bit 0 set when `measured`, bit 1 when `still` (schema 6), all other bits zero).
///
/// An empty slice encodes to an empty byte vector. Returns [`StoreError::BadChunk`] if any sample
/// precedes `start_us`, if `sample.at_us - start_us` exceeds `u32::MAX` or overflows `i64`, or if
/// timestamps are not in nondecreasing order. This function does not enforce the 256-sample SQLite
/// chunk cap; [`crate::AnalysisStore::apply`] enforces chunk splitting.
pub fn encode_chunk(start_us: Us, samples: &[SampleRow]) -> Result<Vec<u8>, StoreError> {
    let byte_len = samples
        .len()
        .checked_mul(SAMPLE_BYTES)
        .ok_or(StoreError::BadChunk)?;
    let mut out = Vec::with_capacity(byte_len);
    let mut prev_dt: Option<u32> = None;
    for sample in samples {
        let diff = sample
            .at_us
            .checked_sub(start_us)
            .ok_or(StoreError::BadChunk)?;
        let dt = u32::try_from(diff).map_err(|_| StoreError::BadChunk)?;
        if prev_dt.is_some_and(|p| dt < p) {
            return Err(StoreError::BadChunk);
        }
        prev_dt = Some(dt);
        out.extend_from_slice(&dt.to_le_bytes());
        out.extend_from_slice(&sample.x.to_le_bytes());
        out.extend_from_slice(&sample.y.to_le_bytes());
        out.extend_from_slice(&sample.w.to_le_bytes());
        out.extend_from_slice(&sample.h.to_le_bytes());
        out.extend_from_slice(&sample.confidence.to_le_bytes());
        out.push(u8::from(sample.measured) | u8::from(sample.still) << 1);
    }
    Ok(out)
}

/// Decodes `count` samples from `data` relative to `start_us`.
///
/// `count == 0` with empty `data` returns an empty vector. Returns [`StoreError::BadChunk`] if
/// `data.len() != count * 15` (or `count * 15` overflows), if any reserved flag bit (`flags & !0b11`)
/// is set, if `dt_us` values decrease, or if `start_us + dt_us` overflows `i64`.
pub fn decode_chunk(start_us: Us, count: usize, data: &[u8]) -> Result<Vec<SampleRow>, StoreError> {
    let expected_len = count
        .checked_mul(SAMPLE_BYTES)
        .ok_or(StoreError::BadChunk)?;
    if data.len() != expected_len {
        return Err(StoreError::BadChunk);
    }
    let (chunks, remainder) = data.as_chunks::<SAMPLE_BYTES>();
    if !remainder.is_empty() || chunks.len() != count {
        return Err(StoreError::BadChunk);
    }
    let mut out = Vec::with_capacity(count);
    let mut prev_dt: Option<u32> = None;
    for entry in chunks {
        let [
            d0,
            d1,
            d2,
            d3,
            x0,
            x1,
            y0,
            y1,
            w0,
            w1,
            h0,
            h1,
            c0,
            c1,
            flags,
        ] = *entry;
        if flags & !0b11 != 0 {
            return Err(StoreError::BadChunk);
        }
        let dt = u32::from_le_bytes([d0, d1, d2, d3]);
        if prev_dt.is_some_and(|p| dt < p) {
            return Err(StoreError::BadChunk);
        }
        prev_dt = Some(dt);
        let at_us = start_us
            .checked_add(i64::from(dt))
            .ok_or(StoreError::BadChunk)?;
        out.push(SampleRow {
            at_us,
            x: u16::from_le_bytes([x0, x1]),
            y: u16::from_le_bytes([y0, y1]),
            w: u16::from_le_bytes([w0, w1]),
            h: u16::from_le_bytes([h0, h1]),
            confidence: u16::from_le_bytes([c0, c1]),
            measured: (flags & 1) != 0,
            still: (flags & 0b10) != 0,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at_us: Us, measured: bool) -> SampleRow {
        SampleRow {
            at_us,
            x: 10,
            y: 20,
            w: 30,
            h: 40,
            confidence: 50,
            measured,
            still: false,
        }
    }

    #[test]
    fn empty_chunk_round_trip() {
        let encoded = encode_chunk(1_000, &[]).unwrap();
        assert!(encoded.is_empty());
        let decoded = decode_chunk(1_000, 0, &encoded).unwrap();
        assert!(decoded.is_empty());
    }

    #[test]
    fn encode_rejects_before_start_overflow_and_decreasing() {
        let before = [sample(999, true)];
        assert!(matches!(
            encode_chunk(1_000, &before),
            Err(StoreError::BadChunk)
        ));

        let too_far = [sample(1_000 + i64::from(u32::MAX) + 1, true)];
        assert!(matches!(
            encode_chunk(1_000, &too_far),
            Err(StoreError::BadChunk)
        ));

        let decreasing = [sample(1_200, true), sample(1_100, false)];
        assert!(matches!(
            encode_chunk(1_000, &decreasing),
            Err(StoreError::BadChunk)
        ));

        let sub_overflow = [sample(i64::MAX, true)];
        assert!(matches!(
            encode_chunk(i64::MIN, &sub_overflow),
            Err(StoreError::BadChunk)
        ));
    }

    #[test]
    fn decode_rejects_reserved_flags_decreasing_dt_and_overflow() {
        let mut bytes = encode_chunk(1_000, &[sample(1_000, true), sample(2_000, false)]).unwrap();
        bytes[14] = 0x04;
        assert!(matches!(
            decode_chunk(1_000, 2, &bytes),
            Err(StoreError::BadChunk)
        ));

        let mut bad_order =
            encode_chunk(1_000, &[sample(1_000, true), sample(2_000, false)]).unwrap();
        bad_order[0..4].copy_from_slice(&5_000u32.to_le_bytes());
        assert!(matches!(
            decode_chunk(1_000, 2, &bad_order),
            Err(StoreError::BadChunk)
        ));

        let valid = encode_chunk(0, &[sample(10, true)]).unwrap();
        assert!(matches!(
            decode_chunk(i64::MAX, 1, &valid),
            Err(StoreError::BadChunk)
        ));
    }

    #[test]
    fn the_still_bit_round_trips_as_bit_1() {
        let still = SampleRow {
            still: true,
            ..sample(1_000, true)
        };
        let predicted_still = SampleRow {
            still: true,
            ..sample(2_000, false)
        };
        let samples = [still, predicted_still, sample(3_000, true)];
        let bytes = encode_chunk(1_000, &samples).unwrap();
        assert_eq!(
            [bytes[14], bytes[29], bytes[44]],
            [0b11, 0b10, 0b01],
            "bit 0 measured, bit 1 still"
        );
        assert_eq!(decode_chunk(1_000, 3, &bytes).unwrap(), samples);
        // Every other bit is still reserved, and refused.
        for bit in 2..8 {
            let mut bad = bytes.clone();
            bad[14] |= 1 << bit;
            assert!(matches!(
                decode_chunk(1_000, 3, &bad),
                Err(StoreError::BadChunk)
            ));
        }
    }
}
