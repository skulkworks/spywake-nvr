//! Tests only: recorded sound that no recorder wrote.
use super::sound::Blocks;
use crate::{RecordingRange, Result, sound::SoundPiece};
use bytes::Bytes;
use std::{path::PathBuf, sync::Mutex};
use sw_media::{SoundUnit, StreamKey};

struct Fake {
    root: PathBuf,
    stream: String,
    units: Vec<SoundUnit>,
    gone: Vec<u64>,
    /// After it was opened so often, what was heard before this moment isn't there any more.
    deleted: Option<(usize, i64)>,
}
static FAKES: Mutex<Vec<Fake>> = Mutex::new(vec![]);

/// Test builds only: exports of a stream in the archive at `root` find these blocks, in the order of time, and can't read
/// those whose sequence is in `gone`. It takes the place of what was said for that stream before.
pub fn fake_sound(root: &std::path::Path, key: &StreamKey, units: Vec<SoundUnit>, gone: Vec<u64>) {
    let mut fakes = FAKES.lock().unwrap_or_else(|e| e.into_inner());
    let stream = key.to_string();
    fakes.retain(|f| f.root != root || f.stream != stream);
    fakes.push(Fake {
        root: root.into(),
        stream,
        units,
        gone,
        deleted: None,
    });
}

/// That stream's sound from before `before_us` is deleted once it was opened `opens` times more.
#[cfg(test)]
pub(super) fn delete(key: &StreamKey, root: &std::path::Path, opens: usize, before_us: i64) {
    let mut fakes = FAKES.lock().unwrap();
    let stream = key.to_string();
    let ours = |f: &&mut Fake| f.root == root && f.stream == stream;
    fakes.iter_mut().find(ours).unwrap().deleted = Some((opens, before_us));
}

/// The blocks of one stretch.
pub(super) struct Units {
    units: Vec<SoundUnit>,
    gone: Vec<u64>,
    next: usize,
}

pub(super) fn open(range: &RecordingRange, from: i64, to: i64) -> Option<Units> {
    let mut fakes = FAKES.lock().unwrap_or_else(|e| e.into_inner());
    let fake = fakes
        .iter_mut()
        .find(|f| f.root == range.reader.cfg.root && f.stream == range.stream)?;
    match &mut fake.deleted {
        Some((0, before)) => fake.units.retain(|u| u.wall_us >= *before),
        Some((opens, _)) => *opens -= 1,
        None => {}
    }
    let inside = |u: &&SoundUnit| (from..to).contains(&u.wall_us);
    Some(Units {
        units: fake.units.iter().filter(inside).cloned().collect(),
        gone: fake.gone.clone(),
        next: 0,
    })
}

impl Blocks for Units {
    fn next_piece(&mut self) -> Result<Option<SoundPiece>> {
        let unit = self.units.get(self.next);
        self.next += 1;
        Ok(unit.map(|u| SoundPiece {
            wall_us: u.wall_us,
            duration_us: u.duration_us,
            bytes: u.data.len() as u32,
            format: u.format.clone(),
        }))
    }
    fn read(&mut self, piece: &SoundPiece) -> Result<Option<Bytes>> {
        let unit = self.units.iter().find(|u| u.wall_us == piece.wall_us);
        let there = unit.filter(|u| !self.gone.contains(&u.sequence));
        Ok(there.map(|u| u.data.clone()))
    }
}
