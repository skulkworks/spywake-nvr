use crate::Rect;

/// Converts a unit-interval fraction to a 16-bit integer: `round(f64(clamp(f, 0, 1)) * 65535)`.
///
/// Rounds half away from zero (`f64::round`). `NaN` gives `0`.
pub fn quantise(f: f32) -> u16 {
    if f.is_nan() {
        return 0;
    }
    (f64::from(f.clamp(0.0, 1.0)) * 65535.0).round() as u16
}

/// Converts a 16-bit quantised value back to a fraction in `0.0..=1.0`: `q as f32 / 65535.0`.
pub fn dequantise(q: u16) -> f32 {
    f32::from(q) / 65535.0
}

impl Rect {
    /// The box on the 16-bit grid the wire uses, as `[x, y, w, h]`.
    ///
    /// `x = min(quantise(self.x), 65534)`, `right = max(quantise(self.right()), x + 1)`,
    /// `w = right - x`, and the same for `y` and `h`. For every `Rect`: `w >= 1`, `h >= 1`,
    /// `x + w <= 65535`, and `y + h <= 65535`.
    pub fn quantised(self) -> [u16; 4] {
        let x = quantise(self.x).min(65534);
        let right = quantise(self.right()).max(x.saturating_add(1));
        let w = right.saturating_sub(x);
        let y = quantise(self.y).min(65534);
        let bottom = quantise(self.bottom()).max(y.saturating_add(1));
        let h = bottom.saturating_sub(y);
        [x, y, w, h]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantise_round_trip() {
        assert_eq!(quantise(0.0), 0);
        assert_eq!(quantise(1.0), 65535);
        assert_eq!(quantise(0.5), 32768);
        assert_eq!(quantise(-0.1), 0);
        assert_eq!(quantise(1.5), 65535);
        assert_eq!(quantise(f32::NAN), 0);
        assert_eq!(dequantise(65535), 1.0);
    }

    #[test]
    fn quantise_f64_precision_and_all_u16_round_trips() {
        assert_eq!(quantise(0.0004959182), 32);
        for q in 0..=u16::MAX {
            assert_eq!(quantise(dequantise(q)), q);
        }
    }

    #[test]
    fn quantised_fits_the_wire() {
        let a = Rect::new(0.5, 0.5, 0.5, 0.5).unwrap();
        assert_eq!(a.quantised(), [32768, 32768, 32767, 32767]);

        let b = Rect::new(0.1, 0.1, 0.000001, 0.1).unwrap();
        assert_eq!(b.quantised(), [6554, 6554, 1, 6553]);

        let c = Rect::new(0.99999, 0.99999, 0.00001, 0.00001).unwrap();
        assert_eq!(c.quantised(), [65534, 65534, 1, 1]);

        let mut state: u64 = 0x5EED_CAFE_1234_5678;
        let mut next_unit = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let bits = (state >> 40) as u32;
            (bits as f32) / ((1u32 << 24) as f32)
        };

        let mut tested = 0usize;
        while tested < 10_000 {
            let x = next_unit();
            let y = next_unit();
            let w = next_unit();
            let h = next_unit();
            if let Ok(r) = Rect::new(x, y, w, h) {
                let [qx, qy, qw, qh] = r.quantised();
                assert!(qw >= 1);
                assert!(qh >= 1);
                assert!(u32::from(qx) + u32::from(qw) <= 65535);
                assert!(u32::from(qy) + u32::from(qh) <= 65535);
                tested += 1;
            }
        }
    }
}
