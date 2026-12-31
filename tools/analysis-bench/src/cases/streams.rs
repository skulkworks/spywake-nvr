//! Paced streams: a clip's units handed out at the times they would arrive from a camera, looping, for the decode
//! and load cases.

use crate::mp4::{self, Clip};
use crate::report::Source;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use sw_media::AccessUnit;

/// At most this much of a clip is read (and looped).
const MAX_CLIP_US: i64 = 120_000_000;

/// Reads each distinct clip once.
pub fn load(sources: &[Source]) -> Result<Vec<(String, Arc<Clip>)>> {
    let mut cache: BTreeMap<PathBuf, Arc<Clip>> = BTreeMap::new();
    let mut out = Vec::new();
    for s in sources {
        let clip = match cache.get(&s.path) {
            Some(c) => Arc::clone(c),
            None => {
                let c = Arc::new(
                    mp4::read(&s.path, MAX_CLIP_US)
                        .with_context(|| format!("{}: cannot read", s.label))?,
                );
                cache.insert(s.path.clone(), Arc::clone(&c));
                c
            }
        };
        out.push((s.label.clone(), clip));
    }
    Ok(out)
}

/// One stream's position: which loop and unit comes next.
pub struct Paced {
    clip: Arc<Clip>,
    start: Instant,
    offset_us: i64,
    pass: i64,
    next: usize,
    sequence: u64,
}

/// A unit and when it was due.
pub struct Due {
    /// The access unit, with `wall_us` its due time in microseconds from the start of the case.
    pub unit: AccessUnit,
    /// When it was due.
    pub due: Instant,
}

impl Paced {
    /// Stream `index` of `count`: streams start staggered across one frame interval, as cameras are not in step.
    pub fn new(clip: Arc<Clip>, start: Instant, index: usize, count: usize) -> Paced {
        let frame_us = clip.span_us / clip.units.len().max(1) as i64;
        let offset_us = frame_us * index as i64 / count.max(1) as i64;
        Paced {
            clip,
            start,
            offset_us,
            pass: 0,
            next: 0,
            sequence: 0,
        }
    }

    /// The next unit, after sleeping until it is due; `None` once it would be due after `end`.
    pub fn next(&mut self, end: Instant) -> Option<Due> {
        if self.next == self.clip.units.len() {
            self.next = 0;
            self.pass += 1;
        }
        let u = &self.clip.units[self.next];
        let at_us = self.offset_us + self.pass * self.clip.span_us + u.at_us;
        let due = self.start + Duration::from_micros(u64::try_from(at_us).unwrap_or(0));
        if due >= end {
            return None;
        }
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        let unit = AccessUnit {
            data: u.data.clone(),
            parameters: Arc::clone(&self.clip.parameters),
            key: u.key,
            wall_us: at_us,
            arrival_us: at_us,
            camera_tick: at_us * 9 / 100,
            sequence: self.sequence,
            nominal_ticks: 0,
        };
        self.next += 1;
        self.sequence += 1;
        Some(Due { unit, due })
    }
}

/// Milliseconds from `from` to now.
pub fn ms_since(from: Instant) -> f64 {
    from.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_come_in_order_loop_and_stop_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.mp4");
        // Three units at 100 fps: a 30 ms clip.
        std::fs::write(&path, mp4::synthetic(b"avc1", 64, 64, &[4, 4, 4], 100)).unwrap();
        let clips = load(&[
            Source {
                label: "x".into(),
                path: path.clone(),
            },
            Source {
                label: "y".into(),
                path,
            },
        ])
        .unwrap();
        assert!(Arc::ptr_eq(&clips[0].1, &clips[1].1));
        let start = Instant::now();
        let mut p = Paced::new(Arc::clone(&clips[0].1), start, 0, 1);
        let mut times = Vec::new();
        while let Some(d) = p.next(start + Duration::from_millis(65)) {
            times.push((d.unit.wall_us, d.unit.key, d.unit.sequence));
            assert!(Instant::now() >= d.due);
        }
        assert_eq!(
            times,
            [
                (0, true, 0),
                (10_000, false, 1),
                (20_000, false, 2),
                (30_000, true, 3),
                (40_000, false, 4),
                (50_000, false, 5),
                (60_000, true, 6)
            ]
        );
    }
}
