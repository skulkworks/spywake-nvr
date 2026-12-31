//! A talker's blocks on their way to the camera.
use super::Cut;
use std::time::Duration;
use sw_api::{MAX_EXACT, TALK_BLOCK_LIMITS, TALK_BLOCK_SAMPLES, TALK_RATE};
use sw_camera::talk::Speaker;
use sw_talk::{Codec, Encoder};
use tokio::time::Instant;

/// Samples the server sends at a time when it makes the sound itself.
pub(super) const BLOCK: usize = TALK_BLOCK_SAMPLES as usize;
pub(super) const BLOCK_TIME: Duration = Duration::from_millis(20);
/// How much later than the quickest a block may be. Without a limit, a line that stalls once keeps the talker behind for
/// good.
const LATE_US: i64 = 300_000;
/// How far ahead of the clock a talker's sound may run, so that nobody fills a camera with more than it can play.
const AHEAD_US: i64 = 500_000;
/// Two blocks that are less than this apart follow each other: a client's clock isn't that exact.
const JITTER_US: i64 = 40_000;
/// Silence after the last words. A camera plays what it has a while after it came, and one that is told it is over may
/// throw the rest away. It also pushes out what the encoder holds back.
const LAST: Duration = Duration::from_secs(1);

/// One binary message of a talker.
pub(super) struct Block {
    /// When its first sample was taken, on the talker's own clock.
    pub(super) at_us: i64,
    pub(super) samples: Vec<i16>,
    pub(super) came: Instant,
}
impl Block {
    /// Eight bytes of time, most significant first, then the samples, least significant byte first.
    pub(super) fn read(bytes: &[u8]) -> Option<Self> {
        let (at, sound) = bytes.split_first_chunk::<8>()?;
        let (samples, []) = sound.as_chunks::<2>() else {
            return None;
        };
        let at_us = i64::from_be_bytes(*at);
        // As every time in the API, which also leaves room to count on from it.
        let known = at_us.unsigned_abs() <= MAX_EXACT.unsigned_abs();
        (known && TALK_BLOCK_LIMITS.contains(&samples.len())).then(|| Self {
            at_us,
            samples: samples.iter().map(|s| i16::from_le_bytes(*s)).collect(),
            came: Instant::now(),
        })
    }
    fn long_us(&self) -> i64 {
        // At most 1,600 samples.
        self.samples.len() as i64 * 1_000_000 / i64::from(TALK_RATE)
    }
}

/// Which of the blocks are still worth saying. The talker's clock and ours are never compared, only how each runs on.
#[derive(Default)]
pub(super) struct Arrivals {
    /// The first block's time on both clocks.
    first: Option<(i64, Instant)>,
    /// The quickest any block came, against the first.
    best_us: i64,
    /// When the next is due on the talker's clock.
    next_us: i64,
}
impl Arrivals {
    /// How many samples are missing before this block, or None if it isn't to be said: too late, too early, or again.
    pub(super) fn take(&mut self, block: &Block) -> Option<u32> {
        let (first_us, came) = *self.first.get_or_insert_with(|| {
            self.next_us = block.at_us;
            (block.at_us, block.came)
        });
        let ran_us = i64::try_from(block.came.duration_since(came).as_micros()).ok()?;
        let at_us = block.at_us.checked_sub(first_us)?;
        let behind_us = ran_us.checked_sub(at_us)?;
        let gap_us = block.at_us.checked_sub(self.next_us)?;
        if gap_us < -JITTER_US || behind_us < -AHEAD_US {
            return None;
        }
        self.best_us = self.best_us.min(behind_us);
        if behind_us - self.best_us > LATE_US {
            return None;
        }
        let gap_us = if gap_us < JITTER_US { 0 } else { gap_us };
        // Blocks that follow each other are counted by their samples, so that a rough clock adds nothing up.
        self.next_us += gap_us + block.long_us();
        u32::try_from(gap_us * i64::from(TALK_RATE) / 1_000_000).ok()
    }
}

/// An open speaker, and what puts the voice into its format.
pub(super) struct Way {
    speaker: Speaker,
    encoder: Encoder,
    tick: u32,
    first: bool,
}
impl Way {
    pub(super) fn new(speaker: Speaker, encoder: Encoder) -> Self {
        Self {
            speaker,
            encoder,
            tick: 0,
            first: true,
        }
    }

    /// Sends samples, `gap` samples after the ones before. An error means that the camera is gone.
    pub(super) async fn say(&mut self, samples: &[i16], gap: u32) -> Result<(), ()> {
        let codec = self.encoder.codec();
        if gap > 0 {
            let ticks = u64::from(gap) * u64::from(codec.rate()) / u64::from(sw_talk::RATE);
            self.tick = self.tick.wrapping_add(ticks as u32);
            self.first = true;
        }
        for block in self.encoder.push(samples).map_err(|_| ())? {
            let sent = self.speaker.send(&block, self.tick, self.first).await;
            sent.map_err(|_| ())?;
            self.tick = self.tick.wrapping_add(codec.block());
            self.first = false;
        }
        Ok(())
    }

    /// Comes back when the camera has hung up.
    pub(super) async fn gone(&mut self) {
        self.speaker.gone().await;
    }

    /// Gives the camera time to play the last words, unless `cut` says that somebody waits, and hangs up.
    pub(super) async fn last_words(mut self, cut: Cut) {
        let silence = async {
            let end = Instant::now() + LAST;
            while Instant::now() < end && self.say(&[0; BLOCK], 0).await.is_ok() {
                tokio::time::sleep(BLOCK_TIME).await;
            }
        };
        tokio::select! {
            () = silence => {}
            _ = cut => {}
        }
        self.close().await;
    }

    pub(super) async fn close(self) {
        self.speaker.close().await;
    }
}

/// The format a camera is spoken to in, of those it takes. G.711 first: every camera that takes it takes it alike, while
/// AAC is packed in more than one way, and not every camera says how.
pub(super) fn choose(
    formats: &[sw_camera::talk::Format],
) -> Option<(&sw_camera::talk::Format, Codec)> {
    [
        ("PCMA", Codec::Alaw),
        ("PCMU", Codec::Ulaw),
        ("MPEG4-GENERIC", Codec::Aac),
    ]
    .into_iter()
    .filter(|(_, codec)| codec.available())
    .find_map(|(name, codec)| {
        let format = formats.iter().find(|f| {
            f.encoding == name
                && f.rate == codec.rate()
                && f.channels == 1
                && (codec != Codec::Aac || f.hbr)
        });
        Some((format?, codec))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_is_its_time_and_its_samples() {
        let mut bytes = 1_000_000_i64.to_be_bytes().to_vec();
        bytes.extend((0..320_i16).flat_map(|s| (s - 2).to_le_bytes()));
        let block = Block::read(&bytes).unwrap();
        assert_eq!((block.at_us, block.samples.len()), (1_000_000, 320));
        assert_eq!(block.samples[..4], [-2, -1, 0, 1]);
        let mut never = i64::MAX.to_be_bytes().to_vec();
        never.extend(&bytes[8..]);
        assert!(Block::read(&never).is_none());
        // Half a sample, too short, too long, and nothing but a time.
        bytes.push(0);
        for wrong in [bytes.len(), 8 + 158, 8, 3] {
            assert!(Block::read(&bytes[..wrong]).is_none(), "{wrong}");
        }
        bytes.resize(8 + 3202, 0);
        assert!(Block::read(&bytes).is_none());
    }

    /// Blocks of 20 ms, each with its time and when it came in milliseconds: the samples missing before it, or None.
    fn taken(blocks: &[(i64, u64)]) -> Vec<Option<u32>> {
        let start = Instant::now();
        let mut arrivals = Arrivals::default();
        let taken = blocks.iter().map(|(at, came)| {
            arrivals.take(&Block {
                // Some other clock altogether.
                at_us: 77_000_000_000 + at * 1_000,
                samples: vec![0; BLOCK],
                came: start + Duration::from_millis(*came),
            })
        });
        taken.collect()
    }

    #[test]
    fn late_blocks_are_dropped_and_the_rest_keep_their_time() {
        // A little rough on both clocks: nothing is missing.
        assert_eq!(taken(&[(0, 0), (22, 25), (39, 41), (60, 60)]), [Some(0); 4]);
        // The line stalls for half a second and then gives everything at once. What is over 0.3 s late goes, and
        // what follows says how much is missing.
        let stalled: Vec<_> = (0..40)
            .map(|n| (n * 20, (n as u64 * 20).max(520)))
            .collect();
        let stalled = taken(&[&[(-20, 0)], &stalled[..]].concat());
        // The first came at 0 for −20, so 220 ms is the first of the rest within 0.3 s of it.
        let dropped = stalled.iter().filter(|t| t.is_none()).count();
        assert_eq!(dropped, 10);
        assert_eq!(stalled[11], Some(200 * 16));
        assert!(stalled[12..].iter().all(|t| *t == Some(0)));
        // The same again, and one from before.
        assert_eq!(taken(&[(0, 0), (20, 20), (20, 21), (-60, 22)])[3], None);
        // Two seconds of sound in no time: half a second of it is taken.
        let flood: Vec<_> = (0..100).map(|n| (n * 20, 0)).collect();
        assert_eq!(taken(&flood).iter().flatten().count(), 26);
    }

    #[test]
    fn a_camera_with_many_formats_is_spoken_to_in_the_plainest() {
        let format = |encoding: &str, rate, channels, hbr| {
            sw_camera::talk::Format::new(encoding, rate, channels, hbr, 96)
        };
        let aac = format("MPEG4-GENERIC", 16_000, 1, true);
        let l16 = format("L16", 16_000, 1, false);
        let ulaw = format("PCMU", 8_000, 1, false);
        let many = [l16.clone(), aac.clone(), ulaw.clone()];
        assert_eq!(choose(&many), Some((&ulaw, Codec::Ulaw)));
        let only = [l16, aac.clone()];
        let here = cfg!(target_os = "macos").then_some((&aac, Codec::Aac));
        assert_eq!(choose(&only), here);
        // AAC at another rate, in stereo, or packed another way isn't what we make.
        for (rate, channels, hbr) in [(8_000, 1, true), (16_000, 2, true), (16_000, 1, false)] {
            assert_eq!(
                choose(&[format("MPEG4-GENERIC", rate, channels, hbr)]),
                None
            );
        }
    }
}
