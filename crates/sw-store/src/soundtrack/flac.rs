//! G.711 as FLAC, which every player takes where many are silent for G.711 itself. Nothing is lost.
//!
//! - **Samples are written out one by one** instead of being predicted. So a block's size follows from the number of its
//!   samples alone, and a file's size is known before any of its sound is read. G.711 leaves the lowest two bits of every
//!   sample empty in µ-law and the lowest three in A-law. Those are left out, which makes 14 or 13 bits a sample.
//! - **All blocks have as many samples,** and the track's description says how many. macOS finds no sound in the track
//!   otherwise, and Safari doesn't even play the pictures.

/// The two kinds of G.711.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Law {
    /// µ-law.
    Mu,
    /// A-law.
    A,
}
impl Law {
    /// The sample of 16 bits a byte stands for.
    pub fn sample(self, byte: u8) -> i16 {
        match self {
            Self::Mu => {
                let b = !byte;
                let t = (((i16::from(b) & 0x0f) << 3) + 0x84) << ((b & 0x70) >> 4);
                if b & 0x80 != 0 { 0x84 - t } else { t - 0x84 }
            }
            Self::A => {
                let b = byte ^ 0x55;
                let (low, segment) = ((i16::from(b) & 0x0f) << 4, (b & 0x70) >> 4);
                let t = match segment {
                    0 => low + 8,
                    _ => (low + 0x108) << (segment - 1),
                };
                if b & 0x80 != 0 { t } else { -t }
            }
        }
    }
    /// How many of the lowest bits are empty in every sample.
    pub fn empty(self) -> u32 {
        match self {
            Self::Mu => 2,
            Self::A => 3,
        }
    }
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    held: u32,
    count: u32,
}
impl Bits {
    /// The lowest `bits` of `value`, at most 16.
    fn put(&mut self, value: u32, bits: u32) {
        self.held = self.held << bits | value & ((1 << bits) - 1);
        self.count += bits;
        while self.count >= 8 {
            self.count -= 8;
            self.out.push((self.held >> self.count) as u8);
        }
    }
    fn align(&mut self) {
        if self.count > 0 {
            self.put(0, 8 - self.count);
        }
    }
}

fn crc(data: &[u8], polynomial: u32, bits: u32) -> u32 {
    let (top, mask) = (1 << (bits - 1), (1 << bits) - 1);
    data.iter().fold(0, |mut c, byte| {
        c ^= u32::from(*byte) << (bits - 8);
        for _ in 0..8 {
            c = (if c & top != 0 {
                c << 1 ^ polynomial
            } else {
                c << 1
            }) & mask;
        }
        c
    })
}

/// A number as FLAC writes it, in the way of UTF-8, up to 31 bits.
fn number(value: u32, out: &mut Vec<u8>) {
    if value < 0x80 {
        return out.push(value as u8);
    }
    // Each further byte has 6 bits, and the first one loses a bit for it.
    let more = (1..5).find(|n| value < 1 << (5 * n + 6)).unwrap_or(5);
    let first = (0xff00u32 >> (more + 1)) as u8;
    out.push(first | (value >> (6 * more)) as u8);
    for n in (0..more).rev() {
        out.push(0x80 | (value >> (6 * n)) as u8 & 0x3f);
    }
}

/// What stands before a block's samples. macOS plays a file as silence when the rate isn't in here, though the format allows
/// to leave it out.
fn header(at: u32, rate: u32, channels: u8, samples: u16) -> Vec<u8> {
    let code = match rate {
        8_000 => 4,
        16_000 => 5,
        22_050 => 6,
        24_000 => 7,
        32_000 => 8,
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        // In Hz, or in tens of it, behind the block's size.
        1..=65_535 => 13,
        _ => 14,
    };
    let mut out = vec![0xff, 0xf8, 0x70 | code, (channels - 1) << 4 | 0x08];
    number(at, &mut out);
    out.extend((samples - 1).to_be_bytes());
    match code {
        13 => out.extend((rate as u16).to_be_bytes()),
        14 => out.extend(((rate / 10) as u16).to_be_bytes()),
        _ => {}
    }
    out.push(crc(&out, 0x07, 8) as u8);
    out
}

fn finish(mut bits: Bits) -> Vec<u8> {
    bits.align();
    let sum = crc(&bits.out, 0x8005, 16) as u16;
    bits.out.extend(sum.to_be_bytes());
    bits.out
}

/// One block. `sound` has the samples of all channels after each other, each with at least `empty` empty bits, and `at` counts
/// the blocks before it.
pub(crate) fn block(at: u32, rate: u32, channels: u8, empty: u32, sound: &[i16]) -> Vec<u8> {
    let samples = sound.len() / usize::from(channels);
    let mut bits = Bits {
        out: header(at, rate, channels, samples as u16),
        ..Default::default()
    };
    for channel in 0..usize::from(channels) {
        bits.put(0b0000_0011, 8);
        bits.put(1, empty);
        for sample in sound.iter().skip(channel).step_by(usize::from(channels)) {
            bits.put((sample >> empty) as u32, 16 - empty);
        }
    }
    finish(bits)
}

/// How many bytes [`block`] makes of `samples` a channel.
pub(crate) fn size(at: u32, rate: u32, channels: u8, empty: u32, samples: u16) -> usize {
    let one = 8 + u64::from(empty) + u64::from(samples) * u64::from(16 - empty);
    let bytes = (one * u64::from(channels)).div_ceil(8);
    header(at, rate, channels, samples).len() + bytes as usize + 2
}

/// A block of silence, far smaller.
pub(crate) fn silence(at: u32, rate: u32, channels: u8, samples: u16) -> Vec<u8> {
    let mut bits = Bits {
        out: header(at, rate, channels, samples),
        ..Default::default()
    };
    for _ in 0..channels {
        bits.put(0, 8);
        bits.put(0, 16);
    }
    finish(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g711_bytes_stand_for_the_samples_of_the_standard() {
        let mu = |b| Law::Mu.sample(b);
        let a = |b| Law::A.sample(b);
        assert_eq!(
            [mu(0x00), mu(0x80), mu(0xff), mu(0x7f)],
            [-32124, 32124, 0, 0]
        );
        assert_eq!([a(0xd5), a(0x55), a(0xaa), a(0x2a)], [8, -8, 32256, -32256]);
        for law in [Law::Mu, Law::A] {
            assert!((0..=255).all(|b| law.sample(b) & ((1 << law.empty()) - 1) == 0));
        }
    }

    #[test]
    fn numbers_are_written_as_long_as_they_need() {
        let told = |v| {
            let mut out = vec![];
            number(v, &mut out);
            out
        };
        assert_eq!(told(0x7f), [0x7f]);
        assert_eq!(told(0x80), "\u{80}".as_bytes());
        assert_eq!(told(0x7ff), "\u{7ff}".as_bytes());
        assert_eq!(told(0x800), "\u{800}".as_bytes());
        assert_eq!(told(0xffff), "\u{ffff}".as_bytes());
        assert_eq!(told(0x10_ffff), "\u{10ffff}".as_bytes());
        assert_eq!(told(0x20_0000), [0xf8, 0x88, 0x80, 0x80, 0x80]);
        assert_eq!(told(0x7fff_ffff), [0xfd, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf]);
    }

    #[test]
    fn a_blocks_size_is_known_without_its_sound() {
        for law in [Law::Mu, Law::A] {
            let empty = law.empty();
            let sound: Vec<i16> = (0..2048).map(|n| law.sample((n * 7) as u8)).collect();
            for channels in [1, 2] {
                for (at, rate, samples) in [
                    (0, 8_000, 800),
                    (127, 16_000, 333),
                    (1 << 20, 11_025, 1_024),
                ] {
                    let data = &sound[..usize::from(samples) * usize::from(channels)];
                    let made = block(at, rate, channels, empty, data).len();
                    assert_eq!(made, size(at, rate, channels, empty, samples));
                    assert!(silence(at, rate, channels, samples).len() < made);
                }
            }
        }
    }
}
