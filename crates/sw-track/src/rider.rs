//! Cyclists and motorcyclists as one track.
//!
//! A detector reports someone on a bicycle as a person box over a bicycle box, and the tracker follows each. [`Riders`]
//! stands between the tracker and the track report: it watches for a person and a two-wheeler that hold the riding pose
//! while the two-wheeler moves, and from then on gives the report one object, the person's, with the box around both and
//! the class [`sw_geom::CYCLIST`] or [`sw_geom::MOTORCYCLIST`]. The tracker itself is unchanged.

use sw_geom::{ClassCode, PERSON, Rect, Us, parent, rider_of};

use crate::looks::Looks;
use crate::tracker::{Detection, EndCause, Matched, TrackKey, TrackerUpdate};

/// Tuning parameters for [`Riders`]. A value that is not finite or is negative is treated as `0.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RiderSettings {
    /// Detector runs at which a person and a two-wheeler must be seen in the riding pose before they are a rider. `0`
    /// turns the rule off: every tracker track goes to the report as it is.
    pub pose_runs: u32,
    /// How far the two-wheeler must have moved since the pose began, as a fraction of the shorter side of its box: both
    /// its left and right edges, or both its top and bottom edges, this far the same way. A person passing in front of
    /// a parked bicycle hides one end of it and then the other, which moves one edge at a time.
    pub moved: f32,
    /// Runs in a row at which it must be that far away, so a moment's distorted boxes of a parked bicycle are not a ride.
    pub moved_runs: u32,
    /// The same for a two-wheeler that has a sent track of its own: one that was there before, most often parked, so it
    /// takes more to say that it is ridden off, while its rider, if there is one, is tracked meanwhile anyway.
    pub sent_moved_runs: u32,
    /// How long a two-wheeler not sent yet is kept from the report while it is seen in the riding pose with a person and
    /// it is not decided whether they are a rider, in microseconds, so a cyclist does not start as two tracks. On a
    /// camera slowed down ([`Riders::set_pace`]) it is at least the time three runs take, at most 4 s.
    pub hold_us: Us,
    /// How long a rider's person and two-wheeler must be seen out of the pose, in microseconds, before they part.
    pub part_us: Us,
    /// How long a rider's two-wheeler is seen with no person, in microseconds, before they part: a person the detector
    /// misses for a moment, against a bicycle left behind by someone who has gone.
    pub alone_us: Us,
}

impl Default for RiderSettings {
    fn default() -> Self {
        Self {
            pose_runs: 3,
            moved: 0.25,
            moved_runs: 2,
            sent_moved_runs: 4,
            hold_us: 1_000_000,
            part_us: 1_000_000,
            alone_us: 3_000_000,
        }
    }
}

/// The riding pose: how a rider's box sits on a two-wheeler's, in fractions of the two-wheeler's width and height.
/// The person's centre is over the two-wheeler (between its left and right edges)...
const CENTRE_WITHIN: f32 = 0.5;
/// ...their head is above its top by at least this...
const HEAD_ABOVE: f32 = 0.2;
/// ...their feet reach at least this far below its top (a detector may hide the legs behind the frame)...
const FEET_BELOW_TOP: f32 = 0.0;
/// ...but no lower than this below its wheels, as the feet of someone standing in front of it do...
const FEET_BELOW_WHEELS: f32 = 0.1;
/// ...and their height is at least this and at most this many times its height, so neither is much nearer the camera.
/// The upper bound does not hold for a two-wheeler the bottom of the picture cuts off (within `CUT_OFF`): only its top
/// is seen.
const CUT_OFF: f32 = 0.005;
const HEIGHT_MIN: f32 = 0.7;
const HEIGHT_MAX: f32 = 3.0;
/// The slack every bound above gets for a pair that is a rider already, or is being judged.
const STAY_SLACK: f32 = 0.25;

/// How far the person's centre is from the middle of the two-wheeler, in its widths, when they are in the riding pose.
fn pose(person: Rect, wheels: Rect, slack: f32) -> Option<f32> {
    let (w, h) = (wheels.w, wheels.h);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let off = (person.centre().x - wheels.centre().x).abs() / w;
    let head = (wheels.y - person.y) / h;
    let feet = (person.bottom() - wheels.y) / h;
    let height = person.h / h;
    (off <= CENTRE_WITHIN + slack
        && head >= HEAD_ABOVE - slack
        && feet >= FEET_BELOW_TOP - slack
        && feet <= 1.0 + FEET_BELOW_WHEELS + slack
        && height >= HEIGHT_MIN - slack
        && (height <= HEIGHT_MAX + slack || wheels.bottom() >= 1.0 - CUT_OFF))
        .then_some(off)
}

/// How far a box has moved as a whole from `from` to `to`, as a fraction of the shorter side of the larger of the two:
/// the lesser movement of two opposite edges that moved the same way, along the axis on which that is greater, with the
/// direction. Heights are scaled like widths (`aspect` is the picture's width over its height).
fn moved_whole(from: Rect, to: Rect, aspect: f32) -> (f32, f32) {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        16.0 / 9.0
    };
    let both = |a: f32, b: f32| {
        if a > 0.0 && b > 0.0 {
            a.min(b)
        } else if a < 0.0 && b < 0.0 {
            a.max(b)
        } else {
            0.0
        }
    };
    let side = |r: Rect| r.w.min(r.h / aspect);
    let side = side(from).max(side(to));
    if side <= 0.0 {
        return (0.0, 0.0);
    }
    (
        both(to.x - from.x, to.right() - from.right()) / side,
        both(to.y - from.y, to.bottom() - from.bottom()) / aspect / side,
    )
}

/// Whether the person moved the way the two-wheeler did, at least half as far.
fn moved_along(person: (Rect, Rect), wheels: (Rect, Rect), horizontal: bool) -> bool {
    let along = |(from, to): (Rect, Rect)| {
        if horizontal {
            to.centre().x - from.centre().x
        } else {
            // The feet: a head above the horizon of a low camera rises as its owner comes nearer.
            to.bottom() - from.bottom()
        }
    };
    let (p, w) = (along(person), along(wheels));
    p * w > 0.0 && p.abs() >= 0.5 * w.abs()
}

fn elapsed_us(later: Us, earlier: Us) -> i128 {
    i128::from(later) - i128::from(earlier)
}

fn finite(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// A person and a two-wheeler seen in the riding pose, not yet known to be a rider.
struct Candidate {
    person: TrackKey,
    wheels: TrackKey,
    since_us: Us,
    /// Their boxes at the first run of the pose.
    from: (Rect, Rect),
    runs: u32,
    moved_runs: u32,
    /// The confidence the detector gave each rider class so far (by the two-wheeler's label), for the class they get.
    votes: Vec<(ClassCode, f32)>,
}

/// A person's track that is or was a rider: the tracker tracks whose boxes are its own, under one key.
struct Group {
    /// The key the report knows it by: the person's tracker track when it became a rider. The tracker never gives a key
    /// twice, so it stays this group's after that tracker track has ended.
    key: TrackKey,
    people: Vec<TrackKey>,
    /// The two-wheeler's tracker tracks; none once they have parted.
    wheels: Vec<TrackKey>,
    class: ClassCode,
    riding: bool,
    /// Most strong hits any of its tracker tracks has had.
    hits: u32,
    /// The last run at which a person of it was seen.
    person_us: Us,
    /// The first of the runs in a row at which its person and two-wheeler were seen out of the pose.
    out_us: Option<Us>,
}

impl Group {
    fn holds(&self, key: TrackKey) -> bool {
        self.people.contains(&key) || self.wheels.contains(&key)
    }
}

/// Finds the riders among the tracker's tracks. See the module's documentation.
pub struct Riders {
    settings: RiderSettings,
    aspect: f32,
    candidates: Vec<Candidate>,
    groups: Vec<Group>,
    looks: Looks,
}

/// The better of a group's boxes at a run: a strong one, then the more confident, then the older tracker track.
fn best<'a>(matched: &'a [Matched], keys: &[TrackKey]) -> Option<&'a Matched> {
    matched
        .iter()
        .filter(|m| keys.contains(&m.key))
        .max_by(|a, b| {
            a.strong
                .cmp(&b.strong)
                .then(a.detection.confidence.total_cmp(&b.detection.confidence))
                .then(b.key.cmp(&a.key))
        })
}

fn around(a: Rect, b: Rect) -> Rect {
    Rect::from_corners(
        a.x.min(b.x),
        a.y.min(b.y),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
    .unwrap_or(a)
}

impl Riders {
    /// No riders yet. `aspect` is the picture's width over its height.
    pub fn new(settings: RiderSettings, aspect: f32) -> Riders {
        Riders {
            settings,
            aspect,
            candidates: Vec::new(),
            groups: Vec::new(),
            looks: Looks::default(),
        }
    }

    /// Replaces the settings and the aspect, forgetting every rider and pair; the pace stays.
    pub fn configure(&mut self, settings: RiderSettings, aspect: f32) {
        self.reset();
        self.settings = settings;
        self.aspect = aspect;
    }

    /// Says how far apart the camera's detector runs were asked to be when the ones given from now on were
    /// ([`Tracker::set_pace`](crate::Tracker::set_pace)).
    pub fn set_pace(&mut self, interval_us: Us) {
        self.looks.set_pace(interval_us);
    }

    /// Forgets every rider and pair: the tracker's tracks and the report's have all ended.
    pub fn reset(&mut self) {
        self.candidates.clear();
        self.groups.clear();
        self.looks.clear();
    }

    /// Turns the tracker's update into the one the report takes: a rider's person and two-wheeler become one match,
    /// under the person's key, with the box around both; a two-wheeler that is part of a rider, or not yet known to be,
    /// is left out. `sent` says whether the report has sent a track for a key. A tracker track that becomes part of a
    /// rider ends for the report ([`EndCause::Taken`]), whether it had sent a track for it or not.
    pub fn pair(
        &mut self,
        update: TrackerUpdate,
        sent: impl Fn(TrackKey) -> bool,
    ) -> TrackerUpdate {
        if self.settings.pose_runs == 0 {
            return update;
        }
        let at_us = update.at_us;
        self.looks.note(at_us);
        let mut ended = self.end(&update.ended);
        let seen = &update.matched;
        self.continue_groups(at_us, seen, &sent, &mut ended);
        let held = self.judge(at_us, seen, &sent, &mut ended);

        let mut matched: Vec<Matched> = seen
            .iter()
            .filter(|m| !held.contains(&m.key) && !self.groups.iter().any(|g| g.holds(m.key)))
            .copied()
            .collect();
        for group in &mut self.groups {
            matched.extend(group.matched(seen));
        }
        matched.sort_by_key(|m| m.key);
        ended.sort_by_key(|&(key, _)| key);
        TrackerUpdate {
            at_us,
            matched,
            ended,
        }
    }

    /// Takes the tracker tracks that ended out of their pairs and riders, and gives the ends the report is told: a
    /// rider ends when the last of its tracker tracks has.
    fn end(&mut self, ended: &[(TrackKey, EndCause)]) -> Vec<(TrackKey, EndCause)> {
        let mut out = Vec::with_capacity(ended.len());
        for &(key, cause) in ended {
            self.candidates
                .retain(|c| c.person != key && c.wheels != key);
            let Some(at) = self.groups.iter().position(|g| g.holds(key)) else {
                out.push((key, cause));
                continue;
            };
            let group = &mut self.groups[at];
            group.people.retain(|&k| k != key);
            group.wheels.retain(|&k| k != key);
            if group.people.is_empty() && group.wheels.is_empty() {
                out.push((group.key, cause));
                self.groups.remove(at);
            }
        }
        out
    }

    /// Parts the riders whose person and two-wheeler no longer belong together, and gives a rider the new tracker
    /// tracks of its person or its two-wheeler.
    fn continue_groups(
        &mut self,
        at_us: Us,
        seen: &[Matched],
        sent: &impl Fn(TrackKey) -> bool,
        ended: &mut Vec<(TrackKey, EndCause)>,
    ) {
        let free: Vec<&Matched> = seen
            .iter()
            .filter(|m| !sent(m.key) && !self.groups.iter().any(|g| g.holds(m.key)))
            .collect();
        let mut taken: Vec<TrackKey> = Vec::new();
        for group in &mut self.groups {
            // Two people seen at once are two people: a tracker track taken for the rider's own that is not.
            let people: Vec<TrackKey> = seen
                .iter()
                .map(|m| m.key)
                .filter(|k| group.people.contains(k))
                .collect();
            if people.len() > 1 {
                let own = if people.contains(&group.key) {
                    Some(group.key)
                } else {
                    best(seen, &people).map(|m| m.key)
                };
                group
                    .people
                    .retain(|k| Some(*k) == own || !people.contains(k));
            }
            if !group.riding {
                continue;
            }
            // And two two-wheelers seen at once are two: one taken for the rider's own at a run that missed theirs. The
            // one held longest is theirs, unless only a later one is under them.
            let wheels: Vec<&Matched> = group
                .wheels
                .iter()
                .filter_map(|k| seen.iter().find(|m| m.key == *k))
                .collect();
            if let [first, _, ..] = wheels[..] {
                let person = best(seen, &group.people).map(|m| m.detection.rect);
                let under = wheels.iter().find(|w| {
                    person.is_some_and(|p| pose(p, w.detection.rect, STAY_SLACK).is_some())
                });
                let own = under.map_or(first.key, |w| w.key);
                group
                    .wheels
                    .retain(|&k| k == own || !wheels.iter().any(|w| w.key == k));
            }
            let find = |wheels: bool, on: Rect, taken: &[TrackKey]| {
                free.iter()
                    .filter(|m| !taken.contains(&m.key))
                    .filter_map(|m| {
                        let class = m.detection.class;
                        let rect = m.detection.rect;
                        let off = if wheels {
                            rider_of(class).and_then(|_| pose(on, rect, 0.0))
                        } else if parent(class) == PERSON {
                            pose(rect, on, 0.0)
                        } else {
                            None
                        }?;
                        Some((off, m.key))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
                    .map(|(_, key)| key)
            };
            let person = best(seen, &group.people).map(|m| m.detection.rect);
            let wheels = best(seen, &group.wheels).map(|m| m.detection.rect);
            let new = match (person, wheels) {
                (Some(person), None) => find(true, person, &taken).map(|k| (&mut group.wheels, k)),
                (None, Some(wheels)) => find(false, wheels, &taken).map(|k| (&mut group.people, k)),
                _ => None,
            };
            if let Some((keys, key)) = new {
                keys.push(key);
                taken.push(key);
                self.candidates
                    .retain(|c| c.person != key && c.wheels != key);
                // The report forgets what it holds of it: it is not told of it again.
                ended.push((key, EndCause::Taken));
            }

            let person = best(seen, &group.people).map(|m| m.detection.rect);
            let wheels = best(seen, &group.wheels).map(|m| m.detection.rect);
            if person.is_some() {
                group.person_us = at_us;
            }
            let part = match (person, wheels) {
                (Some(person), Some(wheels)) if pose(person, wheels, STAY_SLACK).is_none() => {
                    let since = *group.out_us.get_or_insert(at_us);
                    since < at_us && elapsed_us(at_us, since) >= i128::from(self.settings.part_us)
                }
                (Some(_), Some(_)) => {
                    group.out_us = None;
                    false
                }
                (None, Some(_)) => {
                    elapsed_us(at_us, group.person_us) >= i128::from(self.settings.alone_us)
                }
                _ => false,
            };
            if part {
                group.part();
            }
        }
        self.groups.retain(|g| {
            if g.people.is_empty() && g.wheels.is_empty() {
                // A rider left with nobody: the bicycle that stayed goes on as its own.
                ended.push((g.key, EndCause::Taken));
                return false;
            }
            // Someone who got off, still followed by the tracker track they started with, needs no group.
            g.riding || g.people != [g.key]
        });
    }

    /// Judges the pairs seen in the riding pose at this run. Returns the two-wheelers to keep from the report.
    fn judge(
        &mut self,
        at_us: Us,
        seen: &[Matched],
        sent: &impl Fn(TrackKey) -> bool,
        ended: &mut Vec<(TrackKey, EndCause)>,
    ) -> Vec<TrackKey> {
        let find = |key: TrackKey| seen.iter().find(|m| m.key == key).map(|m| m.detection);
        // A pair seen apart is judged afresh; one not seen together at a run keeps what it has shown.
        self.candidates
            .retain(|c| match (find(c.person), find(c.wheels)) {
                (Some(p), Some(w)) => pose(p.rect, w.rect, STAY_SLACK).is_some(),
                _ => true,
            });

        let mut pairs: Vec<(bool, f32, TrackKey, TrackKey)> = Vec::new();
        for w in seen {
            if rider_of(w.detection.class).is_none()
                || self
                    .groups
                    .iter()
                    .any(|g| g.riding && g.wheels.contains(&w.key))
            {
                continue;
            }
            for p in seen {
                if parent(p.detection.class) != PERSON
                    || self
                        .groups
                        .iter()
                        .any(|g| g.people.contains(&p.key) && !g.wheels.is_empty())
                {
                    continue;
                }
                if let Some(off) = pose(p.detection.rect, w.detection.rect, 0.0) {
                    let known = self
                        .candidates
                        .iter()
                        .any(|c| c.person == p.key && c.wheels == w.key);
                    pairs.push((!known, off, p.key, w.key));
                }
            }
        }
        // One person to a two-wheeler: a pair already being judged first, then the person most over its middle.
        pairs.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.total_cmp(&b.1))
                .then(a.2.cmp(&b.2))
                .then(a.3.cmp(&b.3))
        });
        let mut used: Vec<TrackKey> = Vec::new();
        let mut linked: Vec<Candidate> = Vec::new();
        for (_, _, person, wheels) in pairs {
            if used.contains(&person) || used.contains(&wheels) {
                continue;
            }
            used.extend([person, wheels]);
            let (Some(p), Some(w)) = (find(person), find(wheels)) else {
                continue;
            };
            let at = match self
                .candidates
                .iter()
                .position(|c| c.person == person && c.wheels == wheels)
            {
                Some(at) => at,
                None => {
                    self.candidates
                        .retain(|c| c.person != person && c.wheels != wheels);
                    self.candidates.push(Candidate {
                        person,
                        wheels,
                        since_us: at_us,
                        from: (p.rect, w.rect),
                        runs: 0,
                        moved_runs: 0,
                        votes: Vec::new(),
                    });
                    self.candidates.len() - 1
                }
            };
            let c = &mut self.candidates[at];
            c.runs = c.runs.saturating_add(1);
            if let Some(class) = rider_of(w.class) {
                match c.votes.iter_mut().find(|(code, _)| *code == class) {
                    Some((_, sum)) => *sum += w.confidence,
                    None => c.votes.push((class, w.confidence)),
                }
            }
            let (x, y) = moved_whole(c.from.1, w.rect, self.aspect);
            let need = finite(self.settings.moved).max(f32::EPSILON);
            let far = x.abs().max(y.abs()) >= need
                && moved_along((c.from.0, p.rect), (c.from.1, w.rect), x.abs() >= y.abs());
            c.moved_runs = if far {
                c.moved_runs.saturating_add(1)
            } else {
                0
            };
            let runs = if sent(wheels) {
                self.settings.sent_moved_runs
            } else {
                self.settings.moved_runs
            };
            if c.runs >= self.settings.pose_runs && far && c.moved_runs >= runs {
                linked.push(self.candidates.remove(at));
            }
        }
        for c in linked {
            self.link(c, at_us, ended);
        }

        let hold = |since_us| self.looks.limit(self.settings.hold_us, since_us, at_us);
        self.candidates
            .iter()
            .filter(|c| !sent(c.wheels) && elapsed_us(at_us, c.since_us) < hold(c.since_us))
            .map(|c| c.wheels)
            .collect()
    }

    /// Makes a rider of a pair.
    fn link(&mut self, c: Candidate, at_us: Us, ended: &mut Vec<(TrackKey, EndCause)>) {
        self.candidates
            .retain(|o| o.person != c.person && o.wheels != c.wheels);
        // It is part of the rider now, so its own track ends, or what the report holds of it if it was never sent.
        ended.push((c.wheels, EndCause::Taken));
        let class = c
            .votes
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
            .map_or(sw_geom::CYCLIST, |&(class, _)| class);
        match self
            .groups
            .iter_mut()
            .find(|g| g.people.contains(&c.person))
        {
            Some(group) => {
                group.riding = true;
                group.class = class;
                group.wheels = vec![c.wheels];
                group.person_us = at_us;
                group.out_us = None;
            }
            None => self.groups.push(Group {
                key: c.person,
                people: vec![c.person],
                wheels: vec![c.wheels],
                class,
                riding: true,
                hits: 0,
                person_us: at_us,
                out_us: None,
            }),
        }
    }

    /// The class of the two-wheeler under the rider known by `key`, which the report is not told: for the recording rule,
    /// so a camera that records vehicles still records a motorcycle that someone rides.
    pub fn wheels_of(&self, key: TrackKey) -> Option<ClassCode> {
        self.groups
            .iter()
            .find(|g| g.riding && g.key == key)
            .map(|g| {
                if g.class == sw_geom::MOTORCYCLIST {
                    sw_geom::MOTORCYCLE
                } else {
                    sw_geom::BICYCLE
                }
            })
    }

    /// The tracker tracks behind a key the report knows: a rider's own, or the key itself.
    pub fn members(&self, key: TrackKey) -> Vec<TrackKey> {
        match self.groups.iter().find(|g| g.key == key) {
            Some(g) => g.people.iter().chain(&g.wheels).copied().collect(),
            None => vec![key],
        }
    }

    /// Whether tracker track `key` is of a person or a two-wheeler that may yet turn out to be a rider.
    pub fn judging(&self, key: TrackKey) -> bool {
        self.candidates
            .iter()
            .any(|c| c.person == key || c.wheels == key)
    }

    /// The keys the report knows for tracker tracks that all wait (see [`crate::tracker::Tracker::waiting`]): a rider
    /// waits when every one of its tracker tracks does.
    pub fn waiting(&self, keys: &[TrackKey]) -> Vec<TrackKey> {
        let mut out: Vec<TrackKey> = keys
            .iter()
            .copied()
            .filter(|&k| !self.groups.iter().any(|g| g.holds(k)))
            .collect();
        out.extend(
            self.groups
                .iter()
                .filter(|g| g.people.iter().chain(&g.wheels).all(|k| keys.contains(k)))
                .map(|g| g.key),
        );
        out.sort_unstable();
        out
    }

    /// Forgets the keys the report has ended itself, and gives the tracker tracks to let go for them.
    pub fn release(&mut self, keys: &[TrackKey]) -> Vec<TrackKey> {
        let out: Vec<TrackKey> = keys.iter().flat_map(|&key| self.members(key)).collect();
        self.groups.retain(|g| !keys.contains(&g.key));
        self.candidates
            .retain(|c| !out.contains(&c.person) && !out.contains(&c.wheels));
        out
    }
}

impl Group {
    /// The rider gets off: the two-wheeler's tracker tracks are their own again, and the person keeps the track.
    fn part(&mut self) {
        self.riding = false;
        self.wheels.clear();
        self.out_us = None;
    }

    /// Its match at a run: the box around its person and its two-wheeler, or the one of them that was seen.
    fn matched(&mut self, seen: &[Matched]) -> Option<Matched> {
        let person = best(seen, &self.people);
        let wheels = best(seen, &self.wheels);
        let first = person.or(wheels)?;
        self.hits = seen
            .iter()
            .filter(|m| self.holds(m.key))
            .map(|m| m.hits)
            .fold(self.hits, u32::max);
        let rect = match (person, wheels) {
            (Some(p), Some(w)) if p.detection.rect.intersection_area(w.detection.rect) > 0.0 => {
                around(p.detection.rect, w.detection.rect)
            }
            _ => first.detection.rect,
        };
        Some(Matched {
            key: self.key,
            detection: Detection {
                rect,
                confidence: first.detection.confidence,
                class: if self.riding {
                    self.class
                } else {
                    first.detection.class
                },
            },
            strong: person.is_some_and(|m| m.strong) || wheels.is_some_and(|m| m.strong),
            hits: self.hits,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Lifecycle, Report, ReportSettings};
    use sw_geom::{BICYCLE, CYCLIST, MOTORCYCLE, MOTORCYCLIST, VEHICLE};
    use uuid::Uuid;

    const MS: Us = 1_000;
    const P: u64 = 1;
    const B: u64 = 2;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, y, w, h).unwrap()
    }

    /// Someone riding with the bicycle's left edge at `x`: the person over it, feet on the pedals.
    fn rider(x: f32) -> (Rect, Rect) {
        (rect(x + 0.015, 0.40, 0.03, 0.12), rect(x, 0.46, 0.06, 0.08))
    }

    /// The rule and a report behind it, as the camera step joins them.
    struct Scene {
        riders: Riders,
        report: Report,
        at_us: Us,
        /// The time between runs.
        every_us: Us,
        ids: u128,
        hits: Vec<(u64, u32)>,
        /// A tracker track the detector is surer of than of the others.
        confident: Option<u64>,
        /// One whose boxes are weak.
        faint: Option<u64>,
    }

    impl Scene {
        fn new() -> Scene {
            Scene::with(RiderSettings::default())
        }

        fn with(settings: RiderSettings) -> Scene {
            Scene {
                riders: Riders::new(settings, 16.0 / 9.0),
                report: Report::new(ReportSettings::default(), 16.0 / 9.0, Vec::new()),
                at_us: 1_000_000,
                every_us: 100 * MS,
                ids: 0,
                hits: Vec::new(),
                confident: None,
                faint: None,
            }
        }

        /// One detector run, `every_us` after the last: the tracker tracks matched, and those that end. Returns what the
        /// report was given and what it made of it.
        fn run(
            &mut self,
            boxes: &[(u64, ClassCode, Rect)],
            lost: &[u64],
        ) -> (TrackerUpdate, Vec<Lifecycle>) {
            self.at_us += self.every_us;
            let matched = boxes
                .iter()
                .map(|&(key, class, rect)| {
                    let strong = self.faint != Some(key);
                    let at = match self.hits.iter().position(|(k, _)| *k == key) {
                        Some(at) => at,
                        None => {
                            self.hits.push((key, 1 - u32::from(strong)));
                            self.hits.len() - 1
                        }
                    };
                    self.hits[at].1 += u32::from(strong);
                    let hits = self.hits[at].1;
                    Matched {
                        key: TrackKey(key),
                        detection: Detection {
                            rect,
                            confidence: if self.confident == Some(key) {
                                0.8
                            } else {
                                0.6
                            },
                            class,
                        },
                        strong,
                        hits,
                    }
                })
                .collect();
            let update = TrackerUpdate {
                at_us: self.at_us,
                matched,
                ended: lost
                    .iter()
                    .map(|&k| (TrackKey(k), EndCause::Lost))
                    .collect(),
            };
            let report = &self.report;
            let update = self
                .riders
                .pair(update, |key| report.track_of(key).is_some());
            let ids = &mut self.ids;
            let out = self.report.step(&update, &mut || {
                *ids += 1;
                Uuid::from_u128(*ids)
            });
            (update, out.lifecycle)
        }

        /// The classes of the live sent tracks, in the order they started.
        fn live(&self) -> Vec<ClassCode> {
            self.report.live().iter().map(|t| t.class).collect()
        }

        /// Someone rides `runs` runs from `x`, 0.01 of the picture a run.
        fn ride(&mut self, x: f32, runs: usize, wheels: ClassCode) -> f32 {
            let mut x = x;
            for _ in 0..runs {
                let (p, b) = rider(x);
                self.run(&[(P, PERSON, p), (B, wheels, b)], &[]);
                x += 0.01;
            }
            x
        }
    }

    #[test]
    fn a_person_on_a_moving_bicycle_is_one_cyclist_from_the_start() {
        for (wheels, class) in [(BICYCLE, CYCLIST), (MOTORCYCLE, MOTORCYCLIST)] {
            let mut s = Scene::new();
            let mut x = 0.2;
            let mut all = Vec::new();
            for _ in 0..20 {
                let (p, b) = rider(x);
                let (update, events) = s.run(&[(P, PERSON, p), (B, wheels, b)], &[]);
                // The two-wheeler is never given to the report on its own.
                assert_eq!(update.matched.len(), 1);
                assert_eq!(update.matched[0].key, TrackKey(P));
                all.extend(events);
                x += 0.01;
            }
            assert_eq!(s.live(), [class]);
            assert_eq!(s.ids, 1, "one track was ever sent");
            // The box holds the person and what they ride.
            let (p, b) = rider(x - 0.01);
            assert_eq!(s.report.live()[0].last_rect, around(p, b));
            // Sent as a person at once, then found to be riding within half a second.
            let first = match &all[0] {
                Lifecycle::Started(t) => t.clone(),
                other => panic!("{other:?}"),
            };
            assert_eq!(first.class, PERSON);
            let found = all.iter().find_map(|e| match e {
                Lifecycle::Changed(t) | Lifecycle::Confirmed(t) if t.class == class => {
                    Some(t.last_us)
                }
                _ => None,
            });
            assert!(found.is_some_and(|at| at - first.start_us <= 500 * MS));
        }
    }

    /// Runs a second apart: the bicycle is held back for the three a slowed camera's cyclist takes to be known, and no
    /// longer. Not slowed down, a second is all it gets.
    #[test]
    fn a_two_wheeler_is_held_back_for_as_long_as_a_slowed_camera_needs() {
        let sent = |pace_us: Us, runs: usize, moving: bool| {
            let mut s = Scene::new();
            s.every_us = 1_000 * MS;
            s.riders.set_pace(pace_us);
            s.report.set_pace(pace_us);
            (0..runs)
                .map(|n| {
                    let (p, b) = rider(0.2 + if moving { 0.03 * n as f32 } else { 0.0 });
                    s.run(&[(P, PERSON, p), (B, BICYCLE, b)], &[]);
                    s.live()
                })
                .collect::<Vec<_>>()
        };
        let slowed = sent(1_000 * MS, 8, true);
        assert!(slowed.iter().all(|live| live.len() <= 1), "{slowed:?}");
        assert_eq!(slowed[7], [CYCLIST]);
        // The pace comes back to full in between: still held until the bicycle is known to be ridden.
        let mut s = Scene::new();
        s.every_us = 1_000 * MS;
        for n in 0..10 {
            if n == 2 {
                s.every_us = 100 * MS;
            }
            let pace_us = if n < 2 { 1_000 * MS } else { 100 * MS };
            s.riders.set_pace(pace_us);
            s.report.set_pace(pace_us);
            let (p, b) = rider(0.2 + 0.03 * n as f32);
            s.run(&[(P, PERSON, p), (B, BICYCLE, b)], &[]);
            assert!(s.live().len() <= 1, "{n}: {:?}", s.live());
        }
        assert_eq!(s.live(), [CYCLIST]);
        // Someone standing over one: two tracks, once the hold is over.
        let from = |live: &[Vec<ClassCode>]| live.iter().position(|l| l.len() == 2);
        assert_eq!(from(&sent(100 * MS, 8, false)), Some(1));
        assert_eq!(from(&sent(1_000 * MS, 8, false)), Some(4));
    }

    #[test]
    fn the_class_is_the_label_the_two_wheeler_had_most() {
        let mut s = Scene::new();
        let mut x = 0.2;
        for wheels in [
            BICYCLE, MOTORCYCLE, MOTORCYCLE, MOTORCYCLE, BICYCLE, BICYCLE,
        ] {
            let (p, b) = rider(x);
            s.run(&[(P, PERSON, p), (B, wheels, b)], &[]);
            x += 0.01;
        }
        // It keeps the class it got.
        s.ride(x, 10, BICYCLE);
        assert_eq!(s.live(), [MOTORCYCLIST]);
    }

    /// A class map from before vehicles had kinds gives a plain vehicle, which is not known to be a two-wheeler: the
    /// two tracks are sent as before.
    #[test]
    fn a_plain_vehicle_or_a_car_is_never_ridden() {
        for class in [VEHICLE, 201, 204, 205] {
            let mut s = Scene::new();
            s.ride(0.2, 20, class);
            assert_eq!(s.live(), [PERSON, class]);
        }
    }

    #[test]
    fn with_the_rule_off_nothing_is_paired() {
        let mut s = Scene::with(RiderSettings {
            pose_runs: 0,
            ..RiderSettings::default()
        });
        s.ride(0.2, 20, BICYCLE);
        assert_eq!(s.live(), [PERSON, BICYCLE]);
    }

    #[test]
    fn a_person_standing_at_a_parked_bicycle_is_not_a_cyclist() {
        let mut s = Scene::new();
        let (p, b) = rider(0.4);
        for i in 0..100 {
            // Shifting from foot to foot, the bicycle's box a little unsteady.
            let sway = if i % 10 < 5 { 0.003 } else { -0.003 };
            let person = rect(p.x + 2.0 * sway, p.y, p.w, p.h);
            let bicycle = rect(b.x + sway, b.y, b.w, b.h);
            let (update, _) = s.run(&[(P, PERSON, person), (B, BICYCLE, bicycle)], &[]);
            // The bicycle is kept back only while it might be ridden.
            assert_eq!(update.matched.len(), if i < 10 { 1 } else { 2 });
        }
        assert_eq!(s.live(), [PERSON, BICYCLE]);
    }

    /// A person walking in front of a parked bicycle hides one end of it and then the other, so its box's edges move
    /// one at a time.
    #[test]
    fn a_person_walking_past_a_parked_bicycle_is_not_a_cyclist() {
        let mut s = Scene::new();
        let (p, b) = rider(0.4);
        for _ in 0..5 {
            s.run(&[(B, BICYCLE, b)], &[]);
        }
        for i in 0..20 {
            let person = rect(0.36 + 0.006 * i as f32, p.y, p.w, p.h);
            let left = if person.x <= b.x && person.right() > b.x {
                person.right().min(b.right() - 0.02)
            } else {
                b.x
            };
            let right = if person.right() >= b.right() && person.x < b.right() {
                person.x.max(left + 0.02)
            } else {
                b.right()
            };
            // The other end's edge is a little unsteady, the way the person walks.
            let seen = rect(left + 0.002, b.y, right - left, b.h);
            s.run(&[(P, PERSON, person), (B, BICYCLE, seen)], &[]);
        }
        assert_eq!(s.live(), [BICYCLE, PERSON]);
    }

    /// A box moves as a whole by the lesser of two opposite edges, and not at all when only one moves or they part.
    #[test]
    fn a_box_moves_only_as_a_whole() {
        let from = rect(0.4, 0.46, 0.08, 0.16);
        let by = |x: f32, y: f32, w: f32, h: f32| {
            moved_whole(
                from,
                rect(0.4 + x, 0.46 + y, 0.08 + w, 0.16 + h),
                16.0 / 9.0,
            )
        };
        let near = |(x, y): (f32, f32), want: (f32, f32)| {
            assert!(
                (x - want.0).abs() < 0.01 && (y - want.1).abs() < 0.01,
                "{x} {y}"
            );
        };
        near(by(0.04, 0.0, 0.0, 0.0), (0.5, 0.0));
        near(by(-0.04, 0.0, 0.0, 0.0), (-0.5, 0.0));
        near(by(0.0, 0.08, 0.0, 0.0), (0.0, 0.5625));
        // One end hidden, a little unsteady at the other; and grown both ways.
        near(by(0.04, 0.0, -0.036, 0.0), (0.05, 0.0));
        near(by(-0.02, 0.0, 0.04, 0.0), (0.0, 0.0));
    }

    /// Three boxes in a row of a parked bicycle, and of someone standing at it, thrown to one side (headlights sweeping
    /// over them) are not a ride.
    #[test]
    fn a_moments_distorted_boxes_at_a_parked_bicycle_are_not_a_ride() {
        let mut s = Scene::new();
        let (p, b) = rider(0.4);
        for _ in 0..5 {
            s.run(&[(B, BICYCLE, b)], &[]);
        }
        for i in 0..40 {
            let by = if i % 10 >= 7 { 0.02 } else { 0.0 };
            let person = rect(p.x + by, p.y, p.w, p.h);
            let bicycle = rect(b.x + by, b.y, b.w, b.h);
            s.run(&[(P, PERSON, person), (B, BICYCLE, bicycle)], &[]);
        }
        assert_eq!(s.live(), [BICYCLE, PERSON]);
    }

    #[test]
    fn a_cyclist_coming_towards_the_camera_is_one_cyclist() {
        let mut s = Scene::new();
        for i in 0..15 {
            // Seen from the front: narrow, lower in the picture and larger as they come.
            let by = 0.006 * i as f32;
            let person = rect(0.50 - by * 0.2, 0.40 + by * 0.4, 0.04 + by * 0.4, 0.14 + by);
            let bicycle = rect(
                0.505 - by * 0.1,
                0.48 + by,
                0.03 + by * 0.2,
                0.08 + by * 0.4,
            );
            s.run(&[(P, PERSON, person), (B, BICYCLE, bicycle)], &[]);
        }
        assert_eq!(s.live(), [CYCLIST]);
    }

    /// A cyclist passing close to the camera, the bicycle cut off by the bottom of the picture: the boxes of the public
    /// clip `day.mp4` (`rider_clip`, 23.8 to 24.4 s), where the person is up to four times as tall as what shows of it.
    #[test]
    fn a_cyclist_whose_bicycle_the_picture_cuts_off_is_one_cyclist() {
        let mut s = Scene::new();
        for (p, b) in [
            ((0.286, 0.618, 0.135, 0.380), (0.309, 0.875, 0.108, 0.125)),
            ((0.307, 0.617, 0.136, 0.383), (0.330, 0.873, 0.107, 0.127)),
            ((0.328, 0.619, 0.133, 0.381), (0.340, 0.882, 0.113, 0.118)),
            ((0.348, 0.617, 0.133, 0.383), (0.368, 0.882, 0.108, 0.118)),
            ((0.365, 0.619, 0.135, 0.381), (0.375, 0.889, 0.122, 0.111)),
            ((0.380, 0.624, 0.136, 0.376), (0.386, 0.897, 0.126, 0.103)),
            ((0.392, 0.622, 0.139, 0.378), (0.407, 0.905, 0.120, 0.095)),
        ] {
            let boxed = |(x, y, w, h): (f32, f32, f32, f32)| rect(x, y, w, h);
            s.run(&[(P, PERSON, boxed(p)), (B, BICYCLE, boxed(b))], &[]);
        }
        assert_eq!((s.live(), s.ids), (vec![CYCLIST], 1));
    }

    /// A cyclist crossing the owner's street at night, the bicycle found at four runs only: the boxes of 20:49:18 UTC on
    /// 24 December 2026.
    #[test]
    fn a_cyclist_at_night_whose_bicycle_is_found_four_times_is_one_cyclist() {
        let mut s = Scene::new();
        let boxed = |(x, y, w, h): (f32, f32, f32, f32)| rect(x, y, w, h);
        for (p, b) in [
            ((0.517, 0.569, 0.026, 0.145), None),
            (
                (0.503, 0.576, 0.033, 0.142),
                Some((0.499, 0.633, 0.039, 0.104)),
            ),
            (
                (0.500, 0.575, 0.031, 0.149),
                Some((0.493, 0.641, 0.045, 0.104)),
            ),
            ((0.490, 0.575, 0.034, 0.153), None),
            ((0.489, 0.574, 0.031, 0.156), None),
            ((0.484, 0.574, 0.027, 0.157), None),
            (
                (0.466, 0.579, 0.040, 0.162),
                Some((0.469, 0.646, 0.039, 0.102)),
            ),
            (
                (0.463, 0.584, 0.038, 0.163),
                Some((0.465, 0.652, 0.039, 0.105)),
            ),
            ((0.460, 0.586, 0.028, 0.159), None),
        ] {
            let mut boxes = vec![(P, PERSON, boxed(p))];
            boxes.extend(b.map(|b| (B, BICYCLE, boxed(b))));
            s.run(&boxes, &[]);
        }
        assert_eq!((s.live(), s.ids), (vec![CYCLIST], 1));
    }

    /// Someone gets on a bicycle that was parked and rides off: its own track ends as theirs becomes a cyclist's.
    #[test]
    fn riding_off_on_a_parked_bicycle_ends_the_bicycles_track() {
        let mut s = Scene::new();
        let (p, b) = rider(0.3);
        for _ in 0..30 {
            s.run(&[(B, BICYCLE, b)], &[]);
        }
        for _ in 0..30 {
            s.run(&[(P, PERSON, p), (B, BICYCLE, b)], &[]);
        }
        assert_eq!(s.live(), [BICYCLE, PERSON]);
        s.ride(0.3, 20, BICYCLE);
        assert_eq!(s.live(), [CYCLIST]);
        assert_eq!(s.ids, 2);
    }

    /// The same for one parked long enough to be stationary, whose track would be kept unseen had the tracker lost it:
    /// it is known to have gone, so nothing of it is kept for the next thing that stops there.
    #[test]
    fn riding_off_on_a_bicycle_parked_for_long_ends_its_track_at_once() {
        let mut s = Scene::new();
        let (_, b) = rider(0.3);
        for _ in 0..350 {
            s.run(&[(B, BICYCLE, b)], &[]);
        }
        assert!(s.report.live()[0].stationary_since_us.is_some());
        // Away slowly, so they are known to be riding while the bicycle is still about where it stood.
        let mut x = 0.3;
        while !s.live().contains(&CYCLIST) {
            assert!(x < 0.33, "never a cyclist");
            let (p, b) = rider(x);
            s.run(&[(P, PERSON, p), (B, BICYCLE, b)], &[]);
            x += 0.004;
        }
        assert_eq!(s.live(), [CYCLIST]);
        s.ride(x, 20, BICYCLE);
        for _ in 0..5 {
            s.run(&[(9, BICYCLE, b)], &[]);
        }
        let live = s.report.live();
        assert_eq!(
            (live[1].class, live[1].stationary_since_us),
            (BICYCLE, None)
        );
    }

    /// A cyclist who stood still for long and is then not seen: the bicycle's box is the bicycle's, not a cyclist's too.
    #[test]
    fn a_stationary_rider_ends_at_once_when_only_the_bicycle_is_left() {
        let mut s = Scene::new();
        let x = s.ride(0.2, 10, BICYCLE);
        let (p, b) = rider(x);
        for _ in 0..350 {
            s.run(&[(P, PERSON, p), (B, BICYCLE, b)], &[]);
        }
        assert!(s.report.live()[0].stationary_since_us.is_some());
        s.run(&[(B, BICYCLE, b)], &[P]);
        for _ in 0..31 {
            s.run(&[(B, BICYCLE, b)], &[]);
        }
        assert_eq!(s.live(), [BICYCLE]);
    }

    /// A second bicycle taken for the rider's own at a run that missed theirs is let go when theirs is back: it is a
    /// track of its own, and the rider stays with the one they ride.
    #[test]
    fn a_bicycle_ridden_past_at_a_missed_run_is_let_go() {
        // Whether or not the rider is seen at the run theirs is back.
        for seen in [true, false] {
            let mut s = Scene::new();
            let mut x = s.ride(0.2, 10, BICYCLE);
            let parked = rider(x).1;
            s.confident = Some(3);
            s.run(&[(P, PERSON, rider(x).0), (3, BICYCLE, parked)], &[]);
            assert!(s.riders.groups[0].holds(TrackKey(3)), "taken for theirs");
            for i in 0..30 {
                x += 0.01;
                let (p, b) = rider(x);
                let mut boxes = vec![(B, BICYCLE, b), (3, BICYCLE, parked)];
                let mut whole = b;
                if seen || i > 0 {
                    boxes.push((P, PERSON, p));
                    whole = around(p, b);
                }
                let (update, _) = s.run(&boxes, &[]);
                let given: Vec<(TrackKey, Rect)> = update
                    .matched
                    .iter()
                    .map(|m| (m.key, m.detection.rect))
                    .collect();
                assert_eq!(given, [(TrackKey(P), whole), (TrackKey(3), parked)], "{i}");
            }
            assert_eq!((s.live(), s.ids), (vec![CYCLIST, BICYCLE], 2));
        }
    }

    /// What a rider's group takes is no longer half of a pair being judged.
    #[test]
    fn a_tracker_track_a_rider_takes_leaves_the_pair_it_was_judged_in() {
        let mut s = Scene::new();
        let x = s.ride(0.2, 10, BICYCLE);
        // Someone else at a second bicycle, close by: judged, the bicycle kept back.
        let (p, b) = rider(x);
        let near = |r: Rect| rect(r.x + 0.02, r.y, r.w, r.h);
        let boxes = [
            (P, PERSON, p),
            (B, BICYCLE, b),
            (4, PERSON, near(p)),
            (3, BICYCLE, near(b)),
        ];
        s.run(&boxes, &[]);
        assert_eq!(s.riders.candidates.len(), 1);
        s.run(&[boxes[0], boxes[2], boxes[3]], &[]);
        assert!(s.riders.groups[0].holds(TrackKey(3)));
        assert!(s.riders.candidates.is_empty());
    }

    /// The report forgets the single sighting it holds of a tracker track that becomes part of a rider.
    #[test]
    fn nothing_is_held_for_a_tracker_track_that_became_part_of_a_rider() {
        let mut s = Scene::new();
        s.run(&[(B, BICYCLE, rider(0.2).1)], &[]);
        assert_eq!(s.report.unsent(), 1);
        let x = s.ride(0.21, 10, BICYCLE);
        assert_eq!(s.live(), [CYCLIST]);
        s.run(&[(P, PERSON, rider(x).0)], &[B]);
        assert_eq!(s.report.unsent(), 0);
        // A new tracker track of the bicycle, first seen out of the pose, so held by the report; then in it, so taken.
        let (p, b) = rider(x);
        let off = rect(b.x + 0.05, b.y, b.w, b.h);
        s.run(&[(P, PERSON, p), (8, BICYCLE, off)], &[]);
        assert_eq!(s.report.unsent(), 1);
        s.run(&[(P, PERSON, p), (8, BICYCLE, b)], &[]);
        assert!(s.riders.groups[0].holds(TrackKey(8)));
        assert_eq!(s.report.unsent(), 0);
        // It ends before the rider does.
        s.run(&[(P, PERSON, p)], &[8]);
        s.run(&[], &[P]);
        assert_eq!(s.report.unsent(), 0);
    }

    /// A cyclist passing close to someone standing still is first taken for them, by the tracker track's first box. Once
    /// known to be riding they are someone else: the one who stands there stays a person, the cyclist is a track.
    #[test]
    fn a_cyclist_starting_at_someone_standing_still_leaves_them_a_person() {
        // With the one who stands there seen at every run, and hidden behind the cyclist.
        for hidden in [false, true] {
            let mut s = Scene::new();
            let stands = rect(0.40, 0.40, 0.04, 0.14);
            for _ in 0..350 {
                s.run(&[(9, PERSON, stands)], &[]);
            }
            let id = s.report.live()[0].id;
            for i in 0..20 {
                let x = 0.39 + 0.005 * i as f32;
                let (p, b) = rider(x);
                let mut boxes = vec![(P, PERSON, p), (B, BICYCLE, b)];
                if !hidden || !(2..=8).contains(&i) {
                    boxes.push((9, PERSON, stands));
                }
                s.run(&boxes, &[]);
                if i == 2 {
                    assert_eq!(s.report.track_of(TrackKey(P)), Some(id), "taken for them");
                }
            }
            let live = s.report.live();
            assert_eq!(live[0].id, id);
            assert_eq!((s.live(), s.ids), (vec![PERSON, CYCLIST], 2), "{hidden}");
            assert_eq!(live[0].last_rect, stands);
        }
    }

    /// Runs `test` on a thread of its own and fails if it has not ended after 10 s, so a loop without an end is a
    /// failure and not a suite that hangs.
    fn within_10_s(test: impl FnOnce() + Send + 'static) {
        let (done, ended) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            test();
            let _ = done.send(());
        });
        match ended.recv_timeout(std::time::Duration::from_secs(10)) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("still running after 10 s"),
            // It passed, or panicked and dropped its end: joining tells which.
            _ => thread
                .join()
                .unwrap_or_else(|e| std::panic::resume_unwind(e)),
        }
    }

    /// A cyclist passing two people who stand still close together, near both when known to be riding: neither is them,
    /// whichever of the two is seen then. The cyclist has a track of their own from that run, measured at every one.
    #[test]
    fn a_cyclist_starting_between_two_people_standing_still_is_neither() {
        for hidden in [vec![8, 9], vec![8], vec![9], vec![]] {
            within_10_s(move || {
                let mut s = Scene::new();
                let stand = [
                    (8, PERSON, rect(0.400, 0.40, 0.05, 0.14)),
                    (9, PERSON, rect(0.422, 0.40, 0.05, 0.14)),
                ];
                for _ in 0..350 {
                    s.run(&stand, &[]);
                }
                assert_eq!(s.live(), [PERSON, PERSON]);
                let mut rode = 0;
                for i in 0..20 {
                    // Slowly from where they are known to be riding, so still near both for some runs.
                    let x = if i < 4 {
                        0.391 + 0.005 * i as f32
                    } else {
                        0.402 + 0.001 * i as f32
                    };
                    let (p, b) = rider(x);
                    let mut boxes = vec![(P, PERSON, p), (B, BICYCLE, b)];
                    boxes.extend(stand.iter().filter(|(k, ..)| i < 2 || !hidden.contains(k)));
                    let (update, _) = s.run(&boxes, &[]);
                    if i == 2 {
                        assert!(s.report.track_of(TrackKey(P)).is_some(), "taken for one");
                    }
                    if update.matched.iter().any(|m| m.detection.class == CYCLIST) {
                        rode += 1;
                        let own = s.report.track_of(TrackKey(P));
                        let live = s.report.live();
                        let track = live.iter().find(|t| Some(t.id) == own).unwrap();
                        assert_eq!((track.class, track.last_us), (CYCLIST, s.at_us), "run {i}");
                    }
                }
                assert!(rode > 10);
                assert_eq!((s.live(), s.ids), (vec![PERSON, PERSON, CYCLIST], 3));
            });
        }
    }

    /// Someone faint until they are known to be riding is sent as a cyclist at once, however close to a person standing
    /// still, seen at that run or not.
    #[test]
    fn a_cyclist_first_sent_at_someone_standing_still_is_measured_at_once() {
        let mut s = Scene::new();
        let stands = (9, PERSON, rect(0.40, 0.40, 0.04, 0.14));
        for _ in 0..350 {
            s.run(&[stands], &[]);
        }
        s.faint = Some(P);
        let mut x = 0.380;
        while !s.riders.groups.iter().any(|g| g.riding) {
            assert!(x < 0.42, "never a cyclist");
            let (p, b) = rider(x);
            s.run(&[(P, PERSON, p), (B, BICYCLE, b), stands], &[]);
            x += 0.005;
        }
        assert_eq!(s.live(), [PERSON, CYCLIST]);
        assert_eq!(s.report.live()[1].last_us, s.at_us);
    }

    /// A parked bicycle's track can hold two tracker tracks: one only the still hold keeps, and a newer one of the same
    /// bicycle half hidden by who gets on it. Ridden off by the newer, its track ends. While the other has been unseen for
    /// a moment only, it may be another bicycle, behind this one, and the track stays.
    #[test]
    fn a_ridden_bicycles_track_does_not_wait_for_a_tracker_track_only_the_hold_keeps() {
        for waits in [true, false] {
            let mut s = Scene::new();
            let (_, b) = rider(0.3);
            for _ in 0..350 {
                s.run(&[(7, BICYCLE, b)], &[]);
            }
            let id = s.report.live()[0].id;
            for _ in 0..3 {
                s.run(&[(B, BICYCLE, b)], &[]);
            }
            assert_eq!(s.report.keys_of(id), [TrackKey(7), TrackKey(B)]);
            if waits {
                s.report.set_waiting(&[TrackKey(7)]);
            }
            for i in 0..8 {
                let (p, b) = rider(0.3 + 0.004 * i as f32);
                s.run(&[(P, PERSON, p), (B, BICYCLE, b)], &[]);
            }
            let left = if waits {
                vec![CYCLIST]
            } else {
                vec![BICYCLE, CYCLIST]
            };
            assert_eq!(s.live(), left);
            let released: &[TrackKey] = if waits { &[TrackKey(7)] } else { &[] };
            assert_eq!(s.report.take_released(), released);
        }
    }

    /// Getting off: the person's track goes on, a cyclist still, on the person alone, and the bicycle left standing is a
    /// track of its own that has not moved.
    #[test]
    fn getting_off_leaves_the_track_to_the_person_and_starts_one_for_the_bicycle() {
        let mut s = Scene::new();
        let x = s.ride(0.2, 20, BICYCLE);
        let (p, b) = rider(x);
        let id = s.report.live()[0].id;
        for i in 0..30 {
            let person = rect(p.x + 0.006 * i as f32, 0.42, p.w, 0.13);
            s.run(&[(P, PERSON, person), (B, BICYCLE, b)], &[]);
        }
        assert_eq!(s.live(), [CYCLIST, BICYCLE]);
        let live = s.report.live();
        assert_eq!(live[0].id, id);
        assert!(live[0].last_rect.w <= p.w + 1e-4, "the person alone");
        assert_eq!(live[1].last_rect, b);
        assert_eq!(live[1].moved_us, None);
        assert_eq!(s.riders.wheels_of(TrackKey(P)), None);
    }

    /// A box or two out of the pose does not part them.
    #[test]
    fn a_moment_out_of_the_pose_does_not_part_a_rider() {
        let mut s = Scene::new();
        let x = s.ride(0.2, 20, BICYCLE);
        let (p, b) = rider(x);
        for _ in 0..5 {
            s.run(
                &[
                    (P, PERSON, rect(p.x + 0.08, p.y, p.w, p.h)),
                    (B, BICYCLE, b),
                ],
                &[],
            );
        }
        s.ride(x, 5, BICYCLE);
        assert_eq!(s.live(), [CYCLIST]);
        assert_eq!(s.ids, 1);
    }

    #[test]
    fn a_rider_whose_person_is_missed_goes_on_and_parts_once_nobody_is_seen() {
        let mut s = Scene::new();
        let mut x = s.ride(0.2, 10, BICYCLE);
        for _ in 0..8 {
            s.run(&[(B, BICYCLE, rider(x).1)], &[]);
            x += 0.01;
        }
        assert_eq!(s.report.live()[0].last_us, s.at_us, "still measured");
        // The tracker has let the person go; the same person, found again, continues the track.
        s.run(&[(B, BICYCLE, rider(x).1)], &[P]);
        for _ in 0..5 {
            x += 0.01;
            let (p, b) = rider(x);
            s.run(&[(7, PERSON, p), (B, BICYCLE, b)], &[]);
        }
        assert_eq!((s.live(), s.ids), (vec![CYCLIST], 1));
        // Then nobody: 3 s later the bicycle is on its own.
        s.run(&[(B, BICYCLE, rider(x).1)], &[7]);
        for _ in 0..31 {
            s.run(&[(B, BICYCLE, rider(x).1)], &[]);
        }
        assert_eq!((s.live(), s.ids), (vec![BICYCLE], 2));
    }

    #[test]
    fn a_rider_whose_bicycle_is_missed_takes_it_back() {
        let mut s = Scene::new();
        let mut x = s.ride(0.2, 10, BICYCLE);
        s.run(&[(P, PERSON, rider(x).0)], &[B]);
        for _ in 0..10 {
            x += 0.01;
            s.run(&[(P, PERSON, rider(x).0)], &[]);
        }
        for _ in 0..10 {
            x += 0.01;
            let (p, b) = rider(x);
            let (update, _) = s.run(&[(P, PERSON, p), (8, BICYCLE, b)], &[]);
            assert_eq!(update.matched.len(), 1);
        }
        assert_eq!((s.live(), s.ids), (vec![CYCLIST], 1));
    }

    #[test]
    fn a_rider_ends_with_the_last_of_its_tracker_tracks() {
        let mut s = Scene::new();
        let x = s.ride(0.2, 10, BICYCLE);
        let (update, _) = s.run(&[(B, BICYCLE, rider(x).1)], &[P]);
        assert!(update.ended.is_empty());
        let (update, events) = s.run(&[], &[B]);
        assert_eq!(update.ended, [(TrackKey(P), EndCause::Lost)]);
        assert!(matches!(&events[..], [Lifecycle::Ended(t)] if t.class == CYCLIST));
        assert!(s.riders.groups.is_empty());
    }

    /// A passenger stays a person of their own: a two-wheeler has one rider.
    #[test]
    fn a_second_person_on_the_two_wheeler_is_their_own_track() {
        let mut s = Scene::new();
        for i in 0..20 {
            let x = 0.2 + 0.01 * i as f32;
            let (p, b) = rider(x);
            let behind = rect(x - 0.005, 0.41, 0.03, 0.11);
            s.run(
                &[(P, PERSON, p), (B, MOTORCYCLE, b), (3, PERSON, behind)],
                &[],
            );
        }
        let mut live = s.live();
        live.sort_unstable();
        assert_eq!(live, [PERSON, MOTORCYCLIST]);
    }

    /// The report's keys stand for a rider's tracker tracks in what the camera step passes back to the tracker.
    #[test]
    fn a_riders_key_stands_for_its_tracker_tracks() {
        let mut s = Scene::new();
        s.ride(0.2, 10, MOTORCYCLE);
        let (p, b, other) = (TrackKey(P), TrackKey(B), TrackKey(9));
        assert_eq!(s.riders.wheels_of(p), Some(MOTORCYCLE));
        assert_eq!(s.riders.members(p), [p, b]);
        assert_eq!(s.riders.members(other), [other]);
        assert_eq!(s.riders.waiting(&[b, other]), [other]);
        assert_eq!(s.riders.waiting(&[p, b, other]), [p, other]);
        assert_eq!(s.riders.release(&[p, other]), [p, b, other]);
        assert_eq!(s.riders.members(p), [p]);
    }

    #[test]
    fn degenerate_settings_and_times_do_not_panic() {
        for value in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
            let mut s = Scene::with(RiderSettings {
                pose_runs: 1,
                moved: value,
                moved_runs: 0,
                sent_moved_runs: 0,
                hold_us: Us::MIN,
                part_us: Us::MIN,
                alone_us: Us::MIN,
            });
            s.ride(0.2, 5, BICYCLE);
            s.at_us = Us::MAX - 1_000 * MS;
            s.ride(0.2, 3, BICYCLE);
            s.riders.aspect = value;
            s.ride(0.2, 3, BICYCLE);
        }
    }
}
