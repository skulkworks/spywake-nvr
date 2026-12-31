//! The parts an event's video is sent in, and one video made from them again. Nothing is re-encoded: a part is what the
//! archive's export gives, with its times moved onto the event's own clock.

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

/// Moves every picture of a part `later_us` later, so the parts of an event follow each other.
pub fn shift(mp4: &mut [u8], later_us: i64) -> Result<()> {
    let later = later_us.max(0).saturating_mul(TICKS) / 1_000_000;
    for (at, end) in boxes(mp4)? {
        if is(mp4, at, b"moof") {
            let time = time_of(&mp4[at..end])?.saturating_add(later.unsigned_abs());
            let t = at + value_at(&mp4[at..end], b"tfdt")?;
            mp4[t..t + 8].copy_from_slice(&time.to_be_bytes());
        }
    }
    Ok(())
}

/// A part taken apart.
struct Part<'a> {
    /// What comes before the pictures; the same in every part of one format.
    init: &'a [u8],
    /// Each picture with its time.
    pictures: Vec<(u64, &'a [u8])>,
}

fn split(mp4: &[u8]) -> Result<Part<'_>> {
    let all = boxes(mp4)?;
    let first = all.iter().position(|(at, _)| is(mp4, *at, b"moof"));
    let first = first.ok_or(Damaged)?;
    let mut pictures = vec![];
    for pair in all[first..].chunks(2) {
        let [(at, mid), (data, end)] = *pair else {
            return Err(Damaged);
        };
        if !is(mp4, at, b"moof") || !is(mp4, data, b"mdat") {
            return Err(Damaged);
        }
        pictures.push((time_of(&mp4[at..mid])?, &mp4[at..end]));
    }
    Ok(Part {
        init: &mp4[..all[first].0],
        pictures,
    })
}

/// The videos an event's parts make: one, or another from each place where the camera changed its format. Where a part
/// begins before the one before it ends, the later one wins, and of two that begin together the longer one. The parts may
/// come in any order.
pub fn join(parts: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
    let mut parts = parts
        .iter()
        .map(|p| split(p))
        .collect::<Result<Vec<Part<'_>>>>()?;
    parts.sort_by_key(|p| {
        let at = |picture: Option<&(u64, &[u8])>| picture.map(|(at, _)| *at);
        (at(p.pictures.first()), at(p.pictures.last()))
    });
    let mut videos: Vec<Vec<u8>> = vec![];
    let (mut init, mut number, mut zero): (&[u8], u32, u64) = (&[], 0, 0);
    for (i, part) in parts.iter().enumerate() {
        let start = |p: &Part<'_>| p.pictures.first().map(|(at, _)| *at);
        let until = parts.get(i + 1).and_then(start).unwrap_or(u64::MAX);
        if videos.is_empty() || init != part.init {
            videos.push(part.init.to_vec());
            (init, number, zero) = (part.init, 0, start(part).unwrap_or(0));
        }
        let Some(video) = videos.last_mut() else {
            continue;
        };
        for (time, picture) in part.pictures.iter().filter(|(at, _)| *at < until) {
            let at = video.len();
            video.extend_from_slice(picture);
            number += 1;
            // Apple's players stop at the first number that isn't exactly one more than the one before.
            let n = at + value_at(&video[at..], b"mfhd")?;
            let slot = video.get_mut(n..n + 4).ok_or(Damaged)?;
            slot.copy_from_slice(&number.to_be_bytes());
            // A video that begins later starts at zero all the same.
            let t = at + value_at(&video[at..], b"tfdt")?;
            let slot = video.get_mut(t..t + 8).ok_or(Damaged)?;
            slot.copy_from_slice(&(time - zero).to_be_bytes());
        }
    }
    Ok(videos)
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
        let pictures = split(mp4).unwrap().pictures;
        let number = |p: &[u8]| u32::from_be_bytes(p[20..24].try_into().unwrap());
        pictures
            .iter()
            .map(|(at, p)| (number(p), at / 9_000))
            .collect()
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
