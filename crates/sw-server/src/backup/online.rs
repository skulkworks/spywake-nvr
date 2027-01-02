//! A place's thread for online storage. It reads events while they still go on, cuts their video into parts where the camera
//! sent a whole picture, and hands those to a process of its own, which locks and sends them ([`sw_backup::online`]).
//!
//! - **What goes first:** data and pictures, then small video, then full video; of each the events going on now, then the
//!   newest. Small things have three uploads of their own, full video one, so a large part never holds up a small one.
//! - **While somebody watches from away,** their pictures share the line with the uploads, so only what happens now goes:
//!   its data, pictures and small video. Full video and older events wait, unless their footage is soon deleted here.
//! - **After a break:** a file is listed in `backup.sqlite` before it is sent. What the store never confirmed is made again,
//!   the same stretch under the same name.
//! - **Sound** reaches the archive a moment after its pictures, so while a camera gives any, a part ends where there is sound.
//! - **A copy counts** once the store has confirmed every file of it, the data with the event's end last.
use super::{
    helper::{Helper, ONLINE},
    lock,
    source::{self, Home, Reader, unread, whole},
    worker::{Arguments, Goal as Order, Watched},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Read, Write},
    time::{Duration, Instant},
};
use sw_analysis_store::StoreReader;
use sw_backup::{
    Fault, Queue, helper, mp4,
    online::{Ask, EVENTS, LARGEST, Lock, Put, Say, Stored},
    place::pause,
    queue::{Event, Kind, NewPart, Part, Sending},
    s3::Target,
};
use sw_media::{StreamKey, StreamKind};
use sw_store::{ArchiveReader, ExportStream, SoundFit, SoundPart};

/// The most of a video in one part, unless the camera sends whole pictures further apart than that.
const PART: u64 = 4 << 20;
/// How often a part that is too long is made shorter.
const SHORTER: i32 = 4;
/// How often a camera's newest whole picture ends a part at most.
const APART_US: i64 = 1_000_000;
/// A first part has at least this much, while the event goes on.
const FIRST_US: i64 = 1_000_000;
/// How long after an event's end its last pictures are waited for.
const SETTLE_US: i64 = 10_000_000;
/// Uploads at a time, of small things and of full video.
const SMALL: usize = 3;
const LARGE: usize = 1;
/// How often an event that goes on is looked at when nothing is on its way.
const LOOK: Duration = Duration::from_millis(500);
/// What the helper says within this time of being asked had been waiting to be read.
const WAITING: Duration = Duration::from_millis(50);
/// How long the thread rests when there is nothing to do, unless it is woken.
const REST: Duration = Duration::from_secs(10);
/// How often old copies are taken off the list.
const AGE: Duration = Duration::from_secs(60);
const DAY_US: i64 = 86_400_000_000;
/// An event that ended this long ago still counts as happening now.
const NOW_US: i64 = 600_000_000;
/// An event in the oldest tenth of a camera's footage goes even while somebody watches from away: it is deleted next.
const LAST_CHANCE: i64 = 10;

/// What the owner set, and what it takes.
#[derive(Clone, PartialEq)]
pub struct Goal {
    /// Whether events are sent.
    pub copying: bool,
    /// After how many days the bucket's own rule deletes them.
    pub keep_days: u32,
    /// The store with its key; none while the server hasn't got that.
    pub target: Option<Target>,
    /// Which store and key that is, to tell whether it was tried out. It holds no secret.
    pub tried: String,
    /// The half of the backup key that locks; none before the owner has one.
    pub locks_to: Option<String>,
    /// Full video goes too.
    pub full: bool,
    /// In bits a second; 0 for no limit.
    pub limit_bps: u64,
}

impl Goal {
    /// Whether this change is worth another try at once.
    pub fn moved(&self, to: &Goal) -> bool {
        let where_to = |g: &Goal| {
            let locks_to = g.locks_to.clone();
            (g.copying, g.target.clone(), g.tried.clone(), locks_to)
        };
        where_to(self) != where_to(to)
    }
}

/// What a turn came to.
#[derive(Debug, PartialEq)]
enum Turn {
    /// The store confirmed something.
    Stored,
    /// Something is on its way.
    Sending,
    /// Nothing is, and an event goes on.
    Watching,
    /// What is left waits until nobody watches from away.
    MakingWay,
    /// There is nothing to do.
    Idle,
}

/// The stream to the process that sends.
pub trait Link: Read + Write {}
impl<T: Read + Write> Link for T {}

/// Starts such a process.
type Start<'a> = Box<dyn Fn() -> io::Result<Box<dyn Link + 'a>> + 'a>;

/// The thread.
pub fn work(watched: &Watched, place: &Arguments, recorder: &sw_serve::Recorder) {
    let start: Start<'_> = Box::new(|| {
        let id = place.id.as_str();
        // No disk holds on to this one, so when nothing comes from it any more it is given up without anybody asking.
        let helper = Helper::start(&place.left, id, &[ONLINE], || {
            watched.go_on() && watched.silent().is_none()
        });
        match helper {
            Ok(helper) => Ok(Box::new(helper)),
            Err(e) => Err(e.downcast::<io::Error>().unwrap_or_else(io::Error::other)),
        }
    });
    let mut queue = None;
    while queue.is_none() && !watched.stopped() {
        match Queue::open(&place.queue) {
            Ok(open) => queue = Some(open),
            Err(_) => watched.rest(REST, true),
        }
    }
    let Some(queue) = queue else {
        return;
    };
    let mut sender = Sender::new(place.id.as_str(), queue, watched, recorder, start);
    let mut tries = 0;
    let mut logged = String::new();
    while !watched.stopped() {
        let (Order::Online(goal), home, _, again) = watched.take() else {
            return;
        };
        if again {
            sender.start_over();
        }
        let turn = sender.turn(&goal, &home);
        let mut say = |text: String| {
            if text != logged {
                eprintln!("backup place {}: {text}", place.id.as_str());
                logged = text;
            }
        };
        match turn {
            Ok(turn) => {
                // Until the store confirms something, a place that failed isn't said to work again.
                if turn != Turn::Sending || tries == 0 {
                    tries = 0;
                    watched.say(|seen| {
                        *seen = super::worker::Seen {
                            checked: true,
                            ..Default::default()
                        }
                    });
                }
                match turn {
                    Turn::Stored | Turn::Sending => {}
                    Turn::Watching => watched.rest(LOOK, false),
                    Turn::MakingWay => {
                        say("the rest waits while somebody watches from away".into());
                        watched.rest(REST, false);
                    }
                    Turn::Idle => {
                        say("up to date".into());
                        watched.rest(REST, false);
                    }
                }
            }
            Err(Fault::Stopped) => {}
            Err(fault) => {
                sender.drop_link();
                tries += 1;
                say(fault.to_string());
                let rest = pause(tries);
                let now = sw_ingest::wall_clock_us();
                watched.say(|seen| {
                    seen.checked = true;
                    seen.error = fault.code();
                    seen.detail = match &fault {
                        Fault::Refused(why) => Some(why.clone()),
                        _ => None,
                    };
                    seen.since_us.get_or_insert(now);
                    seen.next_us = Some(now + rest.as_micros() as i64);
                });
                watched.rest(rest, true);
            }
        }
    }
}

/// What there is of an event's video to send next.
enum Cut {
    Part(NewPart, Vec<u8>),
    /// This stretch was deleted here before it was sent.
    Lost(NewPart),
    /// More will come.
    Later,
    /// All of it is listed.
    Whole,
}

/// Since when there is footage of each camera, small and full.
type Oldest = HashMap<String, [Option<i64>; 2]>;

/// The limit while somebody watches from away, whose own limit (0 for none) is `limit_bps`: a tenth, which is still several
/// times what events add up to. Half of it, 9 Mb/s, took the pictures of a viewer abroad from them for a second at a time.
fn beside_viewers(limit_bps: u64) -> u64 {
    match limit_bps {
        0 => 2_000_000,
        _ => (limit_bps / 10).max(limit_bps.min(1_000_000)),
    }
}

/// Whether files of this kind wait while somebody watches from away.
fn waits(oldest: &Oldest, event: &Event, open: bool, kind: Kind, now_us: i64) -> bool {
    if kind != Kind::Full && (open || event.end_us > now_us - NOW_US) {
        return false;
    }
    let Some([small, full]) = oldest.get(&event.camera) else {
        return true;
    };
    let streams = match kind {
        Kind::Small => [small, &None],
        Kind::Full => [full, &None],
        _ => [small, full],
    };
    // Footage that is gone already is no reason to hurry.
    let ends_soon =
        |from: &i64| event.end_us > *from && event.start_us < from + (now_us - from) / LAST_CHANCE;
    !streams.into_iter().flatten().any(ends_soon)
}

struct Sender<'a> {
    place: &'a str,
    queue: Queue,
    watched: &'a Watched,
    recorder: &'a sw_serve::Recorder,
    start: Start<'a>,
    link: Option<Box<dyn Link + 'a>>,
    /// What the process was started with.
    opened: Option<(Target, String)>,
    limit_bps: u64,
    /// The files on their way, and whether each is full video.
    flying: HashMap<i64, bool>,
    /// The store is to be tried out again.
    check: bool,
    aged: Option<Instant>,
    /// Set while somebody watches from away, with when it was read.
    making_way: Option<(Instant, Oldest)>,
}

impl<'a> Sender<'a> {
    fn new(
        place: &'a str,
        queue: Queue,
        watched: &'a Watched,
        recorder: &'a sw_serve::Recorder,
        start: Start<'a>,
    ) -> Sender<'a> {
        Sender {
            place,
            queue,
            watched,
            recorder,
            start,
            link: None,
            opened: None,
            limit_bps: 0,
            flying: HashMap::new(),
            check: false,
            aged: None,
            making_way: None,
        }
    }

    /// Ends the process. What it was sending is sent again.
    fn drop_link(&mut self) {
        self.link = None;
        self.opened = None;
        self.flying.clear();
    }

    /// Somebody asked for another try, or changed the place: the store is tried out again.
    fn start_over(&mut self) {
        self.drop_link();
        self.check = true;
    }

    fn turn(&mut self, goal: &Goal, home: &Home) -> Result<Turn, Fault> {
        self.watched.beat();
        if self.aged.is_none_or(|at| at.elapsed() > AGE) {
            let ran = self.aged.map_or(Duration::ZERO, |at| at.elapsed());
            self.aged = Some(Instant::now());
            let now = sw_ingest::wall_clock_us();
            let clock = self.queue.clock(self.place, now, ran)?;
            let before = clock - i64::from(goal.keep_days) * DAY_US;
            self.queue.expired(self.place, before, now)?;
        }
        if !goal.copying {
            self.drop_link();
            return Ok(Turn::Idle);
        }
        let target = goal.target.as_ref().ok_or(Fault::NeedsCredential)?;
        let locks_to = goal.locks_to.as_ref().ok_or(Fault::NeedsKey)?;
        let away = self.recorder.watched_from_away();
        let limit = match away {
            true => beside_viewers(goal.limit_bps),
            false => goal.limit_bps,
        };
        let wanted = (target.clone(), locks_to.clone());
        if self.opened.as_ref() != Some(&wanted) {
            self.drop_link();
            self.link = Some((self.start)().map_err(lost)?);
            self.ask(&Ask::Open {
                target: wanted.0.clone(),
                locks_to: Some(wanted.1.clone()),
                limit_bps: limit,
            })?;
            (self.opened, self.limit_bps) = (Some(wanted), limit);
        } else if self.limit_bps != limit {
            self.ask(&Ask::Limit(limit))?;
            self.limit_bps = limit;
        }
        if self.flying.is_empty()
            && (self.check || self.queue.checked(self.place, &goal.tried)?.is_none())
        {
            self.try_out(&goal.tried)?;
            return Ok(Turn::Stored);
        }

        let reader = Reader {
            home,
            recorder: self.recorder,
            watched: self.watched,
        };
        if !away {
            self.making_way = None;
        } else if (self.making_way.as_ref()).is_none_or(|(at, _)| at.elapsed() > AGE) {
            self.making_way = Some((Instant::now(), oldest(&reader)?));
        }
        let open = self.follow(&reader)?;
        self.fill(goal, &reader)?;
        if self.flying.is_empty() {
            return Ok(match (open, away) {
                (true, _) => Turn::Watching,
                (_, true) => Turn::MakingWay,
                _ => Turn::Idle,
            });
        }
        match self.newest()? {
            Say::Done(job, stored) => {
                let part = i64::try_from(job).unwrap_or(-1);
                self.flying.remove(&part);
                self.confirmed(part, &stored.map_err(Fault::from)?, &goal.tried)?;
                Ok(Turn::Stored)
            }
            _ => Ok(Turn::Sending),
        }
    }

    fn ask(&mut self, ask: &Ask) -> Result<(), Fault> {
        let link = self.link.as_mut().ok_or(Fault::Stopped)?;
        helper::send(link, ask).map_err(lost)
    }

    fn hear(&mut self) -> Result<Say, Fault> {
        let link = self.link.as_mut().ok_or(Fault::Stopped)?;
        let say = helper::receive(link).map_err(lost);
        self.watched.beat();
        say
    }

    /// The next thing said, without the steps that were waiting already. They come twice a second whatever the server does,
    /// so with one read for each turn they would pile up, and what matters would come ever later.
    fn newest(&mut self) -> Result<Say, Fault> {
        loop {
            let asked = Instant::now();
            match self.hear()? {
                Say::Step if asked.elapsed() < WAITING => {}
                say => return Ok(say),
            }
        }
    }

    /// Tries the store out, and keeps what that showed.
    fn try_out(&mut self, tried: &str) -> Result<(), Fault> {
        self.ask(&Ask::Check { speed: false })?;
        let check = loop {
            match self.hear()? {
                Say::Checked(check) => break check.map_err(Fault::from)?,
                _ if self.watched.stopped() => return Err(Fault::Stopped),
                _ => {}
            }
        };
        let now = sw_ingest::wall_clock_us();
        self.queue.set_checked(self.place, tried, &check, now)?;
        self.check = false;
        Ok(())
    }

    /// Notes what the store confirmed, and when it stops locking what it is given, or starts to.
    fn confirmed(&mut self, part: i64, stored: &Stored, tried: &str) -> Result<(), Fault> {
        let now = sw_ingest::wall_clock_us();
        self.queue.confirmed(part, stored, now)?;
        let Some(mut check) = self.queue.checked(self.place, tried)? else {
            return Ok(());
        };
        if let Some(why) = &stored.lock_refusal {
            if check.lock != Lock::None || check.lock_refusal.as_ref() != Some(why) {
                (check.lock, check.lock_refusal) = (Lock::None, Some(why.clone()));
                self.queue.set_checked(self.place, tried, &check, now)?;
            }
        } else if stored.locked_until_us.is_some() && check.lock == Lock::None {
            self.check = true;
        }
        Ok(())
    }

    /// Looks at the events that were going on: which have ended, and which are gone. Returns whether any goes on.
    fn follow(&mut self, reader: &Reader<'_>) -> Result<bool, Fault> {
        let mut open = false;
        for s in self.queue.going_on(self.place)? {
            match reader.record(&s.copy.event) {
                Ok(Some((_, record))) => match record.row.end_us {
                    Some(end) => {
                        let end = end.max(record.row.start_us + 1);
                        self.queue.ended(s.copy.id, end)?;
                        open = true;
                    }
                    None => open = true,
                },
                Ok(None) => self.gone(reader.home, &s)?,
                Err(Fault::Home(_)) => open = true,
                Err(fault) => return Err(fault),
            }
        }
        Ok(open)
    }

    /// The event was deleted here before all of it was stored: what is there is a part of it.
    fn gone(&mut self, home: &Home, s: &Sending) -> Result<(), Fault> {
        let now = sw_ingest::wall_clock_us();
        // With its camera, which is what the owner asked for; or it came to nothing while it went on.
        if s.open || !home.has(&s.copy.event.camera) {
            self.queue.drop_sending(s.copy.id)?;
        } else {
            self.queue.cut_short(s.copy.id, now)?;
        }
        Ok(())
    }

    /// Notes a stretch of video that was deleted here before it was sent.
    fn lose(
        &mut self,
        reader: &Reader<'_>,
        s: &Sending,
        kind: Kind,
        new: &NewPart,
    ) -> Result<(), Fault> {
        if let Some((_, part, _)) = self.list(reader, s, kind, new, vec![])? {
            self.queue.lost(part.id)?;
        }
        Ok(())
    }

    /// A listed file can't be made again.
    fn unmade(&mut self, reader: &Reader<'_>, s: &Sending, part: &Part) -> Result<(), Fault> {
        let gone = reader.home.camera(&s.copy.event.camera).is_none();
        if gone || reader.record(&s.copy.event)?.is_none() {
            return self.gone(reader.home, s);
        }
        match part.kind {
            Kind::Small | Kind::Full => self.queue.lost(part.id)?,
            _ => {
                let now = sw_ingest::wall_clock_us();
                self.queue.unlist(s.copy.id, part.id, now)?;
            }
        }
        Ok(())
    }

    /// Hands over files until every upload is taken.
    fn fill(&mut self, goal: &Goal, reader: &Reader<'_>) -> Result<(), Fault> {
        // Small things again at the end: a full video that turns out to be all listed makes way for the last data.
        for (large, most) in [(false, SMALL), (true, LARGE), (false, SMALL)] {
            while self.flying.values().filter(|l| **l == large).count() < most {
                if self.watched.stopped() {
                    return Err(Fault::Stopped);
                }
                let Some((s, part, body)) = self.next(goal, reader, large)? else {
                    break;
                };
                let folder = match s.copy.folder {
                    Some(folder) => folder,
                    None => return Err(Fault::Queue("an event without a folder".into())),
                };
                let lock = self.queue.checked(self.place, &goal.tried)?;
                self.ask(&Ask::Put(Put {
                    job: part.id.unsigned_abs(),
                    object: format!("{EVENTS}{folder}/{}.age", part.name),
                    small: !large,
                    lock: lock.is_none_or(|check| check.lock != Lock::Bucket),
                    length: body.len(),
                }))?;
                let link = self.link.as_mut().ok_or(Fault::Stopped)?;
                link.write_all(&body).map_err(lost)?;
                self.flying.insert(part.id, large);
            }
        }
        Ok(())
    }

    /// Whether files of this kind of an event go now.
    fn may(&self, s: &Sending, kind: Kind, now_us: i64) -> bool {
        let oldest = self.making_way.as_ref().map(|(_, oldest)| oldest);
        !oldest.is_some_and(|oldest| waits(oldest, &s.copy.event, s.open, kind, now_us))
    }

    /// The file to send next, listed.
    fn next(
        &mut self,
        goal: &Goal,
        reader: &Reader<'_>,
        large: bool,
    ) -> Result<Option<(Sending, Part, Vec<u8>)>, Fault> {
        let now = sw_ingest::wall_clock_us();
        for (copy, part) in self.queue.unsent(self.place, large, now)? {
            if self.flying.contains_key(&part.id) {
                continue;
            }
            let Some(s) = self.queue.sending(self.place, copy)? else {
                continue;
            };
            if !self.may(&s, part.kind, now) {
                continue;
            }
            let made = match self.again(reader, &s, &part) {
                Ok(Some(body)) => return Ok(Some((s, part, body))),
                Ok(None) => self.unmade(reader, &s, &part),
                Err(fault) => Err(fault),
            };
            if let Err(fault) = made {
                self.put_off(copy, fault)?;
            }
        }
        if large {
            return self.video(goal, reader, Kind::Full, now);
        }
        let may = |s: &Sending| self.may(s, Kind::Details, now);
        for s in (self.queue).unlisted(self.place, Kind::Details, now, may)? {
            match self.data(reader, &s) {
                Ok(Some(next)) => return Ok(Some(next)),
                Ok(None) => {}
                Err(fault) => self.put_off(s.copy.id, fault)?,
            }
        }
        // An event's first picture comes a moment after the event.
        for s in self.queue.going_on(self.place)? {
            let parts = self.queue.parts(s.copy.id)?;
            if parts.iter().any(|p| p.kind == Kind::Picture) {
                continue;
            }
            match self.picture(reader, &s, &parts) {
                Ok(Some(next)) => return Ok(Some(next)),
                Ok(None) => {}
                Err(fault) => self.put_off(s.copy.id, fault)?,
            }
        }
        self.video(goal, reader, Kind::Small, now)
    }

    /// An event that can't be read for now is put off; any other fault is the place's.
    fn put_off(&mut self, copy: i64, fault: Fault) -> Result<(), Fault> {
        match fault {
            Fault::Home(_) => {
                let now = sw_ingest::wall_clock_us();
                Ok(self.queue.put_off_online(copy, now)?)
            }
            fault => Err(fault),
        }
    }

    /// Lists a file, and gives what is to be sent.
    fn list(
        &mut self,
        reader: &Reader<'_>,
        s: &Sending,
        kind: Kind,
        new: &NewPart,
        body: Vec<u8>,
    ) -> Result<Option<(Sending, Part, Vec<u8>)>, Fault> {
        let folder = match &s.copy.folder {
            Some(folder) => folder.clone(),
            None => match reader.record(&s.copy.event)? {
                Some((_, record)) => reader.home.online(&record, &s.copy.event.id),
                None => return Ok(None),
            },
        };
        let now = sw_ingest::wall_clock_us();
        let part = self.queue.list(s.copy.id, &folder, kind, new, now)?;
        let mut s = s.clone();
        s.copy.folder.get_or_insert(folder);
        Ok(Some((s, part, body)))
    }

    /// An event's first data; and once its whole video is listed, its best picture and its last data.
    fn data(
        &mut self,
        reader: &Reader<'_>,
        s: &Sending,
    ) -> Result<Option<(Sending, Part, Vec<u8>)>, Fault> {
        let Some((store, record)) = reader.record(&s.copy.event)? else {
            self.gone(reader.home, s)?;
            return Ok(None);
        };
        let parts = self.queue.parts(s.copy.id)?;
        let last = s.data == 1;
        // The picture first: it is small, and tells the most.
        if let Some(next) = self.picture(reader, s, &parts)? {
            return Ok(Some(next));
        }
        if last && parts.iter().any(|p| p.lost) && !parts.iter().any(is_video) {
            self.queue.missed(s.copy.id, sw_ingest::wall_clock_us())?;
            return Ok(None);
        }
        let body = details(reader, &store, &record, s, &parts, last)?;
        let new = NewPart {
            ending: ".json".into(),
            ..Default::default()
        };
        let next = self.list(reader, s, Kind::Details, &new, body)?;
        self.queue
            .listed(s.copy.id, Kind::Details, if last { 2 } else { 1 })?;
        Ok(next)
    }

    /// The event's best picture, or what was seen in it, when that one isn't listed yet.
    fn picture(
        &mut self,
        reader: &Reader<'_>,
        s: &Sending,
        parts: &[Part],
    ) -> Result<Option<(Sending, Part, Vec<u8>)>, Fault> {
        let Some((store, record)) = reader.record(&s.copy.event)? else {
            return Ok(None);
        };
        let Some(snapshot) = record.row.snapshot else {
            return Ok(None);
        };
        let tag = snapshot.to_string();
        for (name, image) in source::images(&store, snapshot)? {
            let kind = match name {
                "picture" => Kind::Picture,
                _ => Kind::CloseUp,
            };
            if parts.iter().any(|p| p.kind == kind && p.tag == tag) {
                continue;
            }
            let new = NewPart {
                ending: source::ending(&image).into(),
                tag,
                ..Default::default()
            };
            return self.list(reader, s, kind, &new, image.bytes.to_vec());
        }
        Ok(None)
    }

    /// The next part of small or full video of the first event that has one.
    fn video(
        &mut self,
        goal: &Goal,
        reader: &Reader<'_>,
        kind: Kind,
        now_us: i64,
    ) -> Result<Option<(Sending, Part, Vec<u8>)>, Fault> {
        let may = |s: &Sending| self.may(s, kind, now_us);
        for s in self.queue.unlisted(self.place, kind, now_us, may)? {
            let mut parts = self.queue.parts(s.copy.id)?;
            if kind == Kind::Full && !goal.full {
                // Only the small video is wanted, where there is one.
                let small = parts.iter().any(|p| p.kind == Kind::Small && !p.lost);
                if small {
                    self.queue.listed(s.copy.id, kind, 1)?;
                }
                if small || !s.small {
                    continue;
                }
            }
            parts.retain(|p| p.kind == kind);
            match cut(reader, &s, kind, &parts, now_us) {
                Ok(Cut::Part(new, body)) => return self.list(reader, &s, kind, &new, body),
                Ok(Cut::Lost(new)) => {
                    // What comes after it is cut at the next look.
                    self.lose(reader, &s, kind, &new)?;
                }
                Ok(Cut::Later) => {}
                Ok(Cut::Whole) => self.queue.listed(s.copy.id, kind, 1)?,
                Err(fault) => self.put_off(s.copy.id, fault)?,
            }
        }
        Ok(None)
    }

    /// A listed file made again; `None` when it can't be any more.
    fn again(
        &mut self,
        reader: &Reader<'_>,
        s: &Sending,
        part: &Part,
    ) -> Result<Option<Vec<u8>>, Fault> {
        let stream = match part.kind {
            Kind::Small => StreamKind::Sub,
            Kind::Full => StreamKind::Main,
            _ => {
                let Some((store, record)) = reader.record(&s.copy.event)? else {
                    return Ok(None);
                };
                if part.kind == Kind::Details {
                    let parts = self.queue.parts(s.copy.id)?;
                    return details(reader, &store, &record, s, &parts, s.data == 2).map(Some);
                }
                let snapshot = part.tag.parse().map_err(unread)?;
                let image = source::images(&store, snapshot)?
                    .into_iter()
                    .find(|(name, _)| *name == part.kind.name());
                return Ok(image.map(|(_, image)| image.bytes.to_vec()));
            }
        };
        let Some(camera) = reader.home.camera(&s.copy.event.camera) else {
            return Ok(None);
        };
        let key = StreamKey::new(&camera.archive, stream).map_err(unread)?;
        let (archives, away) = reader.archives()?;
        let (start, end) = (part.start_us, part.end_us);
        let Some((archive, _)) = best(&archives, &key, start, end)? else {
            return match away {
                true => Err(Fault::Home("a recordings disk is away".into())),
                false => Ok(None),
            };
        };
        // Its beginning may be deleted here since it was listed: the rest goes, and what is missing is noted once.
        if !away && let Some(end_us) = lost_until(&archives, &key, start, end, false)? {
            let parts = self.queue.parts(s.copy.id)?;
            let noted = |p: &Part| p.lost && p.kind == part.kind && p.start_us == start;
            if !parts.iter().any(noted) {
                let new = NewPart {
                    ending: ".mp4".into(),
                    start_us: start,
                    end_us,
                    ..Default::default()
                };
                self.lose(reader, s, part.kind, &new)?;
            }
        }
        match export(archive, &key, start, end) {
            Ok(export) => {
                let (zero_us, span) = (part.zero_us, (start, end));
                let part = SoundPart {
                    zero_us,
                    from_us: start,
                    until_us: end,
                };
                let whole = with_sound(reader, archive, &key, span, export, part);
                let whole = whole.map_err(unread)?;
                if let Some(body) = read(whole, zero_us, self.watched)? {
                    return Ok(Some(body));
                }
                let bare = self::export(archive, &key, start, end).map_err(unread)?;
                read(bare, zero_us, self.watched)
            }
            Err(sw_store::Error::RangeGap | sw_store::Error::Pruned) => Ok(None),
            Err(e) => Err(unread(e)),
        }
    }
}

/// Since when there is footage of each camera on the disks that answer.
fn oldest(reader: &Reader<'_>) -> Result<Oldest, Fault> {
    let (archives, _) = reader.archives()?;
    let mut oldest = Oldest::new();
    for (id, camera) in reader.home.cameras() {
        let mut from = [None, None];
        for (from, stream) in from.iter_mut().zip([StreamKind::Sub, StreamKind::Main]) {
            let key = StreamKey::new(&camera.archive, stream).map_err(unread)?;
            for archive in &archives {
                let footage = archive.footage(&key, i64::MAX).map_err(unread)?;
                let begins = footage.map(|f| f.earliest_us);
                *from = [*from, begins].into_iter().flatten().min();
            }
        }
        oldest.insert(id.clone(), from);
    }
    Ok(oldest)
}

/// Whether a file of an event is video that was made.
fn is_video(part: &Part) -> bool {
    matches!(part.kind, Kind::Small | Kind::Full) && !part.lost
}

/// The process ended, or was given up.
fn lost(e: io::Error) -> Fault {
    match e.kind() {
        io::ErrorKind::TimedOut => Fault::NotAnswering,
        _ => Fault::Disk(e),
    }
}

/// The archive that has the most of a stretch, with how much that is.
fn best<'r>(
    archives: &'r [ArchiveReader],
    key: &StreamKey,
    start_us: i64,
    end_us: i64,
) -> Result<Option<(&'r ArchiveReader, i64)>, Fault> {
    let mut best = None;
    for archive in archives {
        let there = archive.coverage(key, start_us, end_us).map_err(unread)?;
        let there: i64 = there.iter().map(|(from, to)| to - from).sum();
        if there > best.map_or(0, |(_, most)| most) {
            best = Some((archive, there));
        }
    }
    Ok(best)
}

fn export(
    archive: &ArchiveReader,
    key: &StreamKey,
    start_us: i64,
    end_us: i64,
) -> sw_store::Result<ExportStream> {
    archive
        .bind(key, start_us, end_us)?
        .export_skipping_gaps(source::LIMITS)
}

/// A stretch of an event's video with its sound, or without where there is none or anything is wrong with it. `part` says
/// where it belongs.
fn with_sound(
    reader: &Reader<'_>,
    archive: &ArchiveReader,
    key: &StreamKey,
    (from, to): (i64, i64),
    export: ExportStream,
    mut part: SoundPart,
) -> sw_store::Result<ExportStream> {
    if !reader.home.sound {
        return Ok(export);
    }
    part.from_us = part.from_us.min(export.start_us);
    match export.with_sound(source::LIMITS, SoundFit::Part(part)) {
        // The process that sends would end at a longer one.
        Ok(export) if export.content_length <= LARGEST as u64 || export.sound().is_none() => {
            Ok(export)
        }
        _ => self::export(archive, key, from, to),
    }
}

/// A part's bytes, with its times counted from where the event's video begins. None when its sound turned out not to fit
/// to the next part's.
fn read(
    mut export: ExportStream,
    zero_us: i64,
    watched: &Watched,
) -> Result<Option<Vec<u8>>, Fault> {
    let later = export.start_us - zero_us;
    let mut body = Vec::with_capacity(usize::try_from(export.content_length).unwrap_or(0));
    while let Some(chunk) = export.next_chunk().map_err(unread)? {
        if watched.stopped() {
            return Err(Fault::Stopped);
        }
        body.extend_from_slice(&chunk);
    }
    watched.beat();
    if !export.sound_fits() {
        return Ok(None);
    }
    mp4::shift(&mut body, later).map_err(unread)?;
    Ok(Some(body))
}

/// Up to when a camera's sound is in, while it gives any: its last is then no older than this takes at most.
fn heard_until(ranges: &[(i64, i64)], now_us: i64) -> Option<i64> {
    let until = ranges.last().map(|(_, end)| *end)?;
    (until > now_us - SETTLE_US).then_some(until)
}

/// The next stretch of an event's video after `before`, its parts so far. While the event goes on, the first is all there is
/// and each other one ends at the camera's newest whole picture. The first one then ends between two of those, and the
/// second sends that stretch again from its beginning, so every part plays by itself.
fn cut(
    reader: &Reader<'_>,
    s: &Sending,
    kind: Kind,
    before: &[Part],
    now_us: i64,
) -> Result<Cut, Fault> {
    let event = &s.copy.event;
    let Some(camera) = reader.home.camera(&event.camera) else {
        return Ok(Cut::Whole);
    };
    let stream = match kind {
        Kind::Full => StreamKind::Main,
        _ => StreamKind::Sub,
    };
    let key = StreamKey::new(&camera.archive, stream).map_err(unread)?;
    let ends = if s.open { now_us } else { event.end_us };
    let sent_to = before.iter().map(|p| p.end_us).max();
    let mut from = sent_to.unwrap_or(event.start_us);
    let nothing = || if s.open { Cut::Later } else { Cut::Whole };
    if from >= ends {
        return Ok(nothing());
    }
    let (archives, away) = reader.archives()?;
    let there = best(&archives, &key, event.start_us, ends)?;
    if !s.open && away {
        let covered = there.map_or(0, |(_, us)| us);
        if !whole(covered, event) {
            return Err(Fault::Home("a recordings disk is away".into()));
        }
    }
    if !s.open
        && let Some(end_us) = lost_until(&archives, &key, from, ends, before.is_empty())?
    {
        return Ok(Cut::Lost(NewPart {
            ending: ".mp4".into(),
            start_us: from,
            end_us,
            ..Default::default()
        }));
    }
    let Some((archive, _)) = there else {
        return Ok(nothing());
    };
    let late = !s.open && now_us > ends + SETTLE_US;
    // Without an answer the pictures go alone. What was over long ago has all there is.
    let comes = reader.home.sound && camera.records_sound && !late;
    let heard = match comes {
        true => archive.sound_coverage(&key, now_us - SETTLE_US, i64::MAX, SETTLE_US),
        false => Ok(vec![]),
    };
    let heard = heard_until(&heard.unwrap_or_default(), now_us);
    if comes
        && heard.is_none()
        && before.is_empty()
        && now_us < event.start_us + SETTLE_US
        && archive
            .sound_before(&key, event.start_us)
            .unwrap_or_default()
    {
        // The first sound comes a moment after its pictures, and a part without would be a film of its own.
        return Ok(Cut::Later);
    }
    let newest = |at| archive.keyframe_before(&key, at).map_err(unread);
    // Whether the event's last pictures are in.
    let settled = !s.open
        && (late
            || archive
                .coverage(&key, ends, ends.saturating_add(SETTLE_US))
                .map_err(unread)?
                .iter()
                .any(|(from, _)| *from <= ends)
                && heard.is_none_or(|until| until >= ends));
    // What there may be a part of now.
    let there_to = match heard {
        Some(until) if !settled => until.min(ends),
        _ => ends,
    };
    if from >= there_to {
        return Ok(Cut::Later);
    }
    let mut to = there_to;
    if !settled && !before.is_empty() {
        match newest(now_us.min(there_to))? {
            Some(whole) if whole.wall_us > from + APART_US => to = whole.wall_us,
            _ => return Ok(Cut::Later),
        }
    }
    let made = before.iter().find(|p| !p.lost);
    // What comes next begins where the pictures end when that was all there was.
    let part_of = |export: &ExportStream, from: i64, to: i64| SoundPart {
        zero_us: made.map_or(export.start_us, |p| p.zero_us),
        from_us: from,
        until_us: match to == there_to && !settled {
            true => export.end_us,
            false => to,
        },
    };
    // The pictures, and their sound with them unless they are too many already.
    let filled = |from: i64, to: i64, shorter: i32| {
        let pictures = export(archive, &key, from, to)?;
        let part = part_of(&pictures, from, to);
        if pictures.content_length > PART && shorter < SHORTER {
            return Ok((pictures, part));
        }
        let whole = with_sound(reader, archive, &key, (from, to), pictures, part)?;
        Ok((whole, part))
    };
    let mut shorter = 0;
    let (found, part) = loop {
        match filled(from, to, shorter) {
            Ok((export, part)) if export.content_length > PART && shorter < SHORTER => {
                shorter += 1;
                let share = PART as f64 / export.content_length as f64;
                let guess = from + ((to - from) as f64 * share) as i64;
                let end = match newest(guess)? {
                    Some(whole) if whole.wall_us > from + APART_US / 2 => Some(whole.wall_us),
                    // The camera's next one, however far it is.
                    _ => next_whole(archive, &key, from + APART_US / 2, to)?,
                };
                match end {
                    Some(end) if end < to => to = end,
                    _ if export.sound().is_some() => break (export, part),
                    // It doesn't get any shorter, so now with its sound.
                    _ => shorter = SHORTER,
                }
            }
            Ok(found) => break found,
            Err(sw_store::Error::FormatChange { at_us }) if at_us > from && at_us < to => {
                to = at_us;
            }
            Err(sw_store::Error::RangeGap) if to < there_to => (from, to) = (to, there_to),
            Err(sw_store::Error::RangeGap) if settled => return Ok(Cut::Whole),
            Err(sw_store::Error::RangeGap) => return Ok(Cut::Later),
            Err(e) => return Err(unread(e)),
        }
    };
    let first = before.is_empty();
    if first && !settled && found.end_us - found.start_us < FIRST_US {
        return Ok(Cut::Later);
    }
    let new = NewPart {
        ending: ".mp4".into(),
        start_us: from,
        end_us: part.until_us,
        zero_us: part.zero_us,
        tag: String::new(),
    };
    let body = match read(found, part.zero_us, reader.watched)? {
        Some(body) => body,
        None => {
            let bare = export(archive, &key, from, to).map_err(unread)?;
            let body = read(bare, part.zero_us, reader.watched)?;
            body.ok_or_else(|| unread("the pictures alone have sound"))?
        }
    };
    Ok(Cut::Part(new, body))
}

/// The first whole picture from `from_us` on, before `to_us`.
fn next_whole(
    archive: &ArchiveReader,
    key: &StreamKey,
    from_us: i64,
    to_us: i64,
) -> Result<Option<i64>, Fault> {
    if from_us >= to_us {
        return Ok(None);
    }
    let range = archive.bind(key, from_us, to_us).map_err(unread)?;
    let start = sw_store::Position {
        wall_us: from_us,
        sequence: 0,
    };
    let next = range.directional_key(start, true, true).map_err(unread)?;
    Ok(next.map(|p| p.wall_us))
}

/// Where the footage from `from_us` on begins, when what was before that is deleted here already. A stream that was never
/// recorded lost nothing, and the moments before a recording's first picture don't count.
fn lost_until(
    archives: &[ArchiveReader],
    key: &StreamKey,
    from_us: i64,
    ends_us: i64,
    first: bool,
) -> Result<Option<i64>, Fault> {
    let mut earliest: Option<i64> = None;
    for archive in archives {
        let footage = archive.footage(key, ends_us).map_err(unread)?;
        if let Some(footage) = footage {
            let begins = footage.earliest_us;
            earliest = Some(earliest.map_or(begins, |e| e.min(begins)));
        }
    }
    let begins = match earliest {
        Some(begins) => begins,
        None if first => return Ok(None),
        None => i64::MAX,
    };
    Ok((begins.saturating_sub(from_us) > source::EDGES_US).then_some(begins.min(ends_us)))
}

/// An event's data, with the video that is listed. `complete` with the last, unless some of the video was lost.
fn details(
    reader: &Reader<'_>,
    store: &StoreReader,
    record: &sw_analysis_store::IncidentRecord,
    s: &Sending,
    parts: &[Part],
    last: bool,
) -> Result<Vec<u8>, Fault> {
    let complete = last && !parts.iter().any(|p| p.lost);
    let camera = reader.home.camera(&s.copy.event.camera);
    let camera = camera.map_or("", |c| c.name.as_str());
    let mut details = reader.details(camera, record, store)?;
    let mut video: BTreeMap<Kind, (i64, i64, usize)> = BTreeMap::new();
    for part in parts.iter().filter(|p| is_video(p)) {
        let v = video
            .entry(part.kind)
            .or_insert((part.start_us, part.end_us, 0));
        *v = (v.0.min(part.start_us), v.1.max(part.end_us), v.2 + 1);
    }
    let video: Vec<Value> = video
        .iter()
        .map(|(kind, (start, end, parts))| {
            json!({"quality": kind.name(), "start_us": start, "end_us": end, "parts": parts})
        })
        .collect();
    details["video"] = video.into();
    details["complete"] = complete.into();
    if record.row.end_us.is_none() {
        details["ended"] = Value::Null;
    }
    serde_json::to_vec_pretty(&details).map_err(unread)
}

/// Tries a store out for the API, with how fast the line is, in a process of its own. One at a time.
pub fn try_store(
    shared: &super::Shared,
    target: Target,
) -> sw_control::Result<Result<sw_backup::online::Check, Fault>> {
    /// Whom that process is for: no place's ID.
    const TEST: &str = "test";
    const WAIT: Duration = Duration::from_secs(90);
    let _one = lock(&shared.testing);
    let until = Instant::now() + WAIT;
    let mut link = Helper::start(&shared.left, TEST, &[ONLINE], || Instant::now() < until)
        .map_err(|_| sw_control::Error::Unavailable)?;
    let ask = || -> io::Result<Result<sw_backup::online::Check, Fault>> {
        helper::send(
            &mut link,
            &Ask::Open {
                target,
                locks_to: None,
                limit_bps: 0,
            },
        )?;
        helper::send(&mut link, &Ask::Check { speed: true })?;
        loop {
            if let Say::Checked(check) = helper::receive(&mut link)? {
                return Ok(check.map_err(Fault::from));
            }
        }
    };
    Ok(ask().unwrap_or_else(|e| {
        Err(match e.kind() {
            io::ErrorKind::TimedOut => Fault::Timeout,
            _ => Fault::Disk(e),
        })
    }))
}

#[cfg(test)]
#[path = "online/tests.rs"]
mod tests;
