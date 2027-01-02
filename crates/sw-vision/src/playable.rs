//! What a version of a recording for every browser needs that is plain arithmetic: its size, the order and times of its
//! pictures, which of them are left out, and where its fragments begin. The decoding and the encoding are the
//! computer's own (`apple/playable.rs`).

use std::collections::VecDeque;
use std::io;
use sw_media::{Parameters, SoundRun};

/// What the version may be at most.
#[derive(Clone, Copy, Debug)]
pub struct PlayableLimits {
    /// Pixels of the long side.
    pub long: u16,
    /// Pixels of the short side.
    pub short: u16,
    /// Pictures a second. A camera at most a twentieth over it keeps them all.
    pub fps: u32,
    /// About how many bits a second at the full size; a smaller picture gets fewer.
    pub bits: u32,
}

/// One encoded picture, to be written into the file.
#[derive(Clone, Debug)]
pub struct CodedPicture {
    /// Its NAL units, each after its length in 4 bytes.
    pub data: Vec<u8>,
    /// Whether it decodes by itself.
    pub key: bool,
    /// How long it is shown, in ticks of 90 kHz.
    pub ticks: u32,
}

/// A piece of the file, in the order it is to be written in.
pub enum PlayablePiece<'a> {
    /// A fragment of pictures, with what the file says of them, the same each time.
    Pictures(&'a Parameters, &'a [CodedPicture]),
    /// The recording's sound as it was, the first of it beginning with the first picture, to half a block.
    Sound(SoundRun),
}

/// What was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MadePlayable {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// The codec as browsers ask for it: `avc1.640028`.
    pub codec: String,
    /// From the first picture to the end of the last one.
    pub duration_us: u64,
    /// Pictures written.
    pub pictures: u64,
    /// Pictures of the recording that the decoder refused, or that could not be decoded without one it refused.
    pub refused: u64,
}

/// Why nothing was made.
#[derive(Debug, thiserror::Error)]
pub enum PlayableFault {
    /// There is no hardware encoder for it.
    #[error("no encoder")]
    NoEncoder,
    /// It was told to stop.
    #[error("stopped")]
    Stopped,
    /// Reading the recording or writing the file failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The decoder or the encoder gave up, or the recording changes its format.
    #[error("{0}")]
    Failed(String),
}

/// The size for a recording of `width`×`height` whose pixels are `aspect` (across, down): with square pixels, inside the
/// limits, upright when the recording is, never enlarged in either direction, and even.
pub(crate) fn fit(
    (width, height): (u16, u16),
    (across, down): (u32, u32),
    limits: &PlayableLimits,
) -> (u16, u16) {
    let (full_w, full_h) = (f64::from(width), f64::from(height));
    let aspect = f64::from(across.max(1)) / f64::from(down.max(1));
    // Square pixels by making one side shorter, never the other one longer.
    let (w, h) = if aspect > 1.0 {
        (full_w, full_h / aspect)
    } else {
        (full_w * aspect, full_h)
    };
    let (long, short) = (f64::from(limits.long), f64::from(limits.short));
    let scale = (long / w.max(h)).min(short / w.min(h)).min(1.0);
    let even = |v: f64, full: u16| {
        // Casts of a value that is between 0 and the recording's own side.
        let near = ((v * scale / 2.0).round() * 2.0) as u16;
        near.min(full & !1).max(2)
    };
    (even(w, width), even(h, height))
}

/// Bits a second for a picture of this size. Fewer for a smaller one, though more for each of its pixels.
pub(crate) fn bits((width, height): (u16, u16), limits: &PlayableLimits) -> u32 {
    let full = f64::from(limits.long) * f64::from(limits.short);
    let share = (f64::from(width) * f64::from(height) / full).min(1.0);
    (f64::from(limits.bits) * share.powf(0.75)) as u32
}

/// Microseconds as ticks of 90 kHz.
pub(crate) fn ticks(us: i64) -> i64 {
    us.saturating_mul(9).saturating_add(50).div_euclid(100)
}

/// Pictures coded out of order wait until this many others have come after them. Recordings in use reorder by 1 to 4.
const WAITING: usize = 4;
/// A key picture this much later than the picture before it ended begins after a gap.
const GAP_US: i64 = 250_000;
/// The longest a picture's own duration is believed.
const LONGEST_US: i64 = 2_000_000;
/// How long a picture is shown when nothing says it.
const USUAL_US: i64 = 50_000;
/// Two pictures closer than this are one.
const CLOSEST_US: i64 = 1_000;

/// Puts decoded pictures into the order they are shown in, on a timeline that begins at 0 and has no gaps.
pub(crate) struct Timeline<P> {
    /// What is taken off the recording's times.
    shift: Option<i64>,
    /// Pictures shown before this can't be decoded: they refer to what came before the key picture the decoder started at.
    floor: i64,
    /// The latest picture so far, and how long after the one before it.
    latest: i64,
    spacing: i64,
    /// Whether the times are taken as they come, and a stretch begins with the next picture.
    given: bool,
    begins: bool,
    /// The end of the latest picture.
    end: i64,
    waiting: VecDeque<(i64, P)>,
    ready: VecDeque<(i64, P)>,
    last: Option<i64>,
}

impl<P> Timeline<P> {
    pub(crate) fn new() -> Self {
        Self {
            shift: None,
            floor: 0,
            latest: 0,
            spacing: USUAL_US,
            given: false,
            begins: false,
            end: 0,
            waiting: VecDeque::new(),
            ready: VecDeque::new(),
            last: None,
        }
    }

    /// A stretch begins with the next picture, and from here on times are those of the timeline.
    pub(crate) fn begins(&mut self) {
        (self.given, self.begins) = (true, true);
        self.shift.get_or_insert(0);
    }

    /// The next picture in the recording's order, before it is decoded: its time, or `None` when it can't be decoded and is
    /// to be left out. `own_us` is how long it says it is shown, `fresh` whether the decoder starts at it.
    pub(crate) fn next(
        &mut self,
        wall_us: i64,
        own_us: i64,
        key: bool,
        fresh: bool,
    ) -> Option<i64> {
        let own = if (1..=LONGEST_US).contains(&own_us) {
            own_us
        } else {
            self.spacing.min(LONGEST_US)
        };
        let Some(shift) = self.shift else {
            self.shift = Some(wall_us);
            self.end = own;
            return Some(0);
        };
        let mut time = wall_us.saturating_sub(shift);
        let far = self
            .end
            .saturating_add(GAP_US.max(self.spacing.saturating_mul(3)));
        // No picture shown later comes before a key picture, so an earlier one means the clock was put back.
        let apart = match self.given {
            true => std::mem::take(&mut self.begins),
            false => key && (time > far || time <= self.latest),
        };
        if apart {
            if !self.given {
                self.shift = Some(wall_us.saturating_sub(self.end));
                time = self.end;
            }
            self.ready.extend(self.waiting.drain(..));
        }
        if apart || fresh {
            self.floor = time;
        }
        if time < self.floor {
            return None;
        }
        if time > self.latest {
            if !apart {
                self.spacing = time - self.latest;
            }
            self.latest = time;
        }
        self.end = self.end.max(time.saturating_add(own));
        Some(time)
    }

    /// The picture of that time, decoded.
    pub(crate) fn decoded(&mut self, time: i64, picture: P) {
        let at = self.waiting.partition_point(|(t, _)| *t <= time);
        self.waiting.insert(at, (time, picture));
        if self.waiting.len() > WAITING {
            self.ready.extend(self.waiting.pop_front());
        }
    }

    /// The next picture to be shown, once it is certain.
    pub(crate) fn shown(&mut self) -> Option<(i64, P)> {
        while let Some((time, picture)) = self.ready.pop_front() {
            if self.last.is_none_or(|last| time >= last + CLOSEST_US) {
                self.last = Some(time);
                return Some((time, picture));
            }
        }
        None
    }

    /// No more will come: what waits is certain. Returns the end of the last picture.
    pub(crate) fn finish(&mut self) -> i64 {
        self.ready.extend(self.waiting.drain(..));
        self.end
    }
}

/// Leaves pictures out evenly when a recording has more a second than wanted. It counts pictures and looks only at their
/// average spacing, so a camera whose times jitter loses none.
pub(crate) struct Thinner {
    /// The shortest average spacing wanted, in microseconds.
    wanted: f64,
    average: f64,
    last: Option<i64>,
    /// Pictures come since the last one kept, and what was left over then.
    come: f64,
}

impl Thinner {
    pub(crate) fn new(fps: u32) -> Self {
        let wanted = 1e6 / f64::from(fps.max(1));
        Self {
            wanted,
            average: wanted,
            last: None,
            come: 0.0,
        }
    }

    /// Whether the picture shown at `time` is kept.
    pub(crate) fn keep(&mut self, time: i64) -> bool {
        if let Some(last) = self.last {
            let apart = ((time - last) as f64).clamp(0.0, 100_000.0);
            self.average += (apart - self.average) / 30.0;
        }
        self.last = Some(time);
        // One of every so many is kept.
        let mut every = self.wanted / self.average.max(1.0);
        if every <= 1.05 {
            self.come = 0.0;
            return true;
        }
        if (every - every.round()).abs() < 0.1 {
            every = every.round();
        }
        self.come += 1.0;
        let keep = self.come + 1e-6 >= every;
        if keep {
            self.come = (self.come - every).max(0.0);
        }
        keep
    }
}

/// The longest fragment, in ticks.
pub(crate) const FRAGMENT_TICKS: i64 = 180_000;

/// Says which pictures must be key pictures so that no fragment is longer than 2 seconds.
#[derive(Default)]
pub(crate) struct Keys {
    begun: Option<i64>,
}

impl Keys {
    /// Whether the picture shown from `tick` to `end` must begin a fragment.
    pub(crate) fn at(&mut self, tick: i64, end: i64) -> bool {
        let key = self.begun.is_none_or(|begun| end - begun > FRAGMENT_TICKS);
        if key {
            self.begun = Some(tick);
        }
        key
    }
}

/// An encoded picture with the tick it is shown at.
pub(crate) struct Timed {
    pub data: Vec<u8>,
    pub key: bool,
    pub tick: i64,
}

/// Gathers encoded pictures into fragments that each begin with a key picture.
#[derive(Default)]
pub(crate) struct Fragments {
    held: Vec<Timed>,
}

impl Fragments {
    /// Adds a picture; a key picture ends the fragment before it, which is returned.
    pub(crate) fn add(&mut self, picture: Timed) -> Option<Vec<CodedPicture>> {
        let done = picture.key.then(|| self.take(picture.tick)).flatten();
        self.held.push(picture);
        done
    }

    /// The fragment being gathered, whose last picture ends at `end`.
    pub(crate) fn take(&mut self, end: i64) -> Option<Vec<CodedPicture>> {
        let held = std::mem::take(&mut self.held);
        let ends: Vec<i64> = held.iter().skip(1).map(|p| p.tick).chain([end]).collect();
        let done = held.into_iter().zip(ends).map(|(p, end)| CodedPicture {
            ticks: u32::try_from(end - p.tick).unwrap_or(0),
            data: p.data,
            key: p.key,
        });
        Some(done.collect::<Vec<_>>()).filter(|f| !f.is_empty())
    }
}

/// The recording's sound, held until the pictures it belongs to are encoded.
#[derive(Default)]
pub(crate) struct Heard {
    held: VecDeque<SoundRun>,
}

impl Heard {
    /// Takes the next run.
    pub(crate) fn add(&mut self, run: SoundRun) {
        self.held.push_back(run);
    }

    /// The next run that begins before the tick `end`, where `first` is the tick of the file's first picture. What was heard
    /// before that picture is gone with the ones that were refused.
    pub(crate) fn next(&mut self, first: i64, end: i64) -> Option<SoundRun> {
        loop {
            let mut run = self.held.pop_front_if(|run| ticks(run.at_us) < end)?;
            // How long after the file's first picture it begins.
            let mut after = ticks(run.at_us) - first;
            let long = |ticks: u32| i64::from(ticks) * 90_000 / i64::from(run.rate.max(1));
            let gone = run.samples.iter().take_while(|block| {
                let early = after < 0 && -after * 2 > long(block.ticks);
                after += if early { long(block.ticks) } else { 0 };
                early
            });
            let gone = gone.count();
            let before = run
                .samples
                .drain(..gone)
                .map(|block| u64::from(block.ticks));
            run.at += before.sum::<u64>();
            if !run.samples.is_empty() {
                return Some(run);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: PlayableLimits = PlayableLimits {
        long: 1920,
        short: 1080,
        fps: 30,
        bits: 4_000_000,
    };

    #[test]
    fn the_size_fits_keeps_its_proportions_and_is_never_larger() {
        let square = |w, h| fit((w, h), (1, 1), &LIMITS);
        assert_eq!(square(3840, 2160), (1920, 1080));
        assert_eq!(square(2160, 3840), (1080, 1920));
        assert_eq!(square(2560, 1920), (1440, 1080));
        assert_eq!(square(4096, 1800), (1920, 844));
        assert_eq!(square(3000, 3000), (1080, 1080));
        assert_eq!(square(640, 360), (640, 360));
        assert_eq!(square(1279, 719), (1278, 718));
        // Pixels that aren't square: one side gets shorter, neither longer.
        assert_eq!(fit((704, 480), (10, 11), &LIMITS), (640, 480));
        assert_eq!(fit((1440, 1080), (4, 3), &LIMITS), (1440, 810));
        assert_eq!(fit((3840, 2160), (0, 0), &LIMITS), (1920, 1080));
    }

    #[test]
    fn a_smaller_picture_gets_fewer_bits() {
        assert_eq!(bits((1920, 1080), &LIMITS), 4_000_000);
        assert_eq!(bits((1080, 1920), &LIMITS), 4_000_000);
        assert_eq!(bits((960, 540), &LIMITS), 1_414_213);
    }

    /// Runs pictures given as (time in ms, key) through a timeline; each says it is shown for 50 ms.
    fn shown(units: &[(i64, bool)]) -> (Vec<(i64, usize)>, i64) {
        let mut line = Timeline::new();
        let mut out = Vec::new();
        for (n, (ms, key)) in units.iter().enumerate() {
            if let Some(time) = line.next(7_000_000 + ms * 1000, 50_000, *key, n == 0) {
                line.decoded(time, n);
            }
            out.extend(std::iter::from_fn(|| line.shown()));
        }
        let end = line.finish();
        out.extend(std::iter::from_fn(|| line.shown()));
        let out = out.into_iter().map(|(t, n)| (t / 1000, n)).collect();
        (out, end / 1000)
    }

    #[test]
    fn pictures_coded_out_of_order_are_shown_in_order() {
        let units = [(0, true), (200, false), (100, false), (50, false)];
        let more = [(150, false), (250, true)];
        let (out, end) = shown(&[&units[..], &more].concat());
        assert_eq!(
            out,
            [(0, 0), (50, 3), (100, 2), (150, 4), (200, 1), (250, 5)]
        );
        assert_eq!(end, 300);
    }

    #[test]
    fn a_gap_is_closed_and_a_slow_camera_has_none() {
        let (out, end) = shown(&[(0, true), (50, false), (9000, true), (9050, false)]);
        assert_eq!(out, [(0, 0), (50, 1), (100, 2), (150, 3)]);
        assert_eq!(end, 200);
        // A clock put back is no different.
        let (out, _) = shown(&[(5000, true), (5050, false), (40, true), (90, false)]);
        assert_eq!(out, [(0, 0), (50, 1), (100, 2), (150, 3)]);
        // One picture a second, every other one a key picture.
        let slow: Vec<_> = (0..6).map(|n| (n * 1000, n % 2 == 0)).collect();
        let times: Vec<_> = shown(&slow).0.iter().map(|(t, _)| *t).collect();
        assert_eq!(times, [0, 1000, 2000, 3000, 4000, 5000]);
    }

    #[test]
    fn pictures_that_need_what_came_before_the_first_key_are_left_out() {
        // An open group: two pictures shown before the key follow it, at the start and after a gap.
        let units = [(100, true), (0, false), (50, false), (150, false)];
        let more = [(9100, true), (9000, false), (9050, false), (9150, false)];
        let (out, _) = shown(&[&units[..], &more].concat());
        assert_eq!(out, [(0, 0), (50, 3), (100, 4), (150, 7)]);
        // In the middle of a recording they are shown.
        let (out, _) = shown(&[
            (0, true),
            (50, false),
            (200, true),
            (100, false),
            (150, false),
        ]);
        assert_eq!(out.len(), 5);
    }

    /// How many of 450 pictures at `fps` are kept, and the longest run left out.
    fn kept(fps: f64, jitter: i64) -> (usize, usize) {
        let mut thin = Thinner::new(30);
        let times = (0..600i64).map(|n| (n as f64 * 1e6 / fps) as i64 + jitter * (n * 7 % 5 - 2));
        let kept: Vec<bool> = times.map(|t| thin.keep(t)).collect();
        // The first ones are for finding out how many come.
        let kept = &kept[150..];
        let longest = kept.split(|k| *k).map(<[bool]>::len).max().unwrap();
        (kept.iter().filter(|k| **k).count(), longest)
    }

    #[test]
    fn pictures_are_left_out_evenly_and_only_where_there_are_too_many() {
        for fps in [5.0, 15.0, 25.0, 29.97, 30.0, 30.3] {
            assert_eq!(kept(fps, 5000), (450, 0), "{fps}");
        }
        assert_eq!(kept(60.0, 2000), (225, 1));
        assert_eq!(kept(120.0, 0), (112, 3));
        let (count, longest) = kept(50.0, 2000);
        assert!((269..=272).contains(&count), "{count}");
        assert_eq!(longest, 1);
    }

    #[test]
    fn fragments_begin_with_a_key_and_last_two_seconds_at_most() {
        // 7 pictures a second, which 2 seconds don't divide evenly.
        let tick = |n: i64| ticks(n * 1_000_000 / 7);
        let (mut keys, mut fragments) = (Keys::default(), Fragments::default());
        let mut done = Vec::new();
        for n in 0..50 {
            let key = keys.at(tick(n), tick(n + 1));
            done.extend(fragments.add(Timed {
                data: vec![],
                key,
                tick: tick(n),
            }));
        }
        done.extend(fragments.take(tick(50)));
        for fragment in &done {
            assert!(fragment[0].key && fragment[1..].iter().all(|p| !p.key));
            let long: u32 = fragment.iter().map(|p| p.ticks).sum();
            assert!(i64::from(long) <= FRAGMENT_TICKS, "{long}");
        }
        let all: u32 = done.iter().flatten().map(|p| p.ticks).sum();
        assert_eq!(i64::from(all), tick(50));
        assert_eq!(done.iter().flatten().count(), 50);
        assert!(done.len() <= 5);
        assert!(fragments.take(0).is_none());
    }

    #[test]
    fn times_that_were_given_stay_as_they_are() {
        let mut line = Timeline::new();
        let mut out = vec![];
        // A picture that is shown longer before a gap, and after it two that need what came before the key.
        let units = [
            (0, true),
            (50, false),
            (130, true),
            (80, false),
            (180, false),
        ];
        for (n, (ms, key)) in units.into_iter().enumerate() {
            if n == 0 || n == 2 {
                line.begins();
            }
            if let Some(time) = line.next(ms * 1000, 50_000, key, n == 0) {
                line.decoded(time, n);
            }
        }
        let end = line.finish();
        out.extend(std::iter::from_fn(|| line.shown()));
        assert_eq!(out, [(0, 0), (50_000, 1), (130_000, 2), (180_000, 4)]);
        assert_eq!(end, 230_000);
    }

    #[test]
    fn sound_waits_for_its_pictures_and_begins_with_the_first_of_them() {
        let heard = || {
            let mut heard = Heard::default();
            // Blocks of 64 ms, four in each run.
            for n in 0..3 {
                let block = sw_media::SoundSample {
                    data: vec![].into(),
                    ticks: 1024,
                };
                heard.add(SoundRun {
                    at: n * 4096,
                    at_us: n as i64 * 256_000,
                    rate: 16_000,
                    samples: vec![block; 4],
                });
            }
            heard
        };
        let next = |heard: &mut Heard, first, end| {
            let next = || {
                heard
                    .next(first, end)
                    .map(|run| (run.at, run.samples.len()))
            };
            std::iter::from_fn(next).collect::<Vec<_>>()
        };
        let mut all = heard();
        assert_eq!(next(&mut all, 0, 23_000), [(0, 4)]);
        assert_eq!(next(&mut all, 0, i64::MAX), [(4096, 4), (8192, 4)]);
        // The first picture of the file is at 0.3 s, which is in the block that begins at 0.256 s and closer to its end.
        assert_eq!(next(&mut heard(), 27_000, i64::MAX), [(5120, 3), (8192, 4)]);
    }
}
