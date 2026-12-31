//! A stored WebP still as a PNG, for receivers that can't show WebP.

/// Most pixels a still may have to be written as a PNG: the file is about three bytes for each.
const MAX_PIXELS: usize = 1_000_000;
/// The most bytes one uncompressed deflate block holds.
const BLOCK: usize = 65_535;

/// The WebP still `webp` as a PNG file; `None` when it can't be read or has more than a million pixels.
///
/// The picture is written uncompressed, which PNG allows: about 170 KB for a 320×180 still. That spares a compressor,
/// and is nothing on a home network.
pub fn webp_to_png(webp: &[u8]) -> Option<Vec<u8>> {
    // Its size first, so a huge one is never decoded.
    let (width, height) = super::info(webp)?;
    if width == 0 || height == 0 || width.checked_mul(height)? > MAX_PIXELS {
        return None;
    }
    let (width, height, rgb) = super::decode_rgb(webp)?;
    // Each row starts with its filter: 0, none.
    let mut rows = Vec::with_capacity(rgb.len() + height);
    for row in rgb.chunks_exact(width * 3) {
        rows.push(0);
        rows.extend_from_slice(row);
    }

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&u32::try_from(width).ok()?.to_be_bytes());
    header.extend_from_slice(&u32::try_from(height).ok()?.to_be_bytes());
    // 8 bits a channel, RGB, and the only compression, filter and interlace methods (deflate, adaptive, none).
    header.extend_from_slice(&[8, 2, 0, 0, 0]);

    // A zlib stream of stored blocks.
    let mut data = vec![0x78, 0x01];
    let blocks = rows.len().div_ceil(BLOCK);
    for (i, block) in rows.chunks(BLOCK).enumerate() {
        let len = u16::try_from(block.len()).ok()?;
        data.push(u8::from(i + 1 == blocks));
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(!len).to_le_bytes());
        data.extend_from_slice(block);
    }
    data.extend_from_slice(&adler32(&rows).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, body) in [(b"IHDR", &header[..]), (b"IDAT", &data), (b"IEND", &[])] {
        png.extend_from_slice(&u32::try_from(body.len()).ok()?.to_be_bytes());
        let checked = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(body);
        let crc = crc32(&png[checked..]);
        png.extend_from_slice(&crc.to_be_bytes());
    }
    Some(png)
}

/// zlib's checksum (RFC 1950).
fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 bytes is the most that can be summed before the sums could overflow.
    for part in bytes.chunks(5552) {
        for &byte in part {
            a += u32::from(byte);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    (b << 16) | a
}

/// PNG's checksum (ISO 3309), a bit at a time.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_their_published_check_values() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn a_still_keeps_its_pixels() {
        let luma = (0..320 * 180).map(|i| (16 + i % 200) as u8).collect();
        let chroma = (0..320 * 90).map(|i| (90 + i / 320) as u8).collect();
        let picture =
            crate::Picture::from_nv12(1, 1, 320, 180, 320.0 / 180.0, luma, chroma).unwrap();
        let webp = crate::StillEncoder::encode(&mut crate::WebpEncoder::new(), &picture, 320, 80)
            .unwrap()
            .bytes;
        let (width, height, rgb) = crate::webp::decode_rgb(&webp).unwrap();
        let png = webp_to_png(&webp).unwrap();
        assert_eq!(&png[..16], b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
        assert_eq!(&png[16..24], &[0, 0, 1, 64, 0, 0, 0, 180]);
        // Read the stored blocks back: signature 8, IHDR 25, IDAT's length and name 8, zlib header 2.
        let (mut at, mut rows, mut last) = (43, vec![], 0);
        while last == 0 {
            last = png[at];
            let len = usize::from(u16::from_le_bytes([png[at + 1], png[at + 2]]));
            rows.extend_from_slice(&png[at + 5..at + 5 + len]);
            at += 5 + len;
        }
        assert_eq!((width, height, rows.len()), (320, 180, 180 * 961));
        let pixels: Vec<u8> = rows.chunks(961).flat_map(|r| r[1..].to_vec()).collect();
        assert!(pixels == rgb, "the pixels differ");
        assert!(webp_to_png(b"not a picture").is_none());
    }
}
