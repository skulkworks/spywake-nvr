//! The parts an event's video is sent in, and one video made from them again. Nothing is re-encoded: a part is what the
//! archive's export gives, with its pictures' times moved onto the event's own clock. Sound has those times already
//! (`sw_store::SoundPart`).
//!
//! Players lay sound end to end whatever times it has, so a video with sound has no hole: where a part is missing, what comes
//! after it moves up, its pictures with their sound.

/// The archive's export writes its times in this many ticks a second.
const TICKS: i64 = 90_000;

/// A part isn't what the archive writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the video part is damaged")]
pub struct Damaged;
type Result<T> = std::result::Result<T, Damaged>;

/// A video's boxes, one after another: where each starts and ends.
fn boxes(mp4: &[u8]) -> Result<Vec<(usize, usize)>> {
    let (mut at, mut out) = (0, vec![]);
    while at < mp4.len() {
        let size = mp4.get(at..at + 4).and_then(|b| b.try_into().ok());
        let size = u32::from_be_bytes(size.ok_or(Damaged)?) as usize;
        let end = at.checked_add(size).filter(|end| *end <= mp4.len());
        let end = end.filter(|_| size >= 8).ok_or(Damaged)?;
        out.push((at, end));
        at = end;
    }
    Ok(out)
}

fn is(mp4: &[u8], at: usize, name: &[u8; 4]) -> bool {
    mp4.get(at + 4..at + 8) == Some(name)
}

/// Where the value behind the box `name` and its version is, in a picture's `moof`.
fn value_at(moof: &[u8], name: &[u8; 4]) -> Result<usize> {
    let at = moof.windows(4).position(|w| w == name).ok_or(Damaged)?;
    Ok(at + 8)
}

fn time_of(moof: &[u8]) -> Result<u64> {
    let at = value_at(moof, b"tfdt")?;
    let time = moof.get(at..at + 8).and_then(|b| b.try_into().ok());
    Ok(u64::from_be_bytes(time.ok_or(Damaged)?))
}

/// Whether a fragment is sound, which is the second track.
fn is_sound(moof: &[u8]) -> bool {
    value_at(moof, b"tfhd").is_ok_and(|at| moof.get(at..at + 4) == Some(&[0, 0, 0, 2]))
}

/// Moves every picture of a part `later_us` later, so the parts of an event follow each other.
pub fn shift(mp4: &mut [u8], later_us: i64) -> Result<()> {
    let later = later_us.max(0).saturating_mul(TICKS) / 1_000_000;
    for (at, end) in boxes(mp4)? {
        if is(mp4, at, b"moof") && !is_sound(&mp4[at..end]) {
            let time = time_of(&mp4[at..end])?.saturating_add(later.unsigned_abs());
            let t = at + value_at(&mp4[at..end], b"tfdt")?;
            mp4[t..t + 8].copy_from_slice(&time.to_be_bytes());
        }
    }
    Ok(())
}

/// A picture, or a fragment of sound.
struct Fragment<'a> {
    /// In ticks, or in samples of the sound.
    at: u64,
    sound: bool,
    bytes: &'a [u8],
}

/// A part taken apart.
struct Part<'a> {
    /// What comes before the pictures; the same in every part of one format.
    init: &'a [u8],
    fragments: Vec<Fragment<'a>>,
    /// The times of the first picture and the last.
    first: u64,
    last: u64,
    /// The samples before its sound, and up to the end of it.
    sound: Option<(u64, u64)>,
    /// How many of them are a second.
    rate: u64,
}

/// How long a fragment of sound is, in samples. The archive writes each block's length into it.
fn length(moof: &[u8]) -> Result<u64> {
    let at = value_at(moof, b"trun")?;
    let number = |at: usize| -> Result<u32> {
        let bytes = moof.get(at..at + 4).and_then(|b| b.try_into().ok());
        Ok(u32::from_be_bytes(bytes.ok_or(Damaged)?))
    };
    // One block alone has its flags before it, and several each their own.
    let (from, step) = match number(at - 4)? & 0xff_ffff {
        0x305 => (at + 12, 8),
        0x701 => (at + 8, 12),
        _ => return Err(Damaged),
    };
    let count = number(at)? as usize;
    (0..count).try_fold(0, |sum, n| Ok(sum + u64::from(number(from + n * step)?)))
}

fn split(mp4: &[u8]) -> Result<Part<'_>> {
    let all = boxes(mp4)?;
    let first = all.iter().position(|(at, _)| is(mp4, *at, b"moof"));
    let first = first.ok_or(Damaged)?;
    let (mut fragments, mut sound) = (vec![], None);
    // What stands for sound that was gone when the part was made has nothing in it.
    let full = |(at, _): &&(usize, usize)| !is(mp4, *at, b"free");
    let boxes: Vec<_> = all[first..].iter().filter(full).collect();
    for pair in boxes.chunks(2) {
        let [(at, mid), (data, end)] = *pair else {
            return Err(Damaged);
        };
        if !is(mp4, *at, b"moof") || !is(mp4, *data, b"mdat") {
            return Err(Damaged);
        }
        let moof = &mp4[*at..*mid];
        let fragment = Fragment {
            at: time_of(moof)?,
            sound: is_sound(moof),
            bytes: &mp4[*at..*end],
        };
        if fragment.sound {
            let end = fragment.at + length(moof)?;
            sound = Some((sound.map_or(fragment.at, |(from, _)| from), end));
        }
        fragments.push(fragment);
    }
    let mut pictures = fragments.iter().filter(|f| !f.sound).map(|f| f.at);
    let from = pictures.next().ok_or(Damaged)?;
    let last = pictures.next_back().unwrap_or(from);
    let init = &mp4[..all[first].0];
    Ok(Part {
        init,
        rate: if sound.is_some() { rate(init)? } else { 1 },
        fragments,
        first: from,
        last,
        sound,
    })
}

/// The samples a second of a video's sound, from its beginning: the second track's.
fn rate(init: &[u8]) -> Result<u64> {
    let mut all = init.windows(4).enumerate().filter(|(_, w)| w == b"mdhd");
    let (at, _) = all.nth(1).ok_or(Damaged)?;
    // Behind the version, and two times that are longer in version 1.
    let at = at + if init.get(at + 4) == Some(&1) { 24 } else { 16 };
    let rate = init.get(at..at + 4).and_then(|b| b.try_into().ok());
    let rate = u32::from_be_bytes(rate.ok_or(Damaged)?);
    Ok(u64::from(rate).max(1))
}

/// A time in `from` parts of a second in `to` parts of it.
fn scaled(at: u64, to: u64, from: u64) -> u64 {
    let at = u128::from(at) * u128::from(to) / u128::from(from.max(1));
    u64::try_from(at).unwrap_or(u64::MAX)
}

/// A video that is being put together.
struct Video<'a> {
    init: &'a [u8],
    bytes: Vec<u8>,
    number: u32,
    /// What is taken off the pictures' times, and off the sound's.
    zero: u64,
    silent: u64,
    /// Where its sound ends, in its own samples.
    end: u64,
    /// The time of its last picture.
    last: Option<u64>,
}

impl<'a> Video<'a> {
    fn new(part: &Part<'a>) -> Self {
        Self {
            init: part.init,
            bytes: part.init.to_vec(),
            number: 0,
            zero: part.first,
            silent: part.sound.map_or(0, |(from, _)| from),
            end: 0,
            last: None,
        }
    }

    /// Goes on with a part, up to where the next one begins.
    fn add(&mut self, part: &Part<'_>, next: Option<&Part<'_>>) -> Result<()> {
        let (mut until, mut sound_until) = (u64::MAX, u64::MAX);
        if let Some(next) = next {
            until = next.first;
            sound_until = match next.sound {
                Some((from, _)) if next.init == part.init => from,
                // Another film, whose sound says nothing of this one's.
                _ => scaled(until, part.rate, TICKS.unsigned_abs()),
            };
        }
        if let Some((from, _)) = part.sound {
            self.silent = from.saturating_sub(self.end);
            self.zero = scaled(self.silent, TICKS.unsigned_abs(), part.rate);
            // Less sound than pictures before it, as of a part that isn't whole: the pictures never pay for that.
            if let Some(last) = self.last {
                let most = part.first.saturating_sub(last + 1);
                if self.zero > most {
                    self.zero = most;
                    self.silent = scaled(most, part.rate, TICKS.unsigned_abs());
                }
            }
        }
        for fragment in &part.fragments {
            let (until, zero) = match fragment.sound {
                true => (sound_until, self.silent),
                false => (until, self.zero),
            };
            if fragment.at >= until {
                continue;
            }
            let mut time = fragment.at.saturating_sub(zero);
            if fragment.sound {
                self.end = time + length(fragment.bytes)?;
            } else {
                // The first is at 0, also when its sound begins a hair before it, and none is before another.
                time = self.last.map_or(0, |last| time.max(last + 1));
                self.last = Some(time);
            }
            self.number += 1;
            let at = self.bytes.len();
            self.bytes.extend_from_slice(fragment.bytes);
            // Apple's players stop at the first number that isn't exactly one more than the one before.
            let n = at + value_at(fragment.bytes, b"mfhd")?;
            let slot = self.bytes.get_mut(n..n + 4).ok_or(Damaged)?;
            slot.copy_from_slice(&self.number.to_be_bytes());
            let t = at + value_at(fragment.bytes, b"tfdt")?;
            let slot = self.bytes.get_mut(t..t + 8).ok_or(Damaged)?;
            slot.copy_from_slice(&time.to_be_bytes());
        }
        Ok(())
    }
}

/// The videos an event's parts make: one, or another from each place where the camera changed its format or began or stopped
/// giving sound. Where a part begins before the one before it ends, the later one wins, and of two that begin together the
/// longer one, or the one with sound. The parts may come in any order.
pub fn join(parts: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
    let parts = parts.iter().map(|p| split(p));
    let mut parts = parts.collect::<Result<Vec<Part<'_>>>>()?;
    parts.sort_by_key(|p| (p.first, p.last, p.sound.is_some()));
    // All of those that begin with the same picture are in the last of them.
    let firsts: Vec<u64> = parts.iter().skip(1).map(|p| p.first).collect();
    let mut firsts = firsts.into_iter();
    parts.retain(|p| firsts.next() != Some(p.first));
    let mut videos: Vec<Video<'_>> = vec![];
    for (i, part) in parts.iter().enumerate() {
        if videos.last().is_none_or(|video| video.init != part.init) {
            videos.push(Video::new(part));
        }
        if let Some(video) = videos.last_mut() {
            video.add(part, parts.get(i + 1))?;
        }
    }
    Ok(videos.into_iter().map(|video| video.bytes).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(name: &[u8; 4], inside: &[u8]) -> Vec<u8> {
        let size = u32::try_from(inside.len() + 8).unwrap().to_be_bytes();
        [&size[..], name, inside].concat()
    }
    /// A picture as the archive's export writes one.
    fn picture(n: u32, at: u64) -> Vec<u8> {
        let mfhd = cell(b"mfhd", &[[0; 4], n.to_be_bytes()].concat());
        let tfdt = cell(b"tfdt", &[&[1, 0, 0, 0][..], &at.to_be_bytes()].concat());
        let moof = cell(b"moof", &[mfhd, cell(b"traf", &tfdt)].concat());
        [moof, cell(b"mdat", &[at as u8; 5])].concat()
    }
    /// A part whose pictures begin at zero, moved to `from`.
    fn part(init: &[u8], from: i64, count: u64) -> Vec<u8> {
        let mut mp4 = cell(b"ftyp", init);
        for i in 0..count {
            mp4.extend(picture(i as u32 + 1, i * 9_000));
        }
        shift(&mut mp4, from * 100_000).unwrap();
        mp4
    }
    /// The number and the time, in tenths of a second, of each picture.
    fn told(mp4: &[u8]) -> Vec<(u32, u64)> {
        let fragments = split(mp4).unwrap().fragments;
        let number = |f: &Fragment| u32::from_be_bytes(f.bytes[20..24].try_into().unwrap());
        let pictures = fragments.iter().map(|f| (number(f), f.at / 9_000));
        pictures.collect()
    }

    /// Sound of 1,000 samples a second in blocks of 64, as many in a fragment as there are numbers, each named by its byte.
    fn sound(at: u64, blocks: &[u8]) -> Vec<u8> {
        let tfhd = cell(b"tfhd", &[0, 0, 0, 0, 0, 0, 0, 2]);
        let tfdt = cell(b"tfdt", &[&[1, 0, 0, 0][..], &at.to_be_bytes()].concat());
        let one = [64u32.to_be_bytes(), 1u32.to_be_bytes()].concat();
        let count = u32::try_from(blocks.len()).unwrap().to_be_bytes();
        let trun = match blocks {
            [_] => [&[0, 0, 3, 5][..], &count, &[0; 8], &one].concat(),
            _ => {
                let all = [&one[..], &[0; 4]].concat().repeat(blocks.len());
                [&[0, 0, 7, 1][..], &count, &[0; 4], &all].concat()
            }
        };
        let traf = cell(b"traf", &[tfhd, tfdt, cell(b"trun", &trun)].concat());
        let moof = cell(b"moof", &[cell(b"mfhd", &[0; 8]), traf].concat());
        [moof, cell(b"mdat", blocks)].concat()
    }
    /// A part from one tenth of a second to another, with its sound's blocks from `from` on.
    fn heard(tenths: std::ops::Range<u64>, from: u64, blocks: &[&[u8]]) -> Vec<u8> {
        let mdhd = |rate: u32| cell(b"mdhd", &[&[0; 12][..], &rate.to_be_bytes()].concat());
        let mut mp4 = cell(b"moov", &[mdhd(90_000), mdhd(1_000)].concat());
        let mut at = from * 64;
        let mut blocks = blocks.iter().peekable();
        for tenth in tenths.clone() {
            while let Some(run) = blocks.next_if(|_| at < tenth * 100) {
                mp4.extend(sound(at, run));
                at += run.len() as u64 * 64;
            }
            mp4.extend(picture(0, (tenth - tenths.start) * 9_000));
        }
        mp4.extend(blocks.flat_map(|run| {
            let fragment = sound(at, run);
            at += run.len() as u64 * 64;
            fragment
        }));
        mp4.extend(cell(b"free", &[0; 3]));
        shift(&mut mp4, tenths.start as i64 * 100_000).unwrap();
        mp4
    }
    /// The pictures' times, and the sound's blocks after making sure that they follow each other.
    fn heard_of(mp4: &[u8]) -> (Vec<u64>, Vec<u8>) {
        let (mut pictures, mut blocks) = (vec![], vec![]);
        for (n, f) in split(mp4).unwrap().fragments.iter().enumerate() {
            assert_eq!(f.bytes[20..24], (n as u32 + 1).to_be_bytes());
            match f.sound {
                false => pictures.push(f.at),
                true => {
                    assert_eq!(f.at, blocks.len() as u64 * 64);
                    let (_, mdat) = boxes(f.bytes).unwrap()[1];
                    let count = length(f.bytes).unwrap() / 64;
                    blocks.extend(&f.bytes[mdat - count as usize..]);
                }
            }
        }
        (pictures, blocks)
    }

    #[test]
    fn the_parts_sound_is_laid_end_to_end_and_moves_up_with_its_pictures() {
        // The second sends again what the first has from 0.3 s on, which is in place 4.
        let first = heard(0..5, 0, &[&[0, 1, 2, 3], &[4], &[5, 6]]);
        let second = heard(3..10, 4, &[&[4], &[5, 6, 7], &[8, 9, 10, 11, 12, 13, 14]]);
        let third = heard(10..12, 15, &[&[15, 16, 17]]);
        let all = [third.clone(), first.clone(), second];
        let (pictures, blocks) = heard_of(&join(&all).unwrap()[0]);
        assert_eq!(pictures, (0..12).map(|n| n * 9_000).collect::<Vec<_>>());
        assert_eq!(blocks, (0..18).collect::<Vec<_>>());

        // Without the second, the third goes on where the sound of the first ends: 7 places are 0.448 s.
        let (pictures, blocks) = heard_of(&join(&[first.clone(), third.clone()]).unwrap()[0]);
        assert_eq!(blocks, [0, 1, 2, 3, 4, 5, 6, 15, 16, 17]);
        // 1.0 s was 40 ms after the third's first sound.
        assert_eq!(pictures[5], (448 + 40) * 90);
        // A part sent before there was sound, and again with it; then one whose sound is less than its pictures.
        let bare = |from, count| part(b"old", from, count);
        let videos = join(&[
            bare(0, 3),
            bare(3, 7),
            heard(3..10, 4, &[&[4, 5]]),
            third.clone(),
        ]);
        let videos = videos.unwrap();
        assert_eq!(videos.len(), 2);
        assert_eq!(told(&videos[0]).len(), 3);
        let fragments = split(&videos[1]).unwrap().fragments;
        let pictures: Vec<u64> = fragments
            .iter()
            .filter(|f| !f.sound)
            .map(|f| f.at)
            .collect();
        assert_eq!(pictures.len(), 9);
        // Each is shown, and only the first after the other part comes early.
        let short = pictures.windows(2).filter(|p| p[1] - p[0] < 4_000).count();
        assert_eq!(short, 1, "{pictures:?}");
        // Sound that stops ends with its pictures, and another format's times cut nothing.
        let mut other = heard(5..8, 2, &[&[9, 9]]);
        other.splice(0..0, cell(b"ftyp", b"x"));
        let videos = join(&[first.clone(), other]).unwrap();
        assert_eq!(heard_of(&videos[0]).1, [0, 1, 2, 3, 4, 5, 6]);
        let videos = join(&[first.clone(), bare(3, 7)]).unwrap();
        assert_eq!(
            heard_of(&videos[0]),
            (vec![0, 9_000, 18_000], vec![0, 1, 2, 3, 4])
        );
        // Alone it begins at once.
        let (pictures, blocks) = heard_of(&join(&[third]).unwrap()[0]);
        assert_eq!((pictures, blocks), (vec![0, 140 * 90], vec![15, 16, 17]));
    }

    #[test]
    fn parts_make_one_video_with_every_picture_once_and_numbered_in_a_row() {
        // The first part ends inside the stretch the second one sends whole, and they come in any order.
        let parts = [part(b"a", 8, 2), part(b"a", 0, 6), part(b"a", 4, 4)];
        let videos = join(&parts).unwrap();
        assert_eq!(videos.len(), 1);
        let wanted: Vec<_> = (0..10).map(|i| (i as u32 + 1, i)).collect();
        assert_eq!(told(&videos[0]), wanted);
        // The first two begin at the same whole picture.
        for parts in [[(0, 3), (0, 8), (8, 2)], [(0, 8), (0, 3), (8, 2)]] {
            let parts = parts.map(|(from, count)| part(b"a", from, count));
            assert_eq!(told(&join(&parts).unwrap()[0]), wanted);
        }
    }

    #[test]
    fn a_camera_that_changes_its_format_starts_another_video() {
        let videos = join(&[part(b"a", 0, 3), part(b"b", 3, 2), part(b"b", 5, 1)]).unwrap();
        assert_eq!(videos.len(), 2);
        assert_eq!(told(&videos[1]), [(1, 0), (2, 1), (3, 2)]);
    }

    #[test]
    fn a_damaged_part_is_told_and_not_joined() {
        let whole = part(b"a", 0, 3);
        assert!(join(&[whole[..whole.len() - 1].to_vec()]).is_err());
        assert!(join(&[b"nothing".to_vec()]).is_err() && join(&[]).unwrap().is_empty());
    }
}
