//! A voice made about as loud as a camera takes without clipping. A camera's speaker is small and stands outdoors, and
//! people hold a phone at any distance: heard on a real camera, a voice at about -12 dBFS with peaks at -1 was clear,
//! and the same voice 9 dB quieter was too quiet.
use crate::RATE;
use std::f32::consts::PI;

/// Nothing goes above this: -1 dBFS.
const CEILING: f32 = 0.891;
/// How loud a voice comes out while it sounds, in dBFS, however loud it came in. With its pauses, and with what the limiter
/// takes, real speech is at -12 to -16 on the whole.
const TARGET: f32 = -7.;
/// How much of a difference in loudness is left: an eighth.
const RATIO: f32 = 8.;
/// Below this, in dBFS, it is a room and not a voice, and is lifted less and less.
const ROOM: f32 = -50.;
/// The most a voice is lifted, in dB.
const LIFT: f32 = 32.;
/// Samples between two looks at how loud it is: 1 ms.
const STEP: u32 = 16;

/// How much of the way a value goes in one sample to get most of it done in `ms`.
fn pace(ms: f32) -> f32 {
    1. - (-1_000. / (ms * RATE as f32)).exp()
}

/// Makes one person's voice ready for a camera's speaker, block by block, with nothing held back.
pub struct Voice {
    /// Takes out what lies below a voice and only moves a small speaker: rumble, wind, a hand on the phone.
    high_pass: HighPass,
    /// How loud it is now, as power: the mean of a few hundredths of a second, and that let down slowly, so that the gain
    /// holds between two syllables.
    mean: f32,
    power: f32,
    /// The gain now, and where it is going.
    gain: f32,
    wanted: f32,
    /// How far the limiter holds it down.
    held: f32,
    count: u32,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            high_pass: HighPass::new(250.),
            mean: 0.,
            power: 0.,
            gain: 1.,
            wanted: 1.,
            held: 1.,
            count: 0,
        }
    }
}

impl Voice {
    /// The next samples, made ready in place.
    pub fn process(&mut self, samples: &mut [i16]) {
        let (window, fall) = (pace(15.), pace(80.));
        let (up, down) = (pace(30.), pace(3.));
        let release = pace(60.);
        for sample in samples {
            let x = self.high_pass.next(f32::from(*sample) / 32_768.);
            self.mean += (x * x - self.mean) * window;
            self.power = self.mean.max(self.power * (1. - fall));
            if self.count.is_multiple_of(STEP) {
                self.wanted = lift(10. * self.power.max(1e-10).log10());
            }
            self.count = self.count.wrapping_add(1);
            self.gain +=
                (self.wanted - self.gain) * if self.wanted > self.gain { up } else { down };
            let y = x * self.gain;
            // The limiter lets go slowly and takes hold at once, so no sample gets past it.
            self.held += (1. - self.held) * release;
            if y.abs() * self.held > CEILING {
                self.held = CEILING / y.abs();
            }
            *sample = (y * self.held * 32_767.) as i16;
        }
    }
}

/// The gain for a voice that is this loud, in dBFS.
fn lift(level: f32) -> f32 {
    let wanted = |level: f32| (TARGET + (level - TARGET) / RATIO - level).min(LIFT);
    let db = if level >= ROOM {
        wanted(level)
    } else {
        (wanted(ROOM) - 2. * (ROOM - level)).max(0.)
    };
    10f32.powf(db / 20.)
}

/// A second-order Butterworth high-pass.
struct HighPass {
    b: [f32; 3],
    a: [f32; 2],
    state: [f32; 2],
}
impl HighPass {
    fn new(hertz: f32) -> Self {
        let turn = 2. * PI * hertz / RATE as f32;
        let (sin, cos) = turn.sin_cos();
        let alpha = sin / 2f32.sqrt();
        let a0 = 1. + alpha;
        let b = (1. + cos) / 2. / a0;
        Self {
            b: [b, -2. * b, b],
            a: [-2. * cos / a0, (1. - alpha) / a0],
            state: [0.; 2],
        }
    }
    fn next(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.state[0];
        self.state[0] = self.b[1] * x - self.a[0] * y + self.state[1];
        self.state[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The short tone that says somebody is about to speak: two soft notes going up, and a moment of quiet. 0.35 s.
pub fn tone() -> Vec<i16> {
    let note = |hertz: f32| {
        const LONG: usize = 2_080;
        (0..LONG).map(move |n| {
            // 20 ms to come and go, or it clicks.
            let edge = (n.min(LONG - 1 - n) as f32 / 320.).min(1.);
            let soft = 0.5 - 0.5 * (PI * edge).cos();
            let turn = 2. * PI * hertz * n as f32 / RATE as f32;
            (turn.sin() * soft * 0.35 * 32_767.) as i16
        })
    };
    let quiet = std::iter::repeat_n(0, 1_440);
    note(660.).chain(note(880.)).chain(quiet).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something like a voice: a buzz with its overtones that comes and goes four times a second, this loud.
    fn speech(dbfs: f32) -> Vec<i16> {
        let mut out: Vec<f32> = (0..4 * RATE)
            .map(|n| {
                let t = n as f32 / RATE as f32;
                let buzz: f32 = (1..20)
                    .map(|k| (2. * PI * 180. * k as f32 * t).sin() / k as f32)
                    .sum();
                buzz * (2. * PI * 2. * t).sin().powi(2)
            })
            .collect();
        let level = 10f32.powf(dbfs / 20.) / rms(&out);
        out.iter_mut().for_each(|x| *x *= level);
        out.iter().map(|x| (x * 32_767.) as i16).collect()
    }
    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt()
    }
    /// How loud it came out on the whole, and its highest peak, in dBFS, after the first half second.
    fn made(mut samples: Vec<i16>) -> (f32, f32) {
        let mut voice = Voice::default();
        for block in samples.chunks_mut(320) {
            voice.process(block);
        }
        let out: Vec<f32> = samples[8_000..]
            .iter()
            .map(|x| f32::from(*x) / 32_768.)
            .collect();
        let peak = out.iter().fold(0f32, |a, b| a.max(b.abs()));
        (20. * rms(&out).log10(), 20. * peak.log10())
    }

    #[test]
    fn a_voice_comes_out_about_as_loud_from_near_and_from_far_and_never_clips() {
        for dbfs in [-38., -28., -18., -10.] {
            let (mean, peak) = made(speech(dbfs));
            assert!((-17.0..=-12.).contains(&mean), "{dbfs}: {mean} dBFS");
            assert!(peak <= -0.95, "{dbfs}: a peak of {peak} dBFS");
        }
        // The loudest there can be, from the first sample on.
        let mut square: Vec<i16> = (0..16_000)
            .map(|n| if n / 16 % 2 == 0 { i16::MAX } else { i16::MIN })
            .collect();
        Voice::default().process(&mut square);
        assert!(square.iter().all(|x| x.unsigned_abs() <= 29_200));
    }

    #[test]
    fn a_quiet_room_stays_quiet_and_rumble_is_taken_out() {
        // Something like noise, at -65 dBFS.
        let mut seed = 1u32;
        let room = (0..32_000).map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            ((seed >> 16) as i16 >> 10) & !1
        });
        let (mean, _) = made(room.collect());
        assert!(mean < -45., "{mean} dBFS");
        let rumble =
            (0..32_000).map(|n| ((n as f32 / 16_000. * 2. * PI * 30.).sin() * 3_000.) as i16);
        let (mean, _) = made(rumble.collect());
        assert!(mean < -40., "{mean} dBFS");
    }

    #[test]
    fn the_tone_is_short_and_soft_and_begins_and_ends_in_silence() {
        let tone = tone();
        assert_eq!(tone.len(), 5_600);
        assert!(tone.iter().all(|x| x.unsigned_abs() < 12_000));
        assert_eq!(
            (tone[0], tone[2_079], tone[4_159], tone[5_599]),
            (0, 0, 0, 0)
        );
        assert!(tone.windows(2).all(|p| (p[1] - p[0]).abs() < 4_500));
    }
}
