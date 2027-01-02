//! One per-stream dispatch point orders incident changes, pre-roll and live pictures.
use crate::config::Mode;
#[cfg(test)]
use crate::config::Policy;
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};
use sw_analysis::runtime::CueState;
use sw_ingest::{Event, PacketBus};
use sw_media::{AccessUnit, SoundUnit, UnitSink};
use sw_store::Writer;
use tokio::sync::watch;

/// How much longer than its pre-roll an incident-mode stream keeps its pictures: an analysis cue is decided after the
/// window it stands for begins (a motion interval wants recording only once it has lasted 2 s, an object at a
/// detector run, each after the analysis delay), and the window's start must still be there when the cue comes. A
/// `Start` can come together with its `End` (the cue task woke only after the window closed): the shortest motion
/// window ends 3 s (the quiet gap) after its 2 s, so its start is 5 s plus the pre-roll back when the `End` is
/// decided, and 5 s more are kept for the analysis delay and the cue task waking late.
const CUE_LATE_US: i64 = 10_000_000;

/// After an analysis `End` whose window end is still ahead, how long past it, by the clock, the recording stops if no
/// picture shows the window passed (the stream stopped).
const END_SLACK: Duration = Duration::from_secs(1);

/// A change into incident mode, as the first cue task of its generation takes it over: the cue watch's `starts` read
/// at the change, so a window starting after it counts as new, and whether the change started recording an open
/// window, so the task ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub starts: u64,
    pub recording: bool,
}

#[derive(Clone, Copy, clap::ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    Start,
    Extend,
    End,
}
pub struct Recording {
    bus: PacketBus,
    writer: Option<Writer>,
    mode: Mode,
    pre_us: i64,
    post: Duration,
    active: bool,
    finish: Option<Instant>,
    /// An analysis `End`'s window end: the recording stops at the first picture after it.
    until_wall: Option<i64>,
    last_wall: Option<i64>,
    last_saved: u64,
    waiting_key: bool,
    /// Writing only because the mode before an in-place change was: the recording stops at the next key, unless
    /// an incident's `Start` takes it over first.
    carry: bool,
    /// A lowered reach not yet applied to the ring: the reach, and the picture time from which it
    /// applies, once a cue decided under the reach before the edit can no longer come.
    shrink: Option<(i64, i64)>,
    /// Counts the in-place mode changes. A cue task is made for one generation, and its cues do
    /// nothing once the mode has changed since, whatever the order the changes and the cues reach the recording in.
    generation: u64,
    /// The camera's cue watch, while its analysis runs, so entering incident mode can act on the cue window open at
    /// that moment.
    cues: Option<watch::Receiver<CueState>>,
    /// What the change into incident mode did, for the first cue task made for its generation to start from, with the
    /// watch its count was read from.
    handoff: Option<(Handoff, watch::Receiver<CueState>)>,
    /// An end armed when a `Start` came (its clock deadline and window end): the next `End` arms no earlier, so a
    /// successor never cuts short what an earlier incident was promised.
    floor: Option<(Instant, Option<i64>)>,
    /// When sound that waits for an event was last looked through.
    sound_looked: i64,
    /// Its sound is recorded too.
    with_sound: bool,
    pub observations: crate::telemetry::Observations,
}
impl Recording {
    #[cfg(test)]
    pub fn new(writer: Writer, policy: Policy) -> Self {
        let pre_us = i64::from(policy.pre_seconds.unwrap_or(5)) * 1_000_000;
        Self::configured(
            Some(writer),
            policy.mode.unwrap_or_default(),
            pre_us,
            u64::from(policy.post_seconds.unwrap_or(10)) * 1_000_000,
            pre_us,
        )
    }
    /// A stream's recording with its own pre-roll and post-roll, which a cue without a window edge uses.
    /// `cue_pre_us` is the pre-roll of the incidents whose cues it follows (the camera's main stream's),
    /// which its packet bus must reach back by too: see [`Recording::ring_us`].
    pub fn configured(
        writer: Option<Writer>,
        mode: Mode,
        pre_us: i64,
        post_us: u64,
        cue_pre_us: i64,
    ) -> Self {
        Self {
            bus: PacketBus::new(Self::ring_us(mode, pre_us, cue_pre_us)),
            writer,
            mode,
            pre_us,
            post: Duration::from_micros(post_us),
            active: false,
            finish: None,
            until_wall: None,
            last_wall: None,
            last_saved: 0,
            waiting_key: true,
            carry: false,
            shrink: None,
            generation: 0,
            cues: None,
            handoff: None,
            floor: None,
            sound_looked: 0,
            with_sound: false,
            observations: Default::default(),
        }
    }
    /// How far back a stream's packet bus keeps pictures for recording. Only an incident-mode stream needs any: the
    /// longer of its own pre-roll and the pre-roll of the incidents whose cues it follows, plus [`CUE_LATE_US`]. The
    /// two differ for a sub stream in incident mode, whose cue windows reach back by the main stream's pre-roll
    /// whatever its own.
    pub fn ring_us(mode: Mode, pre_us: i64, cue_pre_us: i64) -> i64 {
        if mode == Mode::IncidentsOnly {
            pre_us.max(cue_pre_us).max(0).saturating_add(CUE_LATE_US)
        } else {
            0
        }
    }
    /// The stream's recording settings changed in place, with its lane, bus and ingest kept: the source stays
    /// connected, analysis and live view go on, and only what the recording writes changes.
    ///
    /// - The packet bus takes the reach [`Recording::ring_us`] gives for the new settings (`cue_pre_us` is the
    ///   incidents' pre-roll, the main stream's): a longer one at once, keeping groups from now on, so it holds
    ///   the whole reach only once it has had that long to fill. A shorter one in incident
    ///   mode applies only once the edit is older, on the pictures' time, than the reach before it (the old pre-roll
    ///   plus the 10 s kept for a cue's delay): until then a cue analysis decided under the old pre-roll still finds
    ///   the start of its window. Leaving incident mode drops the ring's reach at once, since no
    ///   cue of the old mode is followed after it.
    /// - A new post-roll applies to the next end armed after the change; an end already armed keeps its time.
    /// - To continuous: the recording goes on if it was writing, or starts from the stream's last key at or before
    ///   now that the ring holds, so there is no gap the old mode would not have had.
    /// - To incidents: from continuous, the recording goes on to the next key and stops there, unless an incident's
    ///   `Start` takes it over first. The open segment is left as an incident's end leaves it, for a `Start` to
    ///   continue with no gap while the ring still holds what follows it. With the camera's cue watch attached
    ///   ([`Recording::attach_cues`]), the cue window open at the change is acted on at once: an
    ///   active window starts recording, or goes on with what continuous was writing, from its window start; an
    ///   ended one whose window end is still ahead of the newest picture is recorded to that edge; one that ended
    ///   before is history. The cue task made for the change then starts from that moment ([`Recording::handoff`]).
    /// - To off: the recording goes on to the next key and stops there, an open incident included, and the segment is
    ///   sealed (readable and indexed); one not writing seals any segment it left open at once.
    ///
    /// Footage written in the new mode starts a segment of its class (continuous or incident) at the next key, with
    /// no gap ([`sw_store::Writer::set_incident`]).
    pub fn reconfigure(
        &mut self,
        mode: Mode,
        pre_us: i64,
        post_us: u64,
        cue_pre_us: i64,
    ) -> Result<()> {
        self.tick()?;
        self.pre_us = pre_us;
        self.post = Duration::from_micros(post_us);
        self.resize(mode, Self::ring_us(mode, pre_us, cue_pre_us));
        let old = self.mode;
        if mode == old {
            return Ok(());
        }
        let writing = old == Mode::Continuous || self.active;
        self.mode = mode;
        self.generation += 1;
        self.handoff = None;
        self.floor = None;
        if mode != Mode::Off
            && let Some(writer) = &mut self.writer
        {
            writer.set_incident(mode == Mode::IncidentsOnly);
        }
        match mode {
            Mode::Continuous => {
                self.active = false;
                self.carry = false;
                self.finish = None;
                self.until_wall = None;
                if !writing && let Some(newest) = self.last_wall {
                    self.resume(newest)?;
                }
            }
            Mode::IncidentsOnly => {
                if old == Mode::Continuous {
                    self.active = true;
                    self.carry = true;
                }
                let cues = self.cues.clone();
                if let Some(cues) = cues {
                    let state = *cues.borrow();
                    let mut recording = false;
                    if state.active {
                        self.cue(Trigger::Start, state.from_us)?;
                        recording = true;
                    } else if let Some(until) = state.until_us
                        && self.last_wall.is_none_or(|last| until > last)
                    {
                        self.cue(Trigger::Start, state.from_us)?;
                        self.cue(Trigger::End, Some(until))?;
                    }
                    self.handoff = Some((
                        Handoff {
                            starts: state.starts,
                            recording,
                        },
                        cues,
                    ));
                }
            }
            Mode::Off => {
                self.finish = None;
                self.until_wall = None;
                if writing {
                    self.active = true;
                    self.carry = true;
                } else {
                    self.seal()?;
                }
            }
        }
        Ok(())
    }
    /// Gives the ring a new reach, holding a shorter one in incident mode as [`Recording::reconfigure`] says.
    fn resize(&mut self, mode: Mode, reach: i64) {
        let held = self.bus.pre_us();
        let shrinking = mode == Mode::IncidentsOnly && self.mode == Mode::IncidentsOnly;
        match self.last_wall {
            // The same lowered reach again (the engine reapplies an unchanged plan, every 5 s while a location is
            // unreadable): the deadline stays, or each reapply would put it off.
            Some(_) if shrinking && self.shrink.is_some_and(|(pending, _)| pending == reach) => {}
            Some(last) if shrinking && reach < held => {
                // Cues decided before this edit may reach back by the reach the ring holds now; the deadline is never
                // brought earlier.
                let at = last.saturating_add(held);
                let at = self.shrink.map_or(at, |(_, pending)| pending.max(at));
                self.shrink = Some((reach, at));
            }
            _ => {
                self.shrink = None;
                self.bus.set_pre_us(reach);
            }
        }
    }
    /// Whether the recording is in incident mode, the only mode that takes cues.
    pub fn incident_mode(&self) -> bool {
        self.mode == Mode::IncidentsOnly
    }
    /// The mode generation the recording is in: see [`Recording::cue_in`].
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Gives the recording its camera's cue watch, while the camera's analysis runs, whatever the stream's mode, so a
    /// change into incident mode can act on the window open at that moment.
    pub fn attach_cues(&mut self, cues: &watch::Receiver<CueState>) {
        if !self.cues.as_ref().is_some_and(|c| c.same_channel(cues)) {
            self.cues = Some(cues.clone());
        }
    }
    /// The camera's analysis ended: its watch `cues`, if it is the one attached, is let go, or
    /// whatever watch is attached with `None` (the camera is not analysed now), so a later
    /// change into incident mode cannot act on what it last said (a window it left open, with no cue task to end
    /// it). A change into incident mode not yet taken over by a cue task, which started recording an open window of
    /// that watch, ends it, as the task would have.
    pub fn detach_cues(&mut self, cues: Option<&watch::Receiver<CueState>>) {
        let gone = |c: &watch::Receiver<CueState>| cues.is_none_or(|cues| c.same_channel(cues));
        if self.cues.as_ref().is_some_and(gone) {
            self.cues = None;
        }
        if let Some((handoff, from)) = self.handoff.take() {
            if !gone(&from) {
                self.handoff = Some((handoff, from));
            } else if handoff.recording && self.active {
                let _ = self.cue(Trigger::End, None);
            }
        }
    }
    /// What the change into incident mode of the current generation did, once, for a cue task following `cues`: the
    /// first task made for it starts from there; any later one (the camera's analysis added again) from the cue state
    /// it subscribes to. A task on another watch than the one the change read (analysis replaced since) counts that
    /// watch's starts from now, not the old watch's, and still ends what the change started.
    pub fn handoff(&mut self, cues: &watch::Receiver<CueState>) -> Option<Handoff> {
        let (handoff, from) = self.handoff.take()?;
        Some(if from.same_channel(cues) {
            handoff
        } else {
            Handoff {
                starts: cues.borrow().starts,
                ..handoff
            }
        })
    }
    /// The writer of a lane built while it did not record (off), given when an in-place change makes it record.
    pub fn set_writer(&mut self, writer: Writer) {
        self.writer = Some(writer);
    }
    pub fn bus(&self) -> PacketBus {
        self.bus.clone()
    }
    /// Ends the open segment, if any: the next picture written starts a new one at a key.
    fn seal(&mut self) -> Result<()> {
        if !self.waiting_key {
            if let Some(writer) = &self.writer {
                writer.discontinuity()?;
            }
            self.waiting_key = true;
        }
        Ok(())
    }
    /// Writes the ring from the last key at or before `from`, continuing the open segment when the ring holds the
    /// picture after the last one written, or starting a new one at a key. If the ring dropped pictures after its
    /// retained keyframe (`truncated`), that lone keyframe is unusable for recording: seal any open segment and wait
    /// for the next keyframe rather than writing a one-picture segment.
    fn resume(&mut self, from: i64) -> Result<()> {
        let prefix = self.bus.since(from);
        if prefix.truncated {
            self.seal()?;
            return Ok(());
        }
        if prefix
            .frames
            .first()
            .is_none_or(|u| u.sequence > self.last_saved.saturating_add(1))
        {
            self.seal()?;
        }
        for u in prefix.frames {
            self.write(u)?;
        }
        Ok(())
    }
    fn write(&mut self, u: AccessUnit) -> Result<()> {
        if u.sequence <= self.last_saved || self.waiting_key && !u.key {
            return Ok(());
        }
        let sequence = u.sequence;
        if let Some(writer) = &self.writer {
            writer.push(u)?;
        }
        self.last_saved = sequence;
        self.waiting_key = false;
        Ok(())
    }
    /// The camera's next block of sound, for a stream that records it. The writer keeps it where it writes pictures,
    /// whichever of the two comes first. Between events it waits as long as the pictures of its moment do, since an event
    /// may still reach back to them.
    pub fn sound(&mut self, unit: SoundUnit) {
        let Some(writer) = self.writer.as_ref().filter(|_| self.with_sound) else {
            return;
        };
        if self.mode == Mode::Off && !self.active {
            return;
        }
        let now = unit.wall_us;
        writer.sound(unit);
        let waits = self.mode == Mode::IncidentsOnly && !self.active;
        if waits && now.abs_diff(self.sound_looked) >= 1_000_000 {
            self.sound_looked = now;
            let oldest = self.bus.oldest_us().or(self.last_wall).unwrap_or(now);
            writer.forget_sound(oldest.min(now));
        }
    }
    /// Whether the stream's sound is recorded from now on. Turned off, no block is taken any more, whoever still holds one,
    /// and what waits for an event is let go.
    pub fn keep_sound(&mut self, on: bool) {
        self.with_sound = on;
        if let Some(writer) = self.writer.as_ref().filter(|_| !on) {
            writer.forget_sound(i64::MAX);
        }
    }
    pub fn tick(&mut self) -> Result<()> {
        if self.finish.is_some_and(|t| Instant::now() >= t) {
            self.active = false;
            self.finish = None;
            self.until_wall = None;
            // Stop accepting pictures immediately. Keep the open segment only while an
            // overlapping pre-roll could still resume it without duplicating pictures.
        }
        Ok(())
    }
    pub fn trigger(&mut self, action: Trigger) -> Result<()> {
        self.cue(action, None)
    }
    /// [`Recording::cue`] from a cue task made for mode generation `generation`: once the mode has changed since, the
    /// cue does nothing, so a cue held in dispatch across mode changes cannot start a recording
    /// no task will end, or end a successor's.
    pub fn cue_in(&mut self, generation: u64, action: Trigger, edge_us: Option<i64>) -> Result<()> {
        if generation != self.generation {
            return Ok(());
        }
        self.cue(action, edge_us)
    }
    /// [`Recording::trigger`] with the edge of the window an analysis cue stands for, on the pictures' time axis
    /// (`wall_us`), so the recording is the range the incidents advertise: a `Start` writes from the last key at or
    /// before `edge_us` (in place of the newest picture less the pre-roll), and an `End` records up to the last
    /// picture at or before `edge_us` (in place of the post-roll from now). `None` is `trigger`'s timing.
    pub fn cue(&mut self, action: Trigger, edge_us: Option<i64>) -> Result<()> {
        ensure!(
            self.mode == Mode::IncidentsOnly,
            "stream is not configured for incident recording"
        );
        self.tick()?;
        match action {
            Trigger::Start => {
                // An end already armed stays as a floor for the next `End`, on the picture edge and the clock alike.
                if let Some(armed) = self.finish.take() {
                    let edge = self.until_wall.take();
                    self.floor = Some(match self.floor {
                        Some((clock, floor_edge)) => (
                            clock.max(armed),
                            match (floor_edge, edge) {
                                (Some(a), Some(b)) => Some(a.max(b)),
                                (a, b) => a.or(b),
                            },
                        ),
                        None => (armed, edge),
                    });
                }
                // Recording carried over from continuous becomes this incident's: it goes on, with no gap.
                self.carry = false;
                if !self.active {
                    self.active = true;
                    let from = edge_us.unwrap_or(self.last_wall.unwrap_or(0) - self.pre_us);
                    self.resume(from)?;
                }
            }
            Trigger::Extend => {
                ensure!(self.active, "no active incident");
                // Never earlier than the end armed (a shorter post-roll since). An `Extend` that does not move
                // the deadline keeps the armed window end too, so the recording still stops at its picture edge;
                // one that moves it stops on the clock alone.
                if let Some(armed) = self.finish {
                    let extended = Instant::now() + self.post;
                    if extended > armed {
                        self.finish = Some(extended);
                        self.until_wall = None;
                    }
                }
            }
            Trigger::End => {
                ensure!(self.active, "no active incident");
                // A floor left by an end armed before the last `Start` is armed again, for this `End` to extend.
                if let Some((clock, edge)) = self.floor.take()
                    && self.finish.is_none()
                {
                    self.finish = Some(clock);
                    self.until_wall = edge;
                }
                let now = Instant::now();
                let finish = match (edge_us, self.last_wall) {
                    // Pictures up to the window end are still to come: the first after it stops the recording
                    // (`event`), and the clock does if none comes.
                    (Some(until), Some(last)) if until > last => {
                        let left = u64::try_from(until - last).unwrap_or(0);
                        now + Duration::from_micros(left) + END_SLACK
                    }
                    // No picture yet (a sub stream whose lane has only just started): the end stays
                    // armed for the pictures to come, and a clock stops the recording if none passes it. The clock
                    // gives the first pictures time to come whatever the stream's own post-roll (none expired at once):
                    // at least the 10 s the ring keeps for a cue's delay, or the window's time
                    // left by the server's clock when that is longer.
                    (Some(until), None) => {
                        let left = until.saturating_sub(sw_ingest::wall_clock_us());
                        let fallback = Duration::from_micros(
                            u64::try_from(left.max(CUE_LATE_US)).unwrap_or(0),
                        );
                        now + self.post.max(fallback) + END_SLACK
                    }
                    (Some(_), Some(_)) => now,
                    (None, _) => now + self.post,
                };
                // An end already armed is never brought earlier: the later clock deadline stands,
                // and so does its window end when this `End` has none, so `retire`'s fallback `End` after a follower's
                // own changes nothing. Two window ends keep the later; an end armed on the clock alone stays so.
                let (until, finish) = match self.finish {
                    Some(armed) => (
                        match (self.until_wall, edge_us) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (armed_edge, _) => armed_edge,
                        },
                        armed.max(finish),
                    ),
                    None => (edge_us, finish),
                };
                // The clock gives the pictures time to reach the window end kept, which may be an earlier end's.
                let finish = match (until, self.last_wall) {
                    (Some(until), Some(last)) if until > last => finish.max(
                        now + Duration::from_micros(u64::try_from(until - last).unwrap_or(0))
                            + END_SLACK,
                    ),
                    _ => finish,
                };
                self.until_wall = until;
                self.finish = Some(finish);
                self.tick()?;
            }
        }
        Ok(())
    }
    pub fn event(&mut self, event: Event) -> Result<()> {
        self.tick()?;
        match event {
            Event::Boundary | Event::Discontinuity => {
                if matches!(event, Event::Boundary) {
                    self.bus.reset();
                } else {
                    self.bus.discontinuity();
                }
                self.waiting_key = true;
                if let Some(writer) = &self.writer {
                    writer.discontinuity()?;
                }
            }
            Event::Picture(u) => {
                self.observations.picture(&u);
                self.last_wall = Some(u.wall_us);
                if let Some((reach, at)) = self.shrink
                    && u.wall_us >= at
                {
                    self.shrink = None;
                    self.bus.set_pre_us(reach);
                }
                self.bus.publish(u.clone());
                if self.active && self.until_wall.is_some_and(|until| u.wall_us > until) {
                    self.active = false;
                    self.finish = None;
                    self.until_wall = None;
                }
                // Recording carried over from the mode before an in-place change stops at this key, the next segment
                // boundary: off seals the segment; incident mode leaves it open for a `Start` to continue.
                if self.carry && u.key {
                    self.carry = false;
                    self.active = false;
                    if self.mode == Mode::Off {
                        self.seal()?;
                    }
                }
                if self.mode == Mode::Continuous || self.active {
                    self.write(u)?;
                } else if !self.waiting_key && !self.bus.can_continue(self.last_saved) {
                    if let Some(writer) = &self.writer {
                        writer.discontinuity()?;
                    }
                    self.waiting_key = true;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use sw_media::{Codec, Parameters, StreamKey, StreamKind};

    #[test]
    fn truncated_incident_prefix_and_overlapping_triggers_preserve_each_picture_once() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Main).unwrap();
        let mut recorder = Recording::new(
            archive.writer(&key, true).unwrap(),
            Policy {
                mode: Some(Mode::IncidentsOnly),
                pre_seconds: Some(60),
                post_seconds: Some(0),
                ..Default::default()
            },
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // Each picture carries 132 KiB so 518 pictures (~66.8 MiB) exceed the 56 MiB ring bound and truncate the group.
        let big = axum::body::Bytes::from(vec![0u8; 132 * 1024]);
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: matches!(seq, 1 | 521),
                sequence: seq,
                camera_tick: seq as i64 * 4500,
                nominal_ticks: 4500,
                wall_us: 1_000_000 + seq as i64 * 50_000,
                arrival_us: 1_000_000 + seq as i64 * 50_000,
                parameters: config.clone(),
                data: if seq <= 518 {
                    big.clone()
                } else {
                    seq.to_be_bytes().to_vec().into()
                },
            })
        };
        for seq in 1..=518 {
            recorder.event(picture(seq)).unwrap();
        }
        assert!(recorder.bus().since(0).truncated);
        recorder.trigger(Trigger::Start).unwrap();
        for seq in 519..=525 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.trigger(Trigger::End).unwrap();
        for seq in 526..=529 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.trigger(Trigger::Start).unwrap();
        recorder.trigger(Trigger::Start).unwrap();
        recorder.event(picture(530)).unwrap();
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (521..=530).collect::<Vec<_>>());
    }

    /// An analysis cue records the window it stands for, as the incident advertises it, not the moment it came: from
    /// the last key at or before the window start, which the ring still holds although the cue came seconds later,
    /// up to the last picture at or before the window end, whatever the post-roll.
    #[test]
    fn analysis_cues_record_their_window() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Main).unwrap();
        let mut recorder = Recording::new(
            archive.writer(&key, true).unwrap(),
            Policy {
                mode: Some(Mode::IncidentsOnly),
                pre_seconds: Some(5),
                post_seconds: Some(10),
                ..Default::default()
            },
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // 20 pictures a second, a key every second (sequences 1, 21, 41, ...).
        let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: seq % 20 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 4500,
                nominal_ticks: 4500,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        };
        for seq in 1..=200 {
            recorder.event(picture(seq)).unwrap();
        }
        // The cue comes at 11 s for a window from 3.05 s (the key at sequence 41), 8 s back: more than the pre-roll.
        recorder.cue(Trigger::Start, Some(wall(41))).unwrap();
        for seq in 201..=220 {
            recorder.event(picture(seq)).unwrap();
        }
        // The end comes at 12 s for a window to 13.5 s (sequence 250): the pictures up to it, then nothing, although
        // the post-roll is 10 s.
        recorder.cue(Trigger::End, Some(wall(250))).unwrap();
        for seq in 221..=400 {
            recorder.event(picture(seq)).unwrap();
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (41..=250).collect::<Vec<_>>());
    }

    /// The shortest motion window (2 s of motion, closed by the 3 s quiet gap) whose `Start` comes
    /// only with its `End`, 3 s after the `End` was decided. The start writes the whole window from the ring, from
    /// the key at the window start (the pre-roll before the motion), and the recording runs to the window end.
    #[test]
    fn item3_a_start_delivered_with_its_end_writes_the_whole_window() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Main).unwrap();
        let mut recorder = Recording::new(
            archive.writer(&key, true).unwrap(),
            Policy {
                mode: Some(Mode::IncidentsOnly),
                pre_seconds: Some(5),
                post_seconds: Some(10),
                ..Default::default()
            },
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // 20 pictures a second, a key every second (sequences 1, 21, 41, ...).
        let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: seq % 20 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 4500,
                nominal_ticks: 4500,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        };
        // Motion from sequence 301 (16.05 s) to 341 (18.05 s): the window runs from 201 (the pre-roll back, a key) to
        // 541 (the post-roll on). The `End` is decided at 401 (the quiet gap), and both cues come at 461.
        for seq in 1..=461 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.cue(Trigger::Start, Some(wall(201))).unwrap();
        recorder.cue(Trigger::End, Some(wall(541))).unwrap();
        for seq in 462..=700 {
            recorder.event(picture(seq)).unwrap();
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (201..=541).collect::<Vec<_>>());
    }

    /// A sub stream in incident mode, with its own key interval (4 s at 10 pictures a second) and its own rolls
    /// (1 s pre-roll, no post-roll). A cue with a window edge starts at the sub stream's own last key at or before the
    /// edge, held although it is more than the pre-roll back; a cue without one keeps the stream's own pre-roll (back
    /// to its key) and post-roll.
    #[test]
    fn j27_a_sub_stream_starts_at_its_own_key_and_keeps_its_own_rolls() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Sub).unwrap();
        let mut recorder = Recording::new(
            archive.writer(&key, true).unwrap(),
            Policy {
                mode: Some(Mode::IncidentsOnly),
                pre_seconds: Some(1),
                post_seconds: Some(0),
                ..Default::default()
            },
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // 10 pictures a second, a key every 4 s (sequences 1, 41, 81, ... at 0.1 s, 4.1 s, 8.1 s, ...).
        let wall = |seq: u64| seq as i64 * 100_000;
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: seq % 40 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 9000,
                nominal_ticks: 9000,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        };
        for seq in 1..=120 {
            recorder.event(picture(seq)).unwrap();
        }
        // At 12 s, a window from 7.9 s: the sub stream's key before it is at 4.1 s.
        recorder.cue(Trigger::Start, Some(wall(79))).unwrap();
        for seq in 121..=140 {
            recorder.event(picture(seq)).unwrap();
        }
        // No edge: the stream's own post-roll, none.
        recorder.cue(Trigger::End, None).unwrap();
        for seq in 141..=300 {
            recorder.event(picture(seq)).unwrap();
        }
        // No edge at 30 s: the stream's own pre-roll, 1 s, back to its key at 28.1 s.
        recorder.cue(Trigger::Start, None).unwrap();
        for seq in 301..=310 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.cue(Trigger::End, None).unwrap();
        for seq in 311..=400 {
            recorder.event(picture(seq)).unwrap();
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (41..=140).chain(281..=310).collect::<Vec<_>>());
    }

    /// A sub stream in incident mode whose own pre-roll (1 s) is shorter than the incidents' (the main stream's,
    /// 15 s) keeps its pictures back to the incidents' window start: a cue at 30 s for a window from 16 s records from
    /// the sub stream's key at 12.1 s, 17.9 s back, where its own pre-roll would have kept only 11 s.
    #[test]
    fn j27_a_sub_streams_ring_reaches_back_by_the_incidents_pre_roll() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Sub).unwrap();
        let mut recorder = Recording::configured(
            Some(archive.writer(&key, true).unwrap()),
            Mode::IncidentsOnly,
            1_000_000,
            0,
            15_000_000,
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // 10 pictures a second, a key every 4 s (sequences 1, 41, 81, 121, 161, ... at 0.1 s, 4.1 s, ...).
        let wall = |seq: u64| seq as i64 * 100_000;
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: seq % 40 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 9000,
                nominal_ticks: 9000,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        };
        for seq in 1..=300 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.cue(Trigger::Start, Some(wall(160))).unwrap();
        for seq in 301..=310 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.cue(Trigger::End, None).unwrap();
        for seq in 311..=400 {
            recorder.event(picture(seq)).unwrap();
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (121..=310).collect::<Vec<_>>());
    }

    /// A sub stream whose `Start` and `End` (with a window end still ahead) both come before its
    /// first picture keeps the end armed: the pictures that then arrive are written from the first key up to the
    /// window end, and the first past it stops the recording.
    #[test]
    fn item5_an_end_before_the_first_picture_keeps_its_future_edge() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Sub).unwrap();
        let mut recorder = Recording::new(
            archive.writer(&key, true).unwrap(),
            Policy {
                mode: Some(Mode::IncidentsOnly),
                pre_seconds: Some(2),
                post_seconds: Some(10),
                ..Default::default()
            },
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // 10 pictures a second, a key every second (sequences 1, 11, 21, ...).
        let wall = |seq: u64| seq as i64 * 100_000;
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: seq % 10 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 9000,
                nominal_ticks: 9000,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        };
        // The window from 0.5 s to 3.5 s, both cues before any picture.
        recorder.cue(Trigger::Start, Some(wall(5))).unwrap();
        recorder.cue(Trigger::End, Some(wall(35))).unwrap();
        for seq in 1..=80 {
            recorder.event(picture(seq)).unwrap();
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (1..=35).collect::<Vec<_>>());
    }

    /// An `End` while an end is already armed never brings it earlier. An edged `End` (window end
    /// 3.5 s, ahead), then an `End` with no edge and no post-roll (as `retire`'s fallback sends): the pictures up to
    /// the window end are still written, and the first past it stops the recording.
    #[test]
    fn item3_an_end_never_brings_an_armed_end_earlier() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("incident", StreamKind::Sub).unwrap();
        let mut recorder = Recording::new(
            archive.writer(&key, true).unwrap(),
            Policy {
                mode: Some(Mode::IncidentsOnly),
                pre_seconds: Some(1),
                post_seconds: Some(0),
                ..Default::default()
            },
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // 10 pictures a second, a key every second (sequences 1, 11, 21, ...).
        let wall = |seq: u64| seq as i64 * 100_000;
        let picture = |seq: u64| {
            Event::Picture(AccessUnit {
                key: seq % 10 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 9000,
                nominal_ticks: 9000,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        };
        for seq in 1..=20 {
            recorder.event(picture(seq)).unwrap();
        }
        recorder.cue(Trigger::Start, Some(wall(11))).unwrap();
        recorder.cue(Trigger::End, Some(wall(35))).unwrap();
        recorder.cue(Trigger::End, None).unwrap();
        for seq in 21..=80 {
            recorder.event(picture(seq)).unwrap();
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let rows = db
            .prepare("SELECT seq FROM frames ORDER BY wall,off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (11..=35).collect::<Vec<_>>());
    }

    /// A store and one stream's writer, with pictures 10 a second and a key every second (sequences 1, 11, 21, ...).
    struct Rig {
        _dir: tempfile::TempDir,
        archive: sw_store::Archive,
        index: std::path::PathBuf,
        key: StreamKey,
        config: Arc<Parameters>,
    }
    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let index = dir.path().join("index.db");
            let archive = sw_store::Archive::open(sw_store::Config {
                root: dir.path().into(),
                volume: Some(sw_store::initialize(dir.path()).unwrap()),
                index: index.clone(),
                segment_seconds: 60,
                quota_bytes: None,
                retention: Default::default(),
                removing: Default::default(),
            })
            .unwrap();
            let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
            let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
            let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
            Self {
                _dir: dir,
                archive,
                index,
                key: StreamKey::new("edits", StreamKind::Main).unwrap(),
                config: Arc::new(Parameters {
                    codec: Codec::H264,
                    width: 640,
                    height: 360,
                    sample_entry: init[at..at + size].to_vec().into(),
                }),
            }
        }
        fn writer(&mut self, incident: bool) -> Writer {
            self.archive.writer(&self.key, incident).unwrap()
        }
        fn wall(seq: u64) -> i64 {
            seq as i64 * 100_000
        }
        fn picture(&self, seq: u64) -> Event {
            Event::Picture(AccessUnit {
                key: seq % 10 == 1,
                sequence: seq,
                camera_tick: seq as i64 * 9000,
                nominal_ticks: 9000,
                wall_us: Self::wall(seq),
                arrival_us: Self::wall(seq),
                parameters: self.config.clone(),
                data: seq.to_be_bytes().to_vec().into(),
            })
        }
        fn feed(&self, recording: &mut Recording, seqs: std::ops::RangeInclusive<u64>) {
            for seq in seqs {
                recording.event(self.picture(seq)).unwrap();
            }
        }
        fn db(&self) -> rusqlite::Connection {
            rusqlite::Connection::open(&self.index).unwrap()
        }
        /// Every segment, oldest first: whether it is incident footage, its first and last picture, whether it is
        /// sealed (clean), and whether its name marks a gap before it.
        fn segments(&self) -> Vec<(bool, i64, i64, bool, bool)> {
            self.db()
                .prepare(
                    "SELECT s.incident, MIN(f.seq), MAX(f.seq), s.clean, s.path LIKE '%~r%'
                     FROM segments s JOIN frames f ON f.segment=s.id GROUP BY s.id ORDER BY s.wall",
                )
                .unwrap()
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        }
        /// The pictures written, in order.
        fn rows(&self) -> Vec<i64> {
            self.db()
                .prepare("SELECT seq FROM frames ORDER BY wall,off")
                .unwrap()
                .query_map([], |r| r.get::<_, i64>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        }
        /// Waits until the store has sealed every segment holding a picture up to `seq` (marked clean) and committed it
        /// to the index with that picture, which it does about every 10 s.
        fn sealed_through(&self, seq: i64) {
            let deadline = Instant::now() + Duration::from_secs(25);
            loop {
                let open: i64 = self
                    .db()
                    .query_row(
                        "SELECT COUNT(*) FROM segments s WHERE NOT s.clean
                         AND EXISTS (SELECT 1 FROM frames f WHERE f.segment=s.id AND f.seq<=?)",
                        [seq],
                        |r| r.get(0),
                    )
                    .unwrap_or(1);
                let indexed: i64 = self
                    .db()
                    .query_row("SELECT COUNT(*) FROM frames WHERE seq=?", [seq], |r| {
                        r.get(0)
                    })
                    .unwrap_or(0);
                if open == 0 && indexed == 1 {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "the segment up to {seq} was not sealed"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    const SEC: i64 = 1_000_000;

    /// A recording edit in place, to incidents with no incident open: the continuous recording goes on to the next key
    /// and stops there, with the segment left open; a later `Start` whose window reaches back before that key continues
    /// it from the ring with no gap, the incident's footage starting a segment of its class at the key.
    #[test]
    fn j28_to_incidents_stops_at_the_next_key_and_a_later_start_continues_with_no_gap() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(false)),
            Mode::Continuous,
            2 * SEC,
            0,
            2 * SEC,
        );
        assert_eq!(r.bus().pre_us(), 0);
        rig.feed(&mut r, 1..=37);
        r.reconfigure(Mode::IncidentsOnly, 2 * SEC, 0, 2 * SEC)
            .unwrap();
        assert_eq!(
            r.bus().pre_us(),
            2 * SEC + CUE_LATE_US,
            "the ring grows in place"
        );
        rig.feed(&mut r, 38..=55);
        // The window from 4.3 s: the last key at or before it, 41, which the ring holds since the change.
        r.cue(Trigger::Start, Some(Rig::wall(43))).unwrap();
        rig.feed(&mut r, 56..=60);
        r.cue(Trigger::End, Some(Rig::wall(60))).unwrap();
        rig.feed(&mut r, 61..=90);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (1..=60).collect::<Vec<_>>());
        assert_eq!(
            rig.segments(),
            [(false, 1, 40, true, false), (true, 41, 60, true, false)],
            "continuous up to the key, the incident's from it, no gap marked"
        );
    }

    /// A recording edit in place, to incidents with an incident open (its cue task attaching): the `Start` before the
    /// next key takes the recording over, which goes on unbroken to the incident's end, the incident's footage from the
    /// key on.
    #[test]
    fn j28_to_incidents_an_open_incident_keeps_recording_to_its_end() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(false)),
            Mode::Continuous,
            2 * SEC,
            0,
            2 * SEC,
        );
        rig.feed(&mut r, 1..=37);
        r.reconfigure(Mode::IncidentsOnly, 2 * SEC, 0, 2 * SEC)
            .unwrap();
        rig.feed(&mut r, 38..=39);
        r.cue(Trigger::Start, Some(Rig::wall(20))).unwrap();
        rig.feed(&mut r, 40..=70);
        r.cue(Trigger::End, Some(Rig::wall(75))).unwrap();
        rig.feed(&mut r, 71..=100);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (1..=75).collect::<Vec<_>>());
        assert_eq!(
            rig.segments(),
            [(false, 1, 40, true, false), (true, 41, 75, true, false)]
        );
    }

    /// The sound of a picture's moment.
    fn sound_of(seq: u64) -> SoundUnit {
        SoundUnit {
            data: vec![seq as u8; 800].into(),
            format: Arc::new(sw_media::SoundFormat {
                codec: sw_media::SoundCodec::Ulaw,
                rate: 8000,
                channels: 1,
                config: Default::default(),
            }),
            wall_us: Rig::wall(seq),
            duration_us: 100_000,
            sequence: seq,
        }
    }
    /// Feeds pictures with the sound of their moment, which comes half a second behind them.
    fn feed_with_sound(rig: &Rig, r: &mut Recording, seqs: std::ops::RangeInclusive<u64>) {
        for seq in seqs {
            r.event(rig.picture(seq)).unwrap();
            if let Some(heard) = seq.checked_sub(5) {
                r.sound(sound_of(heard));
            }
        }
    }
    /// Which pictures' moments have sound.
    fn heard(rig: &Rig) -> Vec<u64> {
        let range = rig.archive.reader().bind(&rig.key, 0, i64::MAX).unwrap();
        let mut sounds = range.sounds(0, i64::MAX).unwrap();
        std::iter::from_fn(|| sounds.next_piece().unwrap())
            .map(|piece| piece.wall_us as u64 / 100_000)
            .collect()
    }

    /// Sound is recorded where pictures are: from the key before an event's start, to its end, and nowhere between two.
    #[test]
    fn an_event_is_recorded_with_the_sound_of_the_seconds_before_it() {
        let mut rig = Rig::new();
        let writer = Some(rig.writer(true));
        let mut r = Recording::configured(writer, Mode::IncidentsOnly, 2 * SEC, 0, 2 * SEC);
        r.keep_sound(true);
        feed_with_sound(&rig, &mut r, 1..=200);
        r.cue(Trigger::Start, Some(Rig::wall(175))).unwrap();
        feed_with_sound(&rig, &mut r, 201..=230);
        r.cue(Trigger::End, Some(Rig::wall(240))).unwrap();
        feed_with_sound(&rig, &mut r, 231..=600);
        r.cue(Trigger::Start, Some(Rig::wall(595))).unwrap();
        feed_with_sound(&rig, &mut r, 601..=620);
        r.cue(Trigger::End, Some(Rig::wall(615))).unwrap();
        rig.archive.shutdown().unwrap();
        assert_eq!(
            heard(&rig),
            (171..=240).chain(591..=615).collect::<Vec<_>>()
        );
        // The second end was asked for when its last pictures were written, before their sound came.
        assert_eq!(rig.rows(), (171..=240).chain(591..=620).collect::<Vec<_>>());
    }

    /// From recorded to live: what has pictures by then stays, and nothing of what waited is written.
    #[test]
    fn sound_that_is_not_recorded_any_more_leaves_what_was_and_adds_nothing() {
        let mut rig = Rig::new();
        let writer = Some(rig.writer(true));
        let mut r = Recording::configured(writer, Mode::IncidentsOnly, 2 * SEC, 0, 2 * SEC);
        r.keep_sound(true);
        r.cue(Trigger::Start, None).unwrap();
        feed_with_sound(&rig, &mut r, 1..=50);
        r.cue(Trigger::End, Some(Rig::wall(50))).unwrap();
        feed_with_sound(&rig, &mut r, 51..=90);
        r.keep_sound(false);
        // One that was on its way when it was turned off.
        r.sound(sound_of(88));
        r.cue(Trigger::Start, Some(Rig::wall(60))).unwrap();
        rig.feed(&mut r, 91..=120);
        rig.archive.shutdown().unwrap();
        assert_eq!(heard(&rig), (1..=50).collect::<Vec<_>>());
        assert!(rig.rows().len() > 100);
    }

    /// A recording edit in place, to continuous with nothing recording: the recording starts from the last key at or
    /// before now, which the ring holds, and goes on, as continuous footage.
    #[test]
    fn j28_to_continuous_starts_from_the_last_key_at_or_before_now() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            2 * SEC,
            0,
            2 * SEC,
        );
        rig.feed(&mut r, 1..=57);
        r.reconfigure(Mode::Continuous, 2 * SEC, 0, 2 * SEC)
            .unwrap();
        assert_eq!(r.bus().pre_us(), 0, "a continuous stream keeps no pre-roll");
        rig.feed(&mut r, 58..=80);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (51..=80).collect::<Vec<_>>());
        assert_eq!(rig.segments(), [(false, 51, 80, true, false)]);
    }

    /// A recording edit in place, to continuous while an incident records with its end armed: the recording never
    /// stops, with no gap; the continuous footage starts its own segment at the next key.
    #[test]
    fn j28_to_continuous_during_an_incident_goes_on_with_no_gap() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            2 * SEC,
            0,
            2 * SEC,
        );
        rig.feed(&mut r, 1..=20);
        r.cue(Trigger::Start, Some(Rig::wall(11))).unwrap();
        rig.feed(&mut r, 21..=30);
        r.cue(Trigger::End, Some(Rig::wall(40))).unwrap();
        rig.feed(&mut r, 31..=35);
        r.reconfigure(Mode::Continuous, 2 * SEC, 0, 2 * SEC)
            .unwrap();
        rig.feed(&mut r, 36..=70);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=70).collect::<Vec<_>>());
        assert_eq!(
            rig.segments(),
            [(true, 11, 40, true, false), (false, 41, 70, true, false)]
        );
    }

    /// A recording edit in place, to off from continuous: the recording goes on to the next key and stops there, and
    /// the segment is sealed and indexed at once, not at shutdown; nothing is written after.
    #[test]
    fn j28_to_off_stops_at_the_next_key_and_seals_the_segment() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(false)),
            Mode::Continuous,
            2 * SEC,
            0,
            2 * SEC,
        );
        rig.feed(&mut r, 1..=37);
        r.reconfigure(Mode::Off, 2 * SEC, 0, 2 * SEC).unwrap();
        rig.feed(&mut r, 38..=60);
        rig.sealed_through(40);
        rig.feed(&mut r, 61..=80);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (1..=40).collect::<Vec<_>>());
        assert_eq!(rig.segments(), [(false, 1, 40, true, false)]);
    }

    /// A recording edit in place, to off while an incident records: off stops it at the next key too, sealed; to off
    /// with nothing recording, the segment an incident's end left open is sealed at once.
    #[test]
    fn j28_to_off_stops_an_open_incident_and_seals_a_segment_left_open() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            2 * SEC,
            0,
            2 * SEC,
        );
        rig.feed(&mut r, 1..=20);
        r.cue(Trigger::Start, Some(Rig::wall(11))).unwrap();
        rig.feed(&mut r, 21..=35);
        r.reconfigure(Mode::Off, 2 * SEC, 0, 2 * SEC).unwrap();
        rig.feed(&mut r, 36..=50);
        rig.sealed_through(40);
        assert!(r.cue(Trigger::End, None).is_err(), "off takes no cues");
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=40).collect::<Vec<_>>());

        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            2 * SEC,
            0,
            2 * SEC,
        );
        rig.feed(&mut r, 1..=20);
        r.cue(Trigger::Start, Some(Rig::wall(11))).unwrap();
        r.cue(Trigger::End, Some(Rig::wall(25))).unwrap();
        // The incident ended at 25; its segment stays open while the ring could continue it.
        rig.feed(&mut r, 21..=30);
        r.reconfigure(Mode::Off, 2 * SEC, 0, 2 * SEC).unwrap();
        rig.sealed_through(25);
        rig.feed(&mut r, 31..=50);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=25).collect::<Vec<_>>());
    }

    /// A recording edit in place, from off on a lane built with no writer: given one, to continuous starts from the
    /// last key at or before now, as continuous footage.
    #[test]
    fn j28_from_off_with_a_new_writer_records_from_the_last_key() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(None, Mode::Off, 2 * SEC, 0, 2 * SEC);
        rig.feed(&mut r, 1..=34);
        r.set_writer(rig.writer(false));
        r.reconfigure(Mode::Continuous, 2 * SEC, 0, 2 * SEC)
            .unwrap();
        rig.feed(&mut r, 35..=50);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (31..=50).collect::<Vec<_>>());
        assert_eq!(rig.segments(), [(false, 31, 50, true, false)]);
    }

    /// The ring follows the pre-roll in place, the same bus: a longer reach keeps groups from now on, a shorter
    /// one waits while a cue of the old one could still come; the incidents' pre-roll (the main
    /// stream's) counts for a sub stream, and a continuous stream keeps no ring.
    #[test]
    fn j28_a_pre_roll_change_resizes_the_same_ring() {
        let rig = Rig::new();
        let mut r = Recording::configured(None, Mode::IncidentsOnly, 20 * SEC, 0, 20 * SEC);
        let bus = r.bus();
        rig.feed(&mut r, 1..=400);
        // 30 s back from 40 s: the group from 9.1 s, the last that starts at or before 10 s.
        assert_eq!(bus.since(0).frames[0].sequence, 91);
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        assert_eq!(bus.pre_us(), 20 * SEC + CUE_LATE_US, "held");
        assert_eq!(bus.since(0).frames[0].sequence, 91, "nothing trimmed yet");
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, 25 * SEC)
            .unwrap();
        assert_eq!(
            bus.pre_us(),
            25 * SEC + CUE_LATE_US,
            "the incidents' pre-roll, longer, at once"
        );
        assert_eq!(bus.since(0).frames[0].sequence, 91);
        rig.feed(&mut r, 401..=800);
        // 35 s back from 80 s: the group from 44.1 s.
        assert_eq!(bus.since(0).frames[0].sequence, 441);
        r.reconfigure(Mode::Continuous, SEC, 0, 25 * SEC).unwrap();
        assert_eq!(bus.pre_us(), 0);
    }

    /// A lowered pre-roll shrinks the ring only once the edit is older than the old reach. The
    /// incidents' pre-roll goes from 30 s to 1 s at 100 s; a cue analysis decided under the old one, for activity from
    /// 100 s, comes at 104 s with its window from 70 s, and its recording starts at the key before it (69.1 s), which
    /// the ring still holds. Once the edit is 40 s old (the old 30 s and the 10 s kept for a cue's delay), the ring
    /// keeps only the new 11 s.
    #[test]
    fn review140_item6_a_lowered_pre_roll_keeps_the_old_reach_for_old_cues() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            SEC,
            0,
            30 * SEC,
        );
        let bus = r.bus();
        rig.feed(&mut r, 1..=1000);
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        rig.feed(&mut r, 1001..=1040);
        r.cue(Trigger::Start, Some(70 * SEC)).unwrap();
        r.cue(Trigger::End, Some(Rig::wall(1040))).unwrap();
        rig.feed(&mut r, 1041..=1399);
        // Still 40 s back from 139.9 s: the group from 99.1 s.
        assert_eq!(bus.since(0).frames[0].sequence, 991, "held");
        rig.feed(&mut r, 1400..=1410);
        assert_eq!(bus.pre_us(), SEC + CUE_LATE_US);
        // 11 s back from 141 s: the group from 129.1 s.
        assert_eq!(bus.since(0).frames[0].sequence, 1291, "trimmed");
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (691..=1040).collect::<Vec<_>>());
    }

    /// The engine reapplying an unchanged plan every 5 s (another location unreadable) keeps the
    /// shrink's deadline. The incidents' pre-roll goes from 30 s to 1 s at 100 s; the same plan is applied again at
    /// 105 s, 110 s, ... 135 s, and the ring still shrinks to the new reach at 140 s.
    #[test]
    fn review143_finding5_reapplying_the_same_plan_keeps_the_shrink_deadline() {
        let rig = Rig::new();
        let mut r = Recording::configured(None, Mode::IncidentsOnly, SEC, 0, 30 * SEC);
        let bus = r.bus();
        rig.feed(&mut r, 1..=1000);
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        for at in (1050..=1350).step_by(50) {
            rig.feed(&mut r, at - 49..=at);
            r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        }
        rig.feed(&mut r, 1351..=1399);
        assert_eq!(bus.since(0).frames[0].sequence, 991, "held to 140 s");
        rig.feed(&mut r, 1400..=1410);
        assert_eq!(bus.pre_us(), SEC + CUE_LATE_US);
        assert_eq!(bus.since(0).frames[0].sequence, 1291, "shrunk at 140 s");
    }

    /// A stream with no post-roll of its own enters incident mode before its first picture,
    /// while the camera's cue window has ended with its end (6 s) still ahead. The handoff's `End` keeps the edge
    /// armed until the first pictures come (before, its clock was the stream's post-roll, none, and it expired at
    /// once), and the recording runs from the first key to the edge.
    #[test]
    fn review143_finding4_a_pending_end_before_the_first_picture_waits_for_the_pictures() {
        let mut rig = Rig::new();
        let (_tx, rx) = watch::channel(cue_state(false, 1, 2 * SEC, Some(6 * SEC)));
        let mut r = Recording::configured(None, Mode::Off, SEC, 0, SEC);
        r.attach_cues(&rx);
        r.set_writer(rig.writer(true));
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        rig.feed(&mut r, 1..=100);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (1..=60).collect::<Vec<_>>());
    }

    /// Analysis picked a lane for a new cue task from a snapshot taken while it was in incident
    /// mode, and the lane went to continuous before the task subscribed. It gets no task, so the open window's
    /// `Start` is never sent to be refused (before, the task took the new generation and its `Start` was refused,
    /// logged as a cue the recording did not follow), and the continuous recording goes on.
    #[test]
    fn review143_finding7_a_lane_out_of_incident_mode_gets_no_cue_task() {
        let mut rig = Rig::new();
        let (_tx, rx) = watch::channel(cue_state(true, 1, SEC, None));
        let mut r = Recording::configured(Some(rig.writer(true)), Mode::IncidentsOnly, SEC, 0, SEC);
        r.attach_cues(&rx);
        let r = Arc::new(std::sync::Mutex::new(r));
        rig.feed(&mut r.lock().unwrap(), 1..=20);
        r.lock()
            .unwrap()
            .reconfigure(Mode::Continuous, SEC, 0, SEC)
            .unwrap();
        let task = Task::made(&rx, &r);
        if let Some(mut task) = task {
            task.look(*rx.borrow());
        }
        rig.feed(&mut r.lock().unwrap(), 21..=40);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=40).collect::<Vec<_>>());
    }

    /// A cursor from a retired watch: the stream enters incident mode while its lane still has
    /// the old watch, which had counted 12 starts; analysis, replaced since, gives it the new watch (no start yet) and
    /// makes its cue task. The new watch's first window, which starts and ends before the task's first look, is
    /// recorded: the task counts the new watch's starts from when it subscribed, not from the old 12 (before, `1 >
    /// 12` was false and the window was dropped).
    #[test]
    fn review143_finding3_a_cue_task_on_a_new_watch_counts_its_starts_not_the_old_ones() {
        let mut rig = Rig::new();
        let (_old_tx, old) = watch::channel(cue_state(false, 12, SEC, Some(2 * SEC)));
        let mut r = Recording::configured(Some(rig.writer(false)), Mode::Continuous, SEC, 0, SEC);
        r.attach_cues(&old);
        let r = Arc::new(std::sync::Mutex::new(r));
        rig.feed(&mut r.lock().unwrap(), 1..=100);
        r.lock()
            .unwrap()
            .reconfigure(Mode::IncidentsOnly, SEC, 0, SEC)
            .unwrap();
        let (tx, new) = watch::channel(CueState::default());
        r.lock().unwrap().attach_cues(&new);
        let mut task = Task::new(&new, &r);
        rig.feed(&mut r.lock().unwrap(), 101..=150);
        tx.send(cue_state(false, 1, 13 * SEC, Some(145 * SEC / 10)))
            .unwrap();
        task.look(*new.borrow());
        rig.feed(&mut r.lock().unwrap(), 151..=200);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (1..=100).chain(121..=150).collect::<Vec<_>>());
    }

    /// An attachment that outlives its analysis: the camera's analysis stops while its watch
    /// still says a window is active (a camera thread stuck at the shutdown keeps it open), and analysis lets the
    /// lanes go of the watch, by the watch or (the camera not analysed now) of any. A later
    /// change from continuous to incidents acts on no window: the recording stops at the next key, instead of
    /// starting one no cue task would ever end.
    #[test]
    fn review143_finding3_a_stopped_analysis_leaves_no_window_for_a_later_mode_change() {
        for by_watch in [true, false] {
            let mut rig = Rig::new();
            let (_tx, rx) = watch::channel(cue_state(true, 1, SEC, None));
            let mut r =
                Recording::configured(Some(rig.writer(false)), Mode::Continuous, SEC, 0, SEC);
            r.attach_cues(&rx);
            let r = Arc::new(std::sync::Mutex::new(r));
            rig.feed(&mut r.lock().unwrap(), 1..=45);
            crate::analysis::cues::detach(by_watch.then_some(&rx), std::slice::from_ref(&r));
            r.lock()
                .unwrap()
                .reconfigure(Mode::IncidentsOnly, SEC, 0, SEC)
                .unwrap();
            rig.feed(&mut r.lock().unwrap(), 46..=100);
            rig.archive.shutdown().unwrap();
            assert_eq!(
                rig.rows(),
                (1..=50).collect::<Vec<_>>(),
                "by the watch: {by_watch}"
            );
        }
    }

    /// The cue state after `events`, as the analysis runtime keeps it (`update_cues` in `sw_analysis::runtime`).
    fn apply_cues(state: &mut CueState, events: &[sw_incident::IncidentEvent]) {
        use sw_incident::{IncidentEvent, RecordingCue};
        for event in events {
            match event {
                IncidentEvent::Cue(RecordingCue::Start { from_us, .. }) => {
                    state.active = true;
                    state.starts += 1;
                    state.from_us = Some(*from_us);
                    state.recent_from_us
                        [state.starts as usize % sw_analysis::runtime::CUE_STARTS_KEPT] =
                        Some(*from_us);
                }
                IncidentEvent::Cue(RecordingCue::End { until_us, .. }) => {
                    state.active = false;
                    state.until_us = Some(*until_us);
                }
                _ => {}
            }
        }
    }

    /// From the grouper to the index: incident A's activity ends at 50 s and the recording is
    /// told to stop at 60 s; the post-roll is lowered to none, A closes with `end_us = 60 s`, and B is active from
    /// 54 s to 55 s. The cue task sees A's end, B's start and B's end one by one, or only B's end after A's start;
    /// either way the recording covers A's range, from its key before 45 s to 60 s.
    #[test]
    fn review143_finding1_a_successor_never_cuts_short_an_earlier_incidents_range() {
        use sw_incident::{IncidentEvent, IncidentSettings, Incidents, Member};
        for one_look in [false, true] {
            let mut rig = Rig::new();
            let settings = IncidentSettings {
                pre_roll_us: 5 * SEC,
                post_roll_us: 10 * SEC,
                max_len_us: 1_800 * SEC,
                motion_gap_us: 3 * SEC,
                motion_min_us: 2 * SEC,
                motion_max_us: 600 * SEC,
                activity_hold_us: 2 * SEC,
                motion_records: false,
                record_classes: sw_incident::RecordClasses::ANY,
            };
            let mut inc = Incidents::new(settings);
            let mut ids = 0u128;
            let mut new_id = || {
                ids += 1;
                uuid::Uuid::from_u128(ids)
            };
            let member = |n: u128, at: i64, active: bool| Member {
                id: uuid::Uuid::from_u128(0x1000 + n),
                class: 1,
                last_us: at,
                active,
                zones: vec![],
                seen: vec![],
            };
            let (tx, rx) = watch::channel(CueState::default());
            let mut r = Recording::configured(
                Some(rig.writer(true)),
                Mode::IncidentsOnly,
                5 * SEC,
                0,
                5 * SEC,
            );
            r.attach_cues(&rx);
            let r = Arc::new(std::sync::Mutex::new(r));
            let mut task = Task::new(&rx, &r);
            let mut closed = vec![];
            let mut step = |events: Vec<IncidentEvent>, look: bool, task: &mut Task| {
                closed.extend(events.iter().filter_map(|e| match e {
                    IncidentEvent::Closed(s) => Some((s.start_us, s.end_us.unwrap())),
                    _ => None,
                }));
                tx.send_modify(|state| apply_cues(state, &events));
                if look {
                    task.look(*rx.borrow());
                }
            };
            rig.feed(&mut r.lock().unwrap(), 1..=500);
            step(
                inc.observe(50 * SEC, &[member(1, 50 * SEC, true)], &mut new_id),
                true,
                &mut task,
            );
            rig.feed(&mut r.lock().unwrap(), 501..=510);
            step(
                inc.observe(51 * SEC, &[], &mut new_id),
                !one_look,
                &mut task,
            );
            inc.set_settings(IncidentSettings {
                post_roll_us: 0,
                ..settings
            });
            rig.feed(&mut r.lock().unwrap(), 511..=530);
            step(inc.tick(53 * SEC), !one_look, &mut task);
            for sec in 54..=55 {
                rig.feed(
                    &mut r.lock().unwrap(),
                    (sec as u64 - 1) * 10 + 1..=sec as u64 * 10,
                );
                step(
                    inc.observe(sec * SEC, &[member(2, sec * SEC, true)], &mut new_id),
                    !one_look,
                    &mut task,
                );
            }
            rig.feed(&mut r.lock().unwrap(), 551..=560);
            step(inc.observe(56 * SEC, &[], &mut new_id), true, &mut task);
            rig.feed(&mut r.lock().unwrap(), 561..=700);
            step(inc.tick(70 * SEC), true, &mut task);
            rig.archive.shutdown().unwrap();
            let a = closed[0];
            assert_eq!(a, (45 * SEC, 60 * SEC), "A's range");
            let rows = rig.rows();
            assert!(
                Rig::wall(rows[0] as u64) <= a.0 && Rig::wall(*rows.last().unwrap() as u64) >= a.1,
                "one look: {one_look}: rows {}..={} do not cover A's range",
                rows[0],
                rows.last().unwrap()
            );
        }
    }

    /// The overlap limit: an object incident of a class the camera
    /// doesn't record opens at 10 s (from 5 s with its pre-roll); plain motion from 11 s starts a recording from 6 s;
    /// a Cat label at 14 s makes the incident one the camera records. The recording that runs isn't moved back: the
    /// footage starts where it started, and stays one continuous recording, which ends by the usual post-roll.
    #[test]
    fn j22_a_late_match_while_motion_records_keeps_the_running_recordings_start() {
        use sw_incident::{
            IncidentEvent, IncidentSettings, Incidents, Member, RecordClasses, RecordingCue,
        };
        let mut rig = Rig::new();
        let settings = IncidentSettings {
            pre_roll_us: 5 * SEC,
            post_roll_us: 5 * SEC,
            max_len_us: 1_800 * SEC,
            motion_gap_us: 3 * SEC,
            motion_min_us: SEC,
            motion_max_us: 600 * SEC,
            activity_hold_us: 2 * SEC,
            motion_records: true,
            record_classes: RecordClasses::only(&[302]).unwrap(),
        };
        let mut inc = Incidents::new(settings);
        let mut ids = 0u128;
        let mut new_id = || {
            ids += 1;
            uuid::Uuid::from_u128(ids)
        };
        let animal = |at: i64, seen: Vec<u16>| Member {
            id: uuid::Uuid::from_u128(0x1000),
            class: 3,
            last_us: at,
            active: true,
            zones: vec![],
            seen,
        };
        let mut grid = sw_geom::CellMask::empty(20, 12);
        grid.set(4, 4, true);
        let (tx, rx) = watch::channel(CueState::default());
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            5 * SEC,
            0,
            5 * SEC,
        );
        r.attach_cues(&rx);
        let r = Arc::new(std::sync::Mutex::new(r));
        let mut task = Task::new(&rx, &r);
        let mut cues = vec![];
        let mut step = |events: Vec<IncidentEvent>, task: &mut Task| {
            cues.extend(events.iter().filter_map(|e| match e {
                IncidentEvent::Cue(cue) => Some(*cue),
                _ => None,
            }));
            tx.send_modify(|state| apply_cues(state, &events));
            task.look(*rx.borrow());
        };
        rig.feed(&mut r.lock().unwrap(), 1..=100);
        step(
            inc.observe(10 * SEC, &[animal(10 * SEC, vec![])], &mut new_id),
            &mut task,
        );
        // Every 100 ms from 10.1 s to 18 s: plain motion from 11 s to 15 s, the animal until 18 s, labelled Cat from
        // 14 s. Motion alone would end the recording at 20 s; the incident, recorded once it is a Cat's, at 23 s.
        for seq in 101..=180_u64 {
            let at = Rig::wall(seq);
            rig.feed(&mut r.lock().unwrap(), seq..=seq);
            if (110..=150).contains(&seq) {
                step(inc.picture(at, 1.0, true, &grid, &mut new_id), &mut task);
            }
            if seq % 10 == 0 {
                let seen = if seq >= 140 { vec![302] } else { vec![] };
                step(inc.observe(at, &[animal(at, seen)], &mut new_id), &mut task);
            }
        }
        for sec in 19..=30_i64 {
            rig.feed(
                &mut r.lock().unwrap(),
                (sec as u64 - 1) * 10 + 1..=sec as u64 * 10,
            );
            step(inc.observe(sec * SEC, &[], &mut new_id), &mut task);
            step(inc.tick(sec * SEC), &mut task);
        }
        rig.archive.shutdown().unwrap();
        let starts: Vec<_> = cues
            .iter()
            .filter(|c| matches!(c, RecordingCue::Start { .. }))
            .collect();
        let ends: Vec<_> = cues
            .iter()
            .filter(|c| matches!(c, RecordingCue::End { .. }))
            .collect();
        assert_eq!(
            starts,
            vec![&RecordingCue::Start {
                at_us: 12 * SEC,
                from_us: 6 * SEC
            }],
            "{cues:?}"
        );
        assert_eq!(ends.len(), 1, "one recording: {cues:?}");
        let RecordingCue::End { until_us, .. } = *ends[0] else {
            unreachable!()
        };
        assert_eq!(
            until_us,
            23 * SEC,
            "the incident's end, with the post-roll: the late match counts"
        );
        let rows = rig.rows();
        assert!(
            rows.windows(2).all(|w| w[1] == w[0] + 1),
            "continuous: {rows:?}"
        );
        assert_eq!(
            rows[0], 51,
            "from the key before the running recording's start at 6 s, not 5 s: {rows:?}"
        );
        assert!(
            Rig::wall(*rows.last().unwrap() as u64) >= until_us,
            "through the post-roll: {rows:?}"
        );
    }

    /// On the recording alone: an end armed at 6 s, then a `Start` and an `End` at 4.5 s (an
    /// incident whose post-roll became none) once the pictures passed it. The recording still runs to 6 s.
    #[test]
    fn review143_finding1_a_start_keeps_an_armed_end_as_a_floor() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(Some(rig.writer(true)), Mode::IncidentsOnly, SEC, 0, SEC);
        rig.feed(&mut r, 1..=30);
        r.cue(Trigger::Start, Some(2 * SEC)).unwrap();
        rig.feed(&mut r, 31..=40);
        r.cue(Trigger::End, Some(6 * SEC)).unwrap();
        rig.feed(&mut r, 41..=42);
        r.cue(Trigger::Start, Some(4 * SEC)).unwrap();
        rig.feed(&mut r, 43..=47);
        r.cue(Trigger::End, Some(45 * SEC / 10)).unwrap();
        rig.feed(&mut r, 48..=90);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=60).collect::<Vec<_>>());
    }

    /// A post-roll change applies to the next end armed after it. An end armed with a 10 s post-roll keeps its
    /// time when the post-roll becomes none, and an `Extend` never brings it earlier; an end armed after the change
    /// takes none, and stops the recording at once. (An end armed before a later incident's `Start` stays as that
    /// incident's floor, so the second part has a recording of its own.)
    #[test]
    fn j28_a_post_roll_change_applies_to_the_next_end_armed() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            SEC,
            10 * SEC as u64,
            SEC,
        );
        rig.feed(&mut r, 1..=20);
        r.trigger(Trigger::Start).unwrap();
        r.trigger(Trigger::End).unwrap();
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        r.trigger(Trigger::Extend).unwrap();
        rig.feed(&mut r, 21..=40);
        rig.archive.shutdown().unwrap();
        // The `Start` wrote from its pre-roll back (the key at 0.1 s), and the armed end held through 40.
        assert_eq!(rig.rows(), (1..=40).collect::<Vec<_>>());

        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            SEC,
            10 * SEC as u64,
            SEC,
        );
        rig.feed(&mut r, 1..=20);
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        r.cue(Trigger::Start, Some(Rig::wall(20))).unwrap();
        r.cue(Trigger::End, None).unwrap();
        rig.feed(&mut r, 21..=40);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=20).collect::<Vec<_>>());
    }

    /// An `Extend` that does not move the armed deadline (a post-roll lowered since) keeps the
    /// picture edge of the `End` that armed it: the recording stops at the edge, not on the clock after it.
    #[test]
    fn review140_item7_an_extend_that_does_not_move_the_deadline_keeps_the_picture_edge() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(true)),
            Mode::IncidentsOnly,
            SEC,
            10 * SEC as u64,
            SEC,
        );
        rig.feed(&mut r, 1..=20);
        r.cue(Trigger::Start, Some(Rig::wall(11))).unwrap();
        // The window ends at 3 s, 1 s ahead of the newest picture: the deadline is about 2 s away.
        r.cue(Trigger::End, Some(Rig::wall(30))).unwrap();
        r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
        r.trigger(Trigger::Extend).unwrap();
        rig.feed(&mut r, 21..=60);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (11..=30).collect::<Vec<_>>());
    }

    /// A cue state after `starts` windows, the newest from `from_us`, ended at `until_us` unless `active`.
    fn cue_state(active: bool, starts: u64, from_us: i64, until_us: Option<i64>) -> CueState {
        let mut state = CueState {
            active,
            starts,
            from_us: Some(from_us),
            until_us,
            ..CueState::default()
        };
        state.recent_from_us[starts as usize % sw_analysis::runtime::CUE_STARTS_KEPT] =
            Some(from_us);
        state
    }

    /// What analysis does for a stream on each pass, as `update_cues`: keeps the cue task while it is current, or
    /// makes a new one for the recording's generation, then lets it look at the cue state.
    struct Task {
        follow: crate::analysis::cues::Follow,
        target: crate::analysis::cues::Target,
    }
    impl Task {
        fn made(
            rx: &watch::Receiver<CueState>,
            recording: &Arc<std::sync::Mutex<Recording>>,
        ) -> Option<Self> {
            let (_, start, target) = crate::analysis::cues::subscribe_to(rx.clone(), recording)?;
            Some(Self {
                follow: crate::analysis::cues::Follow::from_start(start),
                target,
            })
        }
        fn new(
            rx: &watch::Receiver<CueState>,
            recording: &Arc<std::sync::Mutex<Recording>>,
        ) -> Self {
            Self::made(rx, recording).expect("the recording is in incident mode")
        }
        fn pass(
            self,
            rx: &watch::Receiver<CueState>,
            recording: &Arc<std::sync::Mutex<Recording>>,
        ) -> Self {
            if crate::analysis::cues::current(&self.target) {
                self
            } else {
                Self::new(rx, recording)
            }
        }
        fn look(&mut self, state: CueState) {
            use crate::analysis::cues::Triggered;
            for (action, edge_us) in self.follow.next(state) {
                self.target.trigger(action, edge_us).unwrap();
            }
        }
    }

    /// A skipped intermediate mode: incidents, then continuous, then incidents again, analysis
    /// seeing only the last. The incident open through both changes goes on with no gap, and the cue task made for
    /// the last mode ends it at its window end; the old task's `End` does nothing.
    #[test]
    fn review140_item2_a_skipped_intermediate_mode_keeps_the_open_incident_to_its_end() {
        let mut rig = Rig::new();
        let (tx, rx) = watch::channel(CueState::default());
        let mut r = Recording::configured(Some(rig.writer(true)), Mode::IncidentsOnly, SEC, 0, SEC);
        r.attach_cues(&rx);
        let r = Arc::new(std::sync::Mutex::new(r));
        let mut old = Task::new(&rx, &r);
        rig.feed(&mut r.lock().unwrap(), 1..=100);
        tx.send(cue_state(true, 1, 9 * SEC, None)).unwrap();
        old.look(*rx.borrow());
        rig.feed(&mut r.lock().unwrap(), 101..=120);
        r.lock()
            .unwrap()
            .reconfigure(Mode::Continuous, SEC, 0, SEC)
            .unwrap();
        rig.feed(&mut r.lock().unwrap(), 121..=125);
        r.lock()
            .unwrap()
            .reconfigure(Mode::IncidentsOnly, SEC, 0, SEC)
            .unwrap();
        let mut new = Task::new(&rx, &r).pass(&rx, &r);
        let old = old.pass(&rx, &r);
        rig.feed(&mut r.lock().unwrap(), 126..=170);
        tx.send(cue_state(false, 1, 9 * SEC, Some(18 * SEC)))
            .unwrap();
        // The old task, kept or not, sees the end too: its `End` would stop the recording at once.
        let mut old = old;
        old.look(*rx.borrow());
        new.look(*rx.borrow());
        rig.feed(&mut r.lock().unwrap(), 171..=250);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (81..=180).collect::<Vec<_>>());
    }

    /// A `Start` held in dispatch across an abort: its task's `Start` waits for the recording's
    /// lock while the stream goes to continuous and back to incidents, the window having ended in between. The stale
    /// `Start` then does nothing (before, it took over the recording continuous left running, which nothing would
    /// end), the recording stops at the next key, and the next incident records from its window start to its window
    /// end, a stale `End` arriving in the middle cutting nothing.
    #[test]
    fn review140_item2_a_start_held_across_an_abort_and_a_return_to_incidents_does_nothing() {
        let mut rig = Rig::new();
        let (tx, rx) = watch::channel(CueState::default());
        let mut r = Recording::configured(Some(rig.writer(true)), Mode::IncidentsOnly, SEC, 0, SEC);
        r.attach_cues(&rx);
        let r = Arc::new(std::sync::Mutex::new(r));
        let mut task = Task::new(&rx, &r);
        rig.feed(&mut r.lock().unwrap(), 1..=100);
        tx.send(cue_state(true, 1, 9 * SEC, None)).unwrap();
        let mut stale = task.target.clone();
        let held = {
            let mut guard = r.lock().unwrap();
            let held = std::thread::spawn(move || {
                use crate::analysis::cues::Triggered;
                stale.trigger(Trigger::Start, Some(9 * SEC)).unwrap();
                stale
            });
            std::thread::sleep(Duration::from_millis(50));
            guard.reconfigure(Mode::Continuous, SEC, 0, SEC).unwrap();
            rig.feed(&mut guard, 101..=150);
            tx.send(cue_state(false, 1, 9 * SEC, Some(14 * SEC)))
                .unwrap();
            guard.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
            held
        };
        let mut stale = held.join().unwrap();
        task.follow.next(cue_state(true, 1, 9 * SEC, None));
        let mut task = task.pass(&rx, &r);
        rig.feed(&mut r.lock().unwrap(), 151..=200);
        tx.send(cue_state(true, 2, 18 * SEC, None)).unwrap();
        task.look(*rx.borrow());
        rig.feed(&mut r.lock().unwrap(), 201..=210);
        {
            use crate::analysis::cues::Triggered;
            stale.trigger(Trigger::End, Some(14 * SEC)).unwrap();
        }
        rig.feed(&mut r.lock().unwrap(), 211..=220);
        tx.send(cue_state(false, 2, 18 * SEC, Some(23 * SEC)))
            .unwrap();
        task.look(*rx.borrow());
        rig.feed(&mut r.lock().unwrap(), 221..=300);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (91..=150).chain(171..=230).collect::<Vec<_>>());
    }

    /// The handoff keeps a pending end: activity last moved at 50 s with a 10 s post-roll, so the
    /// cue window has ended with its end at 60 s while the incident stays open; the stream enters incident mode at
    /// 53.5 s, its next key at 54.1 s. From continuous, the recording goes on to 60 s, not to the key; from off, it
    /// records from the key the ring holds (53.1 s) to 60 s. And a window that starts and ends between the change and
    /// the cue task's subscription is recorded.
    #[test]
    fn review140_item3_entering_incident_mode_keeps_a_pending_end_and_a_window_since() {
        let pending = cue_state(false, 1, 40 * SEC, Some(60 * SEC));
        for from in [Mode::Continuous, Mode::Off] {
            let mut rig = Rig::new();
            let (_tx, rx) = watch::channel(pending);
            let writer = (from == Mode::Continuous).then(|| rig.writer(false));
            let mut r = Recording::configured(writer, from, SEC, 0, SEC);
            r.attach_cues(&rx);
            let r = Arc::new(std::sync::Mutex::new(r));
            rig.feed(&mut r.lock().unwrap(), 1..=535);
            {
                let mut r = r.lock().unwrap();
                if from == Mode::Off {
                    r.set_writer(rig.writer(true));
                }
                r.reconfigure(Mode::IncidentsOnly, SEC, 0, SEC).unwrap();
            }
            let mut task = Task::new(&rx, &r);
            task.look(*rx.borrow());
            rig.feed(&mut r.lock().unwrap(), 536..=700);
            task.look(*rx.borrow());
            rig.archive.shutdown().unwrap();
            let first = if from == Mode::Continuous { 1 } else { 531 };
            assert_eq!(
                rig.rows(),
                (first..=600).collect::<Vec<_>>(),
                "from {from:?}"
            );
        }

        let mut rig = Rig::new();
        let (tx, rx) = watch::channel(cue_state(false, 1, 10 * SEC, Some(30 * SEC)));
        let mut r = Recording::configured(Some(rig.writer(false)), Mode::Continuous, SEC, 0, SEC);
        r.attach_cues(&rx);
        let r = Arc::new(std::sync::Mutex::new(r));
        rig.feed(&mut r.lock().unwrap(), 1..=535);
        r.lock()
            .unwrap()
            .reconfigure(Mode::IncidentsOnly, SEC, 0, SEC)
            .unwrap();
        rig.feed(&mut r.lock().unwrap(), 536..=560);
        tx.send(cue_state(true, 2, 55 * SEC, None)).unwrap();
        rig.feed(&mut r.lock().unwrap(), 561..=575);
        tx.send(cue_state(false, 2, 55 * SEC, Some(57 * SEC)))
            .unwrap();
        rig.feed(&mut r.lock().unwrap(), 576..=580);
        let mut task = Task::new(&rx, &r);
        task.look(*rx.borrow());
        rig.feed(&mut r.lock().unwrap(), 581..=700);
        rig.archive.shutdown().unwrap();
        // Continuous to the key at 54.1 s; the window since the change from the key at 54.1 s, to the picture at
        // 58 s when its task first looked (its end had passed: it stops at once, after what was written).
        assert_eq!(rig.rows(), (1..=580).collect::<Vec<_>>());
    }

    /// Two edits in quick succession, a mode change and then a pre-roll change, end in the second's state on the
    /// same bus: incident mode with the new reach, the continuous recording stopped at the next key.
    #[test]
    fn j28_two_quick_edits_end_in_the_state_of_the_second() {
        let mut rig = Rig::new();
        let mut r = Recording::configured(
            Some(rig.writer(false)),
            Mode::Continuous,
            2 * SEC,
            0,
            2 * SEC,
        );
        let bus = r.bus();
        rig.feed(&mut r, 1..=33);
        r.reconfigure(Mode::IncidentsOnly, 2 * SEC, 0, 2 * SEC)
            .unwrap();
        r.reconfigure(Mode::IncidentsOnly, 6 * SEC, 0, 6 * SEC)
            .unwrap();
        assert_eq!(bus.pre_us(), 6 * SEC + CUE_LATE_US);
        rig.feed(&mut r, 34..=200);
        // A `Start` without a window takes the new pre-roll: 6 s back from 20 s, the last key at or before 14 s, 13.1 s.
        r.trigger(Trigger::Start).unwrap();
        r.trigger(Trigger::End).unwrap();
        rig.feed(&mut r, 201..=210);
        rig.archive.shutdown().unwrap();
        assert_eq!(rig.rows(), (1..=40).chain(131..=200).collect::<Vec<_>>());
    }

    /// When a keyframe's following pictures were dropped (the GOP outgrew the 56 MiB byte bound, or a
    /// discontinuity truncated the ring), that lone keyframe must never be written as a one-picture segment.
    /// An event with no keyframe writes nothing; an event that sees a later keyframe starts cleanly at that keyframe.
    #[test]
    fn lg1b_truncated_ring_never_writes_a_lone_keyframe_segment() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("lg1b-trunc", StreamKind::Main).unwrap();
        let mut recorder = Recording::configured(
            Some(archive.writer(&key, true).unwrap()),
            Mode::IncidentsOnly,
            5_000_000,
            10_000_000,
            5_000_000,
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        let key_data = axum::body::Bytes::from(vec![0u8; 2_000_000]);
        let delta_data = axum::body::Bytes::from(vec![0u8; 12_000]);
        let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        let pic = |seq: u64, is_key: bool| {
            Event::Picture(AccessUnit {
                key: is_key,
                sequence: seq,
                camera_tick: seq as i64 * 4500,
                nominal_ticks: 4500,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: if is_key {
                    key_data.clone()
                } else {
                    delta_data.clone()
                },
            })
        };

        // Keyframe at seq 1, then 5,600 deltas (~69.2 MB > 56 MiB), truncating the ring to the lone key at seq 1.
        for seq in 1..=5601u64 {
            recorder.event(pic(seq, seq == 1)).unwrap();
        }
        assert!(recorder.bus().since(wall(5500)).truncated);

        // Event 1: starts and ends with no keyframe arriving during the event (like 09:33 and 09:38).
        recorder.cue(Trigger::Start, Some(wall(5501))).unwrap();
        for seq in 5602..=5700u64 {
            recorder.event(pic(seq, false)).unwrap();
        }
        recorder.cue(Trigger::End, Some(wall(5700))).unwrap();
        recorder.event(pic(5701, false)).unwrap();

        // Event 2: starts while still truncated, then a keyframe arrives midway through at seq 5761.
        recorder.cue(Trigger::Start, Some(wall(5721))).unwrap();
        for seq in 5702..=5800u64 {
            recorder.event(pic(seq, seq == 5761)).unwrap();
        }
        recorder.cue(Trigger::End, Some(wall(5800))).unwrap();
        recorder.event(pic(5801, false)).unwrap();

        // Discontinuity truncates the ring to seq 5761; a subsequent Start must not write seq 5761 alone either.
        recorder.event(Event::Discontinuity).unwrap();
        recorder.cue(Trigger::Start, Some(wall(5780))).unwrap();
        for seq in 5802..=5820u64 {
            recorder.event(pic(seq, false)).unwrap();
        }
        recorder.cue(Trigger::End, Some(wall(5820))).unwrap();
        recorder.event(pic(5821, false)).unwrap();

        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let seg_counts: Vec<i64> = db
            .prepare("SELECT COUNT(*) FROM frames GROUP BY segment ORDER BY MIN(seq)")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            seg_counts.iter().all(|&n| n > 1),
            "must never write a one-picture segment: {seg_counts:?}"
        );
        let rows: Vec<i64> = db
            .prepare("SELECT seq FROM frames ORDER BY wall, off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (5761..=5800).collect::<Vec<_>>());
    }

    /// Synthetic 20 fps stream (2 MB keyframes, 12 KB deltas) with irregular skipped keyframes (4 s, 8 s, 16 s,
    /// 28 s, and a 3-minute gap): an event's main footage opens at the newest keyframe at or before its pre-roll start
    /// and writes every picture continuously through the event without overflow or one-picture segments.
    #[test]
    fn lg1b_three_minute_keyframe_gap_records_full_event_from_preceding_keyframe() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("lg1b-gap", StreamKind::Main).unwrap();
        let mut recorder = Recording::configured(
            Some(archive.writer(&key, true).unwrap()),
            Mode::IncidentsOnly,
            5_000_000,
            10_000_000,
            5_000_000,
        );
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        let key_data = axum::body::Bytes::from(vec![0u8; 2_000_000]);
        let delta_data = axum::body::Bytes::from(vec![0u8; 12_000]);
        let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        let keys = [1u64, 81, 241, 561, 1121, 4801];
        let pic = |seq: u64| {
            let is_key = keys.contains(&seq);
            Event::Picture(AccessUnit {
                key: is_key,
                sequence: seq,
                camera_tick: seq as i64 * 4500,
                nominal_ticks: 4500,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: if is_key {
                    key_data.clone()
                } else {
                    delta_data.clone()
                },
            })
        };

        // Feed up to 3 minutes after the keyframe at seq 1121 (seq 4721 = 180 s after 1121).
        for seq in 1..=4721u64 {
            recorder.event(pic(seq)).unwrap();
        }
        // Event cue arrives at 180 s with pre-roll start at 170 s (seq 4521). The newest keyframe at or before
        // pre-roll start is seq 1121.
        recorder.cue(Trigger::Start, Some(wall(4521))).unwrap();
        // Next keyframe arrives at seq 4801 (184 s), event ends at seq 4901 (189 s).
        for seq in 4722..=4850u64 {
            recorder.event(pic(seq)).unwrap();
        }
        recorder.cue(Trigger::End, Some(wall(4901))).unwrap();
        for seq in 4851..=4920u64 {
            recorder.event(pic(seq)).unwrap();
        }
        let overflows = archive.status().unwrap().queue_overflows;
        archive.shutdown().unwrap();
        assert_eq!(overflows, 0);

        let db = rusqlite::Connection::open(index).unwrap();
        let seg_counts: Vec<i64> = db
            .prepare("SELECT COUNT(*) FROM frames GROUP BY segment ORDER BY MIN(seq)")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            seg_counts.iter().all(|&n| n > 1),
            "no one-picture segment allowed: {seg_counts:?}"
        );
        let rows: Vec<i64> = db
            .prepare("SELECT seq FROM frames ORDER BY wall, off")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, (1121..=4901).collect::<Vec<_>>());
    }

    /// With the storage worker held back, (a) a 2 MB key plus 20,000 × 1 KiB deltas (inside 56 MiB)
    /// all enter the write queue without overflowing and are stored from the key onward, and (b) a group that outgrows
    /// the 56 MiB ring writes nothing on `Start` and waits cleanly for the next keyframe.
    #[test]
    fn lg1b_paused_worker_keeps_20000_small_pictures_and_skips_oversize_group() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        let key_data = axum::body::Bytes::from(vec![0u8; 2_000_000]);
        let delta_data = axum::body::Bytes::from(vec![0u8; 1024]);
        let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
        let pic = |seq: u64, is_key: bool| {
            Event::Picture(AccessUnit {
                key: is_key,
                sequence: seq,
                camera_tick: seq as i64 * 4500,
                nominal_ticks: 4500,
                wall_us: wall(seq),
                arrival_us: wall(seq),
                parameters: config.clone(),
                data: if is_key {
                    key_data.clone()
                } else {
                    delta_data.clone()
                },
            })
        };

        // Part A: 1 × 2 MB key + 20,000 × 1 KiB deltas (~24.1 MB with headers < 56 MiB).
        let fit_key = StreamKey::new("lg1b-fit", StreamKind::Main).unwrap();
        let mut fit = Recording::configured(
            Some(archive.writer(&fit_key, true).unwrap()),
            Mode::IncidentsOnly,
            5_000_000,
            10_000_000,
            5_000_000,
        );
        for seq in 1..=20_001u64 {
            fit.event(pic(seq, seq == 1)).unwrap();
        }
        assert!(!fit.bus().since(wall(19_900)).truncated);

        // Part B: 1 × 2 MB key + 54,000 × 1 KiB deltas (~61.6 MB with headers > 56 MiB) -> truncated ring.
        let big_key = StreamKey::new("lg1b-over", StreamKind::Main).unwrap();
        let mut over = Recording::configured(
            Some(archive.writer(&big_key, true).unwrap()),
            Mode::IncidentsOnly,
            5_000_000,
            10_000_000,
            5_000_000,
        );
        for seq in 1..=54_001u64 {
            over.event(pic(seq, seq == 1)).unwrap();
        }
        assert!(over.bus().since(wall(53_900)).truncated);

        // Hold back the storage workers while both streams start recording.
        let stuck = sw_store::stall_root(dir.path());
        fit.cue(Trigger::Start, Some(wall(19_900))).unwrap();
        fit.cue(Trigger::End, Some(wall(20_001))).unwrap();
        fit.event(pic(20_002, false)).unwrap();

        over.cue(Trigger::Start, Some(wall(53_900))).unwrap();
        for seq in 54_002..=54_009u64 {
            over.event(pic(seq, false)).unwrap();
        }
        for seq in 54_010..=54_020u64 {
            over.event(pic(seq, seq == 54_010)).unwrap();
        }
        over.cue(Trigger::End, Some(wall(54_020))).unwrap();
        over.event(pic(54_021, false)).unwrap();

        let overflows_while_paused = archive.status().unwrap().queue_overflows;
        drop(stuck);
        archive.shutdown().unwrap();
        assert_eq!(overflows_while_paused, 0);

        let db = rusqlite::Connection::open(index).unwrap();
        let (fit_count, fit_min, fit_max, fit_keys): (i64, i64, i64, i64) = db
            .query_row(
                "SELECT COUNT(*), MIN(f.seq), MAX(f.seq), SUM(CASE WHEN f.key=1 THEN 1 ELSE 0 END)
                 FROM frames f JOIN segments s ON s.id=f.segment WHERE s.stream='lg1b-fit/main'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (fit_count, fit_min, fit_max, fit_keys),
            (20_001, 1, 20_001, 1)
        );

        let over_rows: Vec<i64> = db
            .prepare(
                "SELECT f.seq FROM frames f JOIN segments s ON s.id=f.segment
                 WHERE s.stream='lg1b-over/main' ORDER BY f.wall, f.off",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(over_rows, (54_010..=54_020).collect::<Vec<_>>());
    }
}
