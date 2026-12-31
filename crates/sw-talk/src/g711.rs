//! G.711 (ITU-T G.711, 1988), its patents long gone: eight bits a sample at 8 kHz.
use std::f32::consts::PI;

/// Taps of the filter that keeps what 8 kHz can't carry from folding back into the voice.
const TAPS: usize = 47;

pub(crate) struct G711 {
    law: fn(i16) -> u8,
    filter: [f32; TAPS],
    /// The last samples at 16 kHz, newest last.
    past: [f32; TAPS],
    odd: bool,
    block: Vec<u8>,
}

impl G711 {
    pub fn new(law: fn(i16) -> u8) -> Self {
        // A windowed sinc that is down by half at 3.6 kHz.
        let cut = 3_600. / 16_000.;
        let mut filter = [0.; TAPS];
        for (n, tap) in filter.iter_mut().enumerate() {
            let x = n as f32 - (TAPS / 2) as f32;
            let sinc = if x == 0. {
                2. * cut
            } else {
                (2. * PI * cut * x).sin() / (PI * x)
            };
            let turn = 2. * PI * n as f32 / (TAPS - 1) as f32;
            *tap = sinc * (0.42 - 0.5 * turn.cos() + 0.08 * (2. * turn).cos());
        }
        let whole: f32 = filter.iter().sum();
        filter.iter_mut().for_each(|tap| *tap /= whole);
        Self {
            law,
            filter,
            past: [0.; TAPS],
            odd: false,
            block: Vec::with_capacity(160),
        }
    }

    pub fn push(&mut self, samples: &[i16]) -> Vec<Vec<u8>> {
        let mut out = vec![];
        for &sample in samples {
            self.past.copy_within(1.., 0);
            self.past[TAPS - 1] = sample.into();
            self.odd = !self.odd;
            if self.odd {
                continue;
            }
            let kept: f32 = self.past.iter().zip(&self.filter).map(|(a, b)| a * b).sum();
            // A float beyond the range becomes its end, never the other sign.
            self.block.push((self.law)(kept.round() as i16));
            if self.block.len() == 160 {
                out.push(std::mem::replace(&mut self.block, Vec::with_capacity(160)));
            }
        }
        out
    }
}

/// A-law: 13 bits, a sign, three bits of size and four of the rest, every other bit turned over.
pub(crate) fn alaw(sample: i16) -> u8 {
    let (sign, size) = if sample >= 0 {
        (0x80, sample >> 3)
    } else {
        (0, !sample >> 3)
    };
    // 12 bits, so the largest segment is 7.
    let segment = (16 - (size as u16 >> 5).leading_zeros()) as i16;
    let low = if segment < 2 {
        size >> 1
    } else {
        size >> segment
    };
    (sign | (segment << 4 | low & 15) as u8) ^ 0x55
}

/// µ-law: 14 bits with a bias, a sign, three bits of size and four of the rest, all turned over.
pub(crate) fn ulaw(sample: i16) -> u8 {
    let sign = if sample < 0 { 0x80 } else { 0 };
    let size = (i32::from(sample).abs().min(32_635) + 132) as u32;
    // At least 132, so the segment is never below zero.
    let segment = 24 - size.leading_zeros();
    !(sign | (segment << 4 | (size >> (segment + 3)) & 15) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alaw_back(byte: u8) -> i32 {
        let b = byte ^ 0x55;
        let (segment, low) = (i32::from(b >> 4 & 7), i32::from(b & 15));
        let size = match segment {
            0 => low * 16 + 8,
            s => (low * 16 + 264) << (s - 1),
        };
        if b & 0x80 != 0 { size } else { -size }
    }
    fn ulaw_back(byte: u8) -> i32 {
        let b = !byte;
        let size = ((i32::from(b & 15) * 8 + 132) << (b >> 4 & 7)) - 132;
        if b & 0x80 != 0 { -size } else { size }
    }

    #[test]
    fn both_laws_give_the_standards_words_and_come_back_close_to_every_sample() {
        let ends = [0, -1, 32_767, -32_768];
        assert_eq!(ends.map(alaw), [0xd5, 0x55, 0xaa, 0x2a]);
        assert_eq!(ends.map(ulaw), [0xff, 0x7f, 0x80, 0x00]);
        for sample in i16::MIN..=i16::MAX {
            let was = i32::from(sample);
            // Half a step: a step is a 16th of a segment, and 16 or 8 at the least.
            for (back, least) in [(alaw_back(alaw(sample)), 8), (ulaw_back(ulaw(sample)), 4)] {
                let room = (was.abs() + 132) / 32 + least;
                assert!((back - was).abs() <= room, "{was} came back as {back}");
            }
        }
    }

    #[test]
    fn half_the_samples_go_in_blocks_of_20_ms_and_what_8_khz_cannot_carry_is_left_out() {
        let wave = |hertz: f32| -> Vec<i16> {
            (0..16_000)
                .map(|n| ((2. * PI * hertz * n as f32 / 16_000.).sin() * 16_000.) as i16)
                .collect()
        };
        let loud = |hertz: f32| {
            let mut encoder = G711::new(alaw);
            let blocks: Vec<_> = wave(hertz)
                .chunks(77)
                .flat_map(|part| encoder.push(part))
                .collect();
            assert_eq!(blocks.len(), 50);
            assert!(blocks.iter().all(|b| b.len() == 160));
            let power = blocks[5..].iter().flatten();
            let power: f64 = power.map(|b| f64::from(alaw_back(*b)).powi(2)).sum();
            10. * (power / (45. * 160.) / (16_000f64.powi(2) / 2.)).log10()
        };
        assert!(loud(1_000.).abs() < 0.5, "{}", loud(1_000.));
        assert!(loud(3_000.).abs() < 1., "{}", loud(3_000.));
        assert!(loud(5_000.) < -40., "{}", loud(5_000.));
    }
}
