//! Incident notices, on the writer thread: an object incident's start once its first snapshot is
//! stored, or 2 s after it opened without one, and its end, exactly once and only when its start was sent.
//!
//! Somebody or something that reaches a zone after the start was sent gets a notice of its own ([`Reached`]), which only
//! rules with a zone match, and each of them once per incident: an alert for a zone comes when the zone is reached.
//!
//! An animal whose name becomes sure after the start was sent gets one too ([`Named`]), which only rules for that species
//! match, once per incident: an alert for dogs comes when it is known to be a dog, and nobody else hears of the name.
//! When a vehicle the start told of turns out to be an animal, the rules for animals are asked too: they had no chance
//! before ([`NoticePhase::Turned`]).
//!
//! A motion incident, published once and already closed, gets its start and its end at once when its camera's
//! `motion_notifies` setting is on ([`NoticeNames::motion_notifies`]); it has no snapshot to wait for. A left-object
//! or object-removed incident, also already closed, waits for its snapshot (preferring the subject crop) or 2 s and
//! then gets its start and its end; matching rules opt in with `left_objects`. Incidents closed by recovery after a
//! restart never reach the runtime, so they get none.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use sw_geom::{ANIMAL, ClassCode, Us, is_species, parent};
use sw_incident::{IncidentEvent, IncidentState, Kind};
use sw_rules::{IncidentNotice, NoticeImage, NoticePhase};
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;
use uuid::Uuid;

use super::{Inner, NoticeNames, bump};

/// How long an incident without a stored snapshot waits for its start notice.
pub(crate) const START_WAIT_US: Us = 2_000_000;

/// An object incident whose end notice is still to come.
struct Pending {
    camera: Arc<str>,
    /// The wall clock when its `Opened` event reached the sink.
    opened_us: Us,
    latest: IncidentState,
    start_sent: bool,
    closed: bool,
    /// Its first stored snapshot, 320 wide.
    image: Option<NoticeImage>,
    /// Its newest stored snapshot, 320 wide, and when it was taken.
    newest: Option<(Us, NoticeImage)>,
    /// The zone entries a notice has already told of.
    told: Vec<(ClassCode, Uuid)>,
    /// A zone entry no notice has told of yet.
    reached: Option<Reached>,
    /// The species a notice has already told of.
    told_names: Vec<ClassCode>,
    /// Species no notice has told of yet, or that no notice has told to be in a zone where one is.
    named: Option<Named>,
    /// The tracks the start told of that weren't found to be animals since.
    started_with: Vec<Uuid>,
}

/// An animal turned out to be of a species after the start notice was sent, or a vehicle to be an animal.
struct Named {
    /// When, by both clocks as for [`Reached`].
    when: Reached,
    names: BTreeSet<ClassCode>,
    /// The tracks that were vehicles.
    turned: Vec<Uuid>,
}

/// Somebody or something entered a zone after the start notice was sent.
struct Reached {
    /// The wall clock when the entry reached the sink.
    received_us: Us,
    /// The picture time of the detector run that saw it. Not the event's last activity, which stands still while nothing
    /// in it is active: two entries of one event never have the same time.
    at_us: Us,
}

impl Pending {
    fn new(camera: &Arc<str>, opened_us: Us, state: &IncidentState, closed: bool) -> Pending {
        Pending {
            camera: Arc::clone(camera),
            opened_us,
            latest: state.clone(),
            start_sent: false,
            closed,
            image: None,
            newest: None,
            told: Vec::new(),
            reached: None,
            told_names: Vec::new(),
            named: None,
            started_with: Vec::new(),
        }
    }

    /// The incident as it is now: an entry into a zone after the start was sent is told of on its own.
    fn update(&mut self, received_us: Us, run_us: Us, state: &IncidentState) {
        self.latest = state.clone();
        if self.start_sent && self.reached.is_none() && !state.entered_since(&self.told).is_empty()
        {
            self.reached = Some(Reached {
                received_us,
                at_us: run_us,
            });
        }
        if self.start_sent {
            let new = self.new_names();
            let turned: Vec<Uuid> = self
                .latest
                .turned
                .iter()
                .map(|t| t.0)
                .filter(|track| self.started_with.contains(track))
                .collect();
            self.started_with.retain(|track| !turned.contains(track));
            if !new.is_empty() || !turned.is_empty() {
                let named = self.named.get_or_insert_with(|| Named {
                    when: Reached {
                        received_us,
                        at_us: run_us,
                    },
                    names: BTreeSet::new(),
                    turned: Vec::new(),
                });
                named.names.extend(new);
                named.turned.extend(turned);
            }
        }
    }

    /// The species in the event that no notice has told of, and those found to be what an animal in a zone is. One that
    /// comes to a zone with its name is [`Reached`]'s.
    fn new_names(&self) -> BTreeSet<ClassCode> {
        let unknown = self
            .latest
            .classes
            .iter()
            .filter(|class| !self.told_names.contains(class));
        let in_a_zone = self
            .latest
            .entered
            .iter()
            .filter(|e| !self.told.contains(e) && self.animal_told(e.1))
            .map(|(class, _)| class);
        unknown
            .chain(in_a_zone)
            .copied()
            .filter(|&class| is_species(class))
            .collect()
    }

    /// Whether the notice for `since` goes now: there is a picture from then or later, or it has waited long enough.
    fn due(&self, since: &Reached, now: Us) -> bool {
        let pictured = self
            .newest
            .as_ref()
            .is_some_and(|(at, _)| *at >= since.at_us);
        pictured || self.closed || now >= since.received_us.saturating_add(START_WAIT_US)
    }

    /// The names of [`Named`] the event still has, as one that has gone again since was never sure, and what those that
    /// were vehicles are now.
    fn names(&self) -> Vec<ClassCode> {
        let kept = |class: &ClassCode| self.latest.classes.contains(class);
        let of = |track: &Uuid| self.latest.turned.iter().find(|t| t.0 == *track);
        let names: BTreeSet<ClassCode> = self
            .named
            .iter()
            .flat_map(|n| {
                let names = n.names.iter().copied().filter(kept);
                names.chain(n.turned.iter().filter_map(of).map(|t| t.1))
            })
            .collect();
        names.into_iter().collect()
    }

    /// What the notice for [`Named`] is.
    fn named_phase(&self) -> NoticePhase {
        match &self.named {
            Some(n) if !n.turned.is_empty() => NoticePhase::Turned,
            _ => NoticePhase::Named,
        }
    }

    /// The arrivals in a zone so far have been told of.
    fn told_arrivals(&mut self) {
        let arrivals = self.latest.entered_since(&self.told);
        self.told.extend(arrivals);
    }

    /// The names `names` have been told of, and that they are what the animals told to be in a zone are. An arrival by
    /// that name still waits for its own notice.
    fn told_named(&mut self, names: Vec<ClassCode>) {
        let known: Vec<(ClassCode, Uuid)> = self
            .latest
            .entered
            .iter()
            .filter(|e| names.contains(&e.0) && !self.told.contains(e) && self.animal_told(e.1))
            .copied()
            .collect();
        self.told.extend(known);
        self.told_names.extend(names);
    }

    /// Whether a notice has told of an animal in `zone`.
    fn animal_told(&self, zone: Uuid) -> bool {
        self.told
            .iter()
            .any(|&(class, there)| there == zone && parent(class) == ANIMAL)
    }
}

pub(crate) struct Notices {
    tx: Option<Sender<IncidentNotice>>,
    names: Arc<dyn NoticeNames>,
    pending: HashMap<Uuid, Pending>,
    /// Notices waiting for room in the channel, in order.
    outbox: VecDeque<IncidentNotice>,
    outbox_limit: usize,
    /// Incidents whose start notice the outbox's bound dropped: their end is not sent.
    suppressed: HashSet<Uuid>,
}

impl Notices {
    pub(crate) fn new(
        tx: Option<Sender<IncidentNotice>>,
        names: Arc<dyn NoticeNames>,
        outbox_limit: usize,
    ) -> Notices {
        Notices {
            tx,
            names,
            pending: HashMap::new(),
            outbox: VecDeque::new(),
            outbox_limit: outbox_limit.max(1),
            suppressed: HashSet::new(),
        }
    }

    /// Incidents waiting for their end notice.
    pub(crate) fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Nothing waits here for its time or for room.
    pub(crate) fn idle(&self) -> bool {
        self.pending.is_empty() && self.outbox.is_empty()
    }

    /// An incident event of `camera`, received by the sink at `received_us`, from the detector run at `run_us`.
    pub(crate) fn event(
        &mut self,
        camera: &Arc<str>,
        received_us: Us,
        run_us: Us,
        event: &IncidentEvent,
    ) {
        if self.tx.is_none() {
            return;
        }
        match event {
            IncidentEvent::Opened(s) => {
                self.pending
                    .insert(s.id, Pending::new(camera, received_us, s, false));
            }
            IncidentEvent::Changed(s) => {
                if let Some(p) = self.pending.get_mut(&s.id) {
                    p.update(received_us, run_us, s);
                }
            }
            IncidentEvent::Closed(s) => {
                if let Some(p) = self.pending.get_mut(&s.id) {
                    p.update(received_us, run_us, s);
                    p.closed = true;
                }
            }
            IncidentEvent::Motion(s) if self.names.motion_notifies(camera) => {
                // Due at the next tick: the writer stores its snapshots right after this, before the tick.
                let opened_us = received_us.saturating_sub(START_WAIT_US);
                self.pending
                    .insert(s.id, Pending::new(camera, opened_us, s, true));
            }
            IncidentEvent::LeftObject(s) => {
                // Waits for its snapshot (with the subject crop) or START_WAIT_US, like an object incident.
                self.pending
                    .insert(s.id, Pending::new(camera, received_us, s, true));
            }
            IncidentEvent::Motion(_) | IncidentEvent::MotionDropped(_) | IncidentEvent::Cue(_) => {}
        }
    }

    /// A stored snapshot of the incident: `image` is the 320-wide still and `subject` is its crop, if any. An object
    /// incident's notices carry its first full still, and its start notice is due with it; a left-object or
    /// object-removed incident prefers its subject crop (falling back to the full still); a motion incident's snapshots
    /// are all stored together with it before its notices go out, so they carry the newest, the best by motion score.
    pub(crate) fn snapshot(
        &mut self,
        incident: Uuid,
        at_us: Us,
        image: Option<NoticeImage>,
        subject: Option<NoticeImage>,
    ) {
        if let Some(p) = self.pending.get_mut(&incident) {
            let chosen = if matches!(p.latest.kind, Kind::LeftObject | Kind::ObjectRemoved) {
                subject.or(image)
            } else {
                image
            };
            if let Some(chosen) = &chosen
                && p.newest.as_ref().is_none_or(|(at, _)| at_us >= *at)
            {
                p.newest = Some((at_us, chosen.clone()));
            }
            if let Some(chosen) = chosen
                && (p.image.is_none() || (p.latest.kind == Kind::Motion && !p.start_sent))
            {
                p.image = Some(chosen);
            }
        }
    }

    /// Queues the notices due at `now` (starts in the order their incidents opened) and hands the outbox to the
    /// channel as far as it has room.
    pub(crate) fn tick(&mut self, now: Us, inner: &Inner) {
        let mut due: Vec<(Us, Uuid)> = self
            .pending
            .iter()
            .filter(|(_, p)| {
                !p.start_sent
                    && (p.image.is_some() || now >= p.opened_us.saturating_add(START_WAIT_US))
            })
            .map(|(id, p)| (p.opened_us, *id))
            .collect();
        due.sort_unstable();
        for (_, id) in due {
            if let Some(p) = self.pending.get_mut(&id) {
                p.start_sent = true;
                p.told = p.latest.entered.clone();
                p.told_names.clone_from(&p.latest.classes);
                p.started_with.clone_from(&p.latest.tracks);
                let turned = &p.latest.turned;
                p.started_with
                    .retain(|t| turned.iter().all(|(id, _)| id != t));
                let notice = self.notice(&id, NoticePhase::Start);
                if let Some(n) = notice {
                    self.queue(n, inner);
                }
            }
        }
        self.reached(now, inner);
        self.named(now, inner);
        let ended: Vec<Uuid> = self
            .pending
            .iter()
            .filter(|(_, p)| p.start_sent && p.closed)
            .map(|(id, _)| *id)
            .collect();
        for id in ended {
            if let Some(n) = self.notice(&id, NoticePhase::End) {
                self.pending.remove(&id);
                if self.suppressed.remove(&id) {
                    bump(&inner.counts.notices_dropped);
                } else {
                    self.queue(n, inner);
                }
            }
        }
        self.flush(inner);
    }

    /// Queues a notice for each incident in which a zone was reached since its last one, with a picture from that moment
    /// or later once one is stored, or the event's newest after [`START_WAIT_US`] without one.
    fn reached(&mut self, now: Us, inner: &Inner) {
        let mut due: Vec<(Us, Uuid)> = self
            .pending
            .iter()
            .filter_map(|(id, p)| {
                let r = p.reached.as_ref().filter(|r| p.due(r, now))?;
                Some((r.received_us, *id))
            })
            .collect();
        due.sort_unstable();
        for (_, id) in due {
            let notice = self.notice(&id, NoticePhase::Reached);
            if let Some(p) = self.pending.get_mut(&id) {
                p.reached = None;
                p.told_arrivals();
            }
            // An incident whose start was dropped stays unsaid to its end.
            if let Some(n) = notice
                && !self.suppressed.contains(&id)
            {
                self.queue(n, inner);
            }
        }
    }

    /// Queues a notice for each incident with an animal named since its last one, with its picture as for
    /// [`Notices::reached`].
    fn named(&mut self, now: Us, inner: &Inner) {
        let mut due: Vec<(Us, Uuid)> = self
            .pending
            .iter()
            .filter_map(|(id, p)| {
                let r = p
                    .named
                    .as_ref()
                    .map(|n| &n.when)
                    .filter(|r| p.due(r, now))?;
                Some((r.received_us, *id))
            })
            .collect();
        due.sort_unstable();
        for (_, id) in due {
            let phase = self
                .pending
                .get(&id)
                .map_or(NoticePhase::Named, Pending::named_phase);
            let notice = self.notice(&id, phase);
            if let Some(p) = self.pending.get_mut(&id) {
                let names = p.names();
                p.named = None;
                p.told_named(names);
            }
            if let Some(n) = notice.filter(|n| !n.classes.is_empty())
                && !self.suppressed.contains(&id)
            {
                self.queue(n, inner);
            }
        }
    }

    fn notice(&self, id: &Uuid, phase: NoticePhase) -> Option<IncidentNotice> {
        let p = self.pending.get(id)?;
        let s = &p.latest;
        let camera: &str = &p.camera;
        // A zone reached later is about who reached which zone, not about everything in the event.
        let entered = match phase {
            NoticePhase::Reached => s.entered_since(&p.told),
            NoticePhase::Named | NoticePhase::Turned => {
                let names = p.names();
                let of_them = |e: &&(ClassCode, Uuid)| names.contains(&e.0);
                s.entered.iter().filter(of_them).copied().collect()
            }
            NoticePhase::Start | NoticePhase::End => s.entered.clone(),
        };
        let (classes, zones) = match phase {
            NoticePhase::Reached => {
                let classes: BTreeSet<ClassCode> = entered.iter().map(|e| e.0).collect();
                let zones: BTreeSet<Uuid> = entered.iter().map(|e| e.1).collect();
                (classes.into_iter().collect(), zones.into_iter().collect())
            }
            NoticePhase::Named | NoticePhase::Turned => {
                let zones: BTreeSet<Uuid> = entered.iter().map(|e| e.1).collect();
                (p.names(), zones.into_iter().collect())
            }
            NoticePhase::Start | NoticePhase::End => (s.classes.clone(), s.zones.clone()),
        };
        Some(IncidentNotice {
            phase,
            incident: s.id,
            kind: s.kind.as_str().to_string(),
            camera_id: camera.to_string(),
            camera_name: self.names.camera(camera),
            class_names: classes.iter().map(|&c| self.names.class(c)).collect(),
            classes,
            zone_ids: zones.iter().map(|z| z.hyphenated().to_string()).collect(),
            zone_names: zones.iter().map(|&z| self.names.zone(camera, z)).collect(),
            entered: entered
                .into_iter()
                .map(|(class, zone)| (class, zone.hyphenated().to_string()))
                .collect(),
            reached_us: match phase {
                NoticePhase::Reached => p.reached.as_ref().map(|r| r.at_us),
                NoticePhase::Named | NoticePhase::Turned => p.named.as_ref().map(|n| n.when.at_us),
                NoticePhase::Start | NoticePhase::End => None,
            },
            start_us: s.start_us,
            activity_start_us: s.activity_start_us,
            end_us: match phase {
                NoticePhase::Start
                | NoticePhase::Reached
                | NoticePhase::Named
                | NoticePhase::Turned => None,
                NoticePhase::End => Some(s.end_us.unwrap_or(s.activity_end_us)),
            },
            snapshot: match phase {
                NoticePhase::Reached | NoticePhase::Named | NoticePhase::Turned => {
                    p.newest.as_ref().map(|(_, image)| image.clone())
                }
                NoticePhase::Start | NoticePhase::End => p.image.clone(),
            },
            with_person: s.with_person,
        })
    }

    /// Into the outbox. Past its bound the oldest start is dropped, and its end with it; an end whose start was
    /// sent is never dropped, so when only such ends remain the outbox may hold more than its bound.
    fn queue(&mut self, notice: IncidentNotice, inner: &Inner) {
        self.outbox.push_back(notice);
        while self.outbox.len() > self.outbox_limit {
            let Some(at) = self
                .outbox
                .iter()
                .position(|n| n.phase == NoticePhase::Start)
            else {
                break;
            };
            let Some(old) = self.outbox.remove(at) else {
                break;
            };
            bump(&inner.counts.notices_dropped);
            self.outbox.retain(|n| {
                !(n.incident == old.incident
                    && matches!(
                        n.phase,
                        NoticePhase::Reached | NoticePhase::Named | NoticePhase::Turned
                    ))
            });
            let before = self.outbox.len();
            self.outbox
                .retain(|n| !(n.incident == old.incident && n.phase == NoticePhase::End));
            if self.outbox.len() == before {
                self.suppressed.insert(old.incident);
            } else {
                bump(&inner.counts.notices_dropped);
            }
        }
    }

    fn flush(&mut self, inner: &Inner) {
        let Some(tx) = &self.tx else {
            return;
        };
        while let Some(notice) = self.outbox.pop_front() {
            match tx.try_send(notice) {
                Ok(()) => bump(&inner.counts.notices_sent),
                Err(TrySendError::Full(notice)) => {
                    self.outbox.push_front(notice);
                    return;
                }
                Err(TrySendError::Closed(_)) => {
                    // Nobody listens any more: nothing more is sent.
                    bump(&inner.counts.notices_dropped);
                    for _ in self.outbox.drain(..) {
                        bump(&inner.counts.notices_dropped);
                    }
                    self.tx = None;
                    self.pending.clear();
                    self.suppressed.clear();
                    return;
                }
            }
        }
    }
}
