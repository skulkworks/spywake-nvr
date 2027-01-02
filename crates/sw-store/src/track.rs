//! Pictures, and sound beside them, written as a fragmented MP4 from its beginning, for a file that isn't part of the archive:
//! the same boxes as the archive's own files and its exports.

use crate::{
    mp4::{self, MuxError, Sample},
    soundtrack,
};
use std::io::Write;
use sw_media::{Parameters, SoundRun, SoundTrack};

/// A picture of a fragment.
#[derive(Clone, Copy, Debug)]
pub struct TrackPicture<'a> {
    /// Length-prefixed picture data.
    pub data: &'a [u8],
    /// How long it is shown, in ticks of 90 kHz.
    pub ticks: u32,
    /// True for an independently decodable picture.
    pub key: bool,
}

/// Writes the file. Its times begin at 0, and each picture follows the one before it directly.
pub struct TrackWriter<W: Write> {
    out: W,
    fragments: u32,
    ticks: u64,
    /// Whether there is a sound track, and the samples of the file it was laid out for that come before its first here.
    sound: bool,
    before: Option<u64>,
}

impl<W: Write> TrackWriter<W> {
    /// Writes `ftyp` and `moov`, for pictures and for what `sound` says is beside them.
    pub fn new(
        mut out: W,
        parameters: &Parameters,
        sound: Option<&SoundTrack>,
    ) -> Result<Self, MuxError> {
        let p = parameters;
        let init = mp4::init(&p.sample_entry, p.width, p.height)?;
        match sound {
            Some(track) => out.write_all(&soundtrack::init(&init, track)?)?,
            None => out.write_all(&init)?,
        }
        Ok(Self {
            out,
            fragments: 0,
            ticks: 0,
            sound: sound.is_some(),
            before: None,
        })
    }

    /// Writes one fragment of sound. The first begins with the first picture, as players pay no heed to a later beginning.
    /// Without a sound track it is left out.
    pub fn sound(&mut self, run: &SoundRun) -> Result<(), MuxError> {
        if !self.sound {
            return Ok(());
        }
        let before = *self.before.get_or_insert(run.at);
        self.fragments = self.fragments.wrapping_add(1);
        let at = run.at.saturating_sub(before);
        let fragment = soundtrack::fragment(self.fragments, at, &run.samples, None)?;
        Ok(self.out.write_all(&fragment)?)
    }

    /// Writes one fragment, `moof` and `mdat`. Its pictures are in the order they are both decoded and shown in.
    pub fn fragment(&mut self, pictures: &[TrackPicture<'_>]) -> Result<(), MuxError> {
        let sample = |p: &TrackPicture<'_>| {
            Ok(Sample {
                size: u32::try_from(p.data.len())
                    .map_err(|_| MuxError::Invalid("picture too large"))?,
                duration: p.ticks,
                key: p.key,
            })
        };
        let samples = pictures
            .iter()
            .map(sample)
            .collect::<Result<Vec<_>, MuxError>>()?;
        self.fragments = self.fragments.wrapping_add(1);
        let header = mp4::fragment(self.fragments, self.ticks, &samples)?;
        self.out.write_all(&header)?;
        for picture in pictures {
            self.out.write_all(picture.data)?;
        }
        self.ticks += pictures.iter().map(|p| u64::from(p.ticks)).sum::<u64>();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_the_pictures_it_was_given_one_after_another() {
        let parameters = mp4::parameters(include_bytes!("../tests/synthetic-avc.init")).unwrap();
        let mut file = Vec::new();
        let mut track = TrackWriter::new(&mut file, &parameters, None).unwrap();
        let picture = |data, ticks, key| TrackPicture { data, ticks, key };
        track
            .fragment(&[picture(b"first", 4500, true), picture(b"2nd", 3000, false)])
            .unwrap();
        track.fragment(&[picture(b"third", 4500, true)]).unwrap();
        let mut found = vec![];
        let end = mp4::scan(&mut std::io::Cursor::new(&file), |at, tick, s| {
            let data = &file[at as usize..][..s.size as usize];
            found.push((tick, data, s.duration, s.key));
        });
        assert_eq!(end.unwrap(), file.len() as u64);
        let first: &[u8] = b"first";
        assert_eq!(
            found,
            [
                (0, first, 4500, true),
                (4500, b"2nd", 3000, false),
                (7500, b"third", 4500, true)
            ]
        );
    }
}
