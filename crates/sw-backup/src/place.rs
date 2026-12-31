//! A place's turns: open its folder, clear what is past its time, and copy the newest event that waits.
use crate::{Copy, Fault, Files, Folder, Queue, folder::Chosen, queue::Made};
use std::time::Duration;

/// Room left on the disk beside a copy: 256 MB, or a fiftieth of a small disk.
const ROOM: u64 = 256 << 20;
/// The most old copies cleared in one turn, so new events don't wait for them.
const CLEAR: usize = 20;
const DAY_US: i64 = 86_400_000_000;

/// How long to wait after `tries` failures in a row: 10 s, then twice as long each time up to 5 minutes.
pub fn pause(tries: u32) -> Duration {
    Duration::from_secs((10u64 << tries.saturating_sub(1).min(5)).min(300))
}

/// Writes an event's files.
pub type Write<'a> = Box<dyn FnOnce(&mut dyn Files) -> Result<(), Fault> + 'a>;

/// An event ready to be copied.
pub struct Prepared<'a> {
    /// About how much it comes to.
    pub bytes: u64,
    /// The day's folder.
    pub day: String,
    /// The event's folder in it.
    pub name: String,
    /// Writes its files, `details.json` last.
    pub write: Write<'a>,
}

/// What a [`Source`] says of an event.
pub enum Ready<'a> {
    /// It can be copied.
    Copy(Prepared<'a>),
    /// Its footage was deleted here.
    Gone,
}

/// Where events are read from.
pub trait Source {
    /// Looks an event up. Nothing is written yet.
    fn prepare(&mut self, copy: &Copy) -> Result<Ready<'_>, Fault>;
    /// Whether to stop: the place was erased or switched off, or the server stops. Asked between steps.
    fn stopped(&mut self) -> bool;
}

/// What a turn did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Turn {
    /// Something: there may be more to do at once.
    Worked,
    /// There was nothing to do.
    Idle,
}

/// What the owner set.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rules {
    /// The folder they chose.
    pub directory: String,
    /// How many days copies are kept.
    pub keep_days: u32,
    /// Whether events are copied there; clearing goes on either way.
    pub copying: bool,
    /// The IDs of the other places: their folders are never taken over.
    pub others: Vec<String>,
}

/// A place and its queue.
pub struct Place {
    id: String,
    server: String,
    queue: Queue,
    /// Whether what a stop left behind was seen to since the start.
    recovered: bool,
    /// Clearing copies didn't make room when this much was free: something else holds it, so no more are cleared.
    no_gain: Option<u64>,
    /// Free bytes at the last look.
    free: Option<u64>,
    /// When the last turn was, by the clock that only goes forward.
    last: Option<Duration>,
    /// Tests: what the disk says of its space.
    #[cfg(test)]
    space: Option<tests::Space>,
}

impl Place {
    /// The place `id` of the installation `server`.
    pub fn new(id: &str, server: &str, queue: Queue) -> Place {
        Place {
            id: id.into(),
            server: server.into(),
            queue,
            recovered: false,
            no_gain: None,
            free: None,
            last: None,
            #[cfg(test)]
            space: None,
        }
    }

    /// Its queue.
    pub fn queue(&mut self) -> &mut Queue {
        &mut self.queue
    }

    /// The disk's free bytes at the last look.
    pub fn free(&self) -> Option<u64> {
        self.free
    }

    /// Does one thing, waiting for the disk as long as it takes. `up` is a clock that only goes forward, and `apart` says
    /// whether the chosen folder is on another disk than what is copied.
    pub fn turn(
        &mut self,
        rules: &Rules,
        source: &mut dyn Source,
        now_us: i64,
        up: Duration,
        apart: &dyn Fn(&Chosen) -> bool,
    ) -> Result<Turn, Fault> {
        let result = self.work(rules, source, now_us, up, apart);
        if matches!(&result, Err(fault) if !matches!(fault, Fault::Home(_))) {
            // A copy may have been cut short, or have got its place without the server hearing of it.
            self.recovered = false;
        }
        // A disk that was pulled out answers with all sorts of errors: ask again what is the matter.
        if let Err(Fault::Disk(_)) = &result
            && !source.stopped()
            && let Err(plainer @ (Fault::NotConnected | Fault::NotAllowed)) =
                Chosen::open(&rules.directory)
        {
            return Err(plainer);
        }
        result
    }

    fn work(
        &mut self,
        rules: &Rules,
        source: &mut dyn Source,
        now_us: i64,
        up: Duration,
        apart: &dyn Fn(&Chosen) -> bool,
    ) -> Result<Turn, Fault> {
        let made = self.queue.made(&self.id)?;
        if made.is_none() && !rules.copying {
            return Ok(Turn::Idle);
        }
        let chosen = Chosen::open(&rules.directory)?;
        let folder = self.folder(&chosen, made, &rules.others, apart)?;
        if !self.recovered {
            self.recover(&folder, now_us)?;
            self.recovered = true;
        }
        self.free = self.space(&folder).map(|(free, _)| free);
        let ran = up.saturating_sub(self.last.replace(up).unwrap_or(up));
        let clock_us = self.queue.clock(&self.id, now_us, ran)?;
        let before_us = clock_us - i64::from(rules.keep_days) * DAY_US;
        if self.clear_old(&folder, before_us, now_us, source)? {
            return Ok(Turn::Worked);
        }
        if !rules.copying {
            return Ok(Turn::Idle);
        }
        let Some(copy) = self.queue.next(&self.id, now_us)? else {
            return Ok(Turn::Idle);
        };
        match self.copy(&folder, &copy, source, now_us) {
            Ok(()) => Ok(Turn::Worked),
            Err(Fault::Home(why)) => {
                folder.discard(&copy.event.id)?;
                self.queue.put_off(copy.id, now_us)?;
                Err(Fault::Home(why))
            }
            Err(Fault::Stopped) => {
                // The place may be gone from the settings: nothing half made stays behind.
                folder.discard(&copy.event.id)?;
                Err(Fault::Stopped)
            }
            Err(fault) => Err(fault),
        }
    }

    /// Free and total bytes, when the disk says: a WebDAV folder answers that it has none of either.
    fn space(&self, folder: &Folder) -> Option<(u64, u64)> {
        let space = folder.space().ok();
        #[cfg(test)]
        let space = self.space.as_ref().map(tests::Space::now).or(space);
        space.filter(|(_, total)| *total > 0)
    }

    /// The server's folder at the place, made the first time.
    fn folder(
        &mut self,
        chosen: &Chosen,
        made: Option<Made>,
        others: &[String],
        apart: &dyn Fn(&Chosen) -> bool,
    ) -> Result<Folder, Fault> {
        // The mount point without its disk: the folder there is the computer's own.
        let unmounted = chosen.on_system() && self.queue.had_disk(&self.id)?;
        if let Some(made) = made {
            return match Folder::open(chosen, &made) {
                Err(Fault::FolderGone) if unmounted || !apart(chosen) => Err(Fault::NotConnected),
                other => other,
            };
        }
        if unmounted {
            return Err(Fault::NotConnected);
        }
        if !apart(chosen) {
            return Err(Fault::SameDrive);
        }
        let queue = &self.queue;
        let made = chosen.make(&self.server, &|mark| {
            // One it made for a place that is gone since. Another place's stays that place's, whichever path leads here.
            Ok(queue.owner(mark)?.is_some_and(|o| !others.contains(&o)))
        })?;
        self.queue.set_made(&self.id, &made)?;
        Folder::open(chosen, &made)
    }

    /// Settles the copies a stop interrupted: one that got its name is there, any other is made again.
    fn recover(&mut self, folder: &Folder, now_us: i64) -> Result<(), Fault> {
        for copy in self.queue.unfinished(&self.id)? {
            let files = self.queue.files(copy.id)?;
            let placed = match &copy.folder {
                Some(at) => folder.holds(at, &files)?,
                None => false,
            };
            folder.discard(&copy.event.id)?;
            if placed {
                self.queue.stored(copy.id, now_us)?;
            } else {
                self.queue.wait(copy.id, 0)?;
            }
        }
        Ok(())
    }

    /// Clears copies past their time. Returns whether there may be more.
    fn clear_old(
        &mut self,
        folder: &Folder,
        before_us: i64,
        now_us: i64,
        source: &mut dyn Source,
    ) -> Result<bool, Fault> {
        for _ in 0..CLEAR {
            if source.stopped() {
                return Err(Fault::Stopped);
            }
            let Some(old) = self.queue.oldest(&self.id, before_us)? else {
                return Ok(false);
            };
            self.clear(folder, &old, false, now_us)?;
        }
        Ok(true)
    }

    fn clear(
        &mut self,
        folder: &Folder,
        copy: &Copy,
        early: bool,
        now_us: i64,
    ) -> Result<(), Fault> {
        if let Some(at) = &copy.folder {
            // What isn't as it was written stays, and isn't the server's any more.
            folder.remove(at, &self.queue.files(copy.id)?)?;
        }
        Ok(self.queue.cleared(copy.id, early, now_us)?)
    }

    fn copy(
        &mut self,
        folder: &Folder,
        copy: &Copy,
        source: &mut dyn Source,
        now_us: i64,
    ) -> Result<(), Fault> {
        let ready = source.prepare(copy)?;
        let prepared = match ready {
            Ready::Copy(prepared) => prepared,
            Ready::Gone => return Ok(self.queue.missed(copy.id, now_us)?),
        };
        if !self.room(folder, copy, prepared.bytes, now_us)? {
            // The disk holds only newer events: this one would be the first to go.
            return Ok(self.queue.cleared(copy.id, true, now_us)?);
        }
        self.queue.begin(copy.id, now_us)?;
        let mut draft = folder.draft(&copy.event.id)?;
        (prepared.write)(&mut draft)?;
        let queue = &mut self.queue;
        draft.place(&prepared.day, &prepared.name, |at, files| {
            Ok(queue.placing(copy.id, at, files, now_us)?)
        })?;
        self.queue.stored(copy.id, now_us)?;
        self.no_gain = None;
        Ok(())
    }

    /// Makes room for `bytes` by clearing older copies, the oldest first. `false` when only newer ones are left.
    fn room(
        &mut self,
        folder: &Folder,
        copy: &Copy,
        bytes: u64,
        now_us: i64,
    ) -> Result<bool, Fault> {
        let mut freed = 0;
        loop {
            // A disk that can't say what is free finds out by being full.
            let Some((free, total)) = self.space(folder) else {
                return Ok(true);
            };
            self.free = Some(free);
            let need = bytes + ROOM.min(total / 50);
            if free >= need {
                return Ok(true);
            }
            // Clearing gave nothing back, a snapshot holding on to the space, say: don't clear everything for nothing.
            if freed >= need || self.no_gain.is_some_and(|then| free <= then) {
                self.no_gain = Some(free);
                return Err(Fault::Full);
            }
            let Some(old) = self.queue.oldest(&self.id, copy.event.start_us)? else {
                let newer = self.queue.oldest(&self.id, i64::MAX)?.is_some();
                return if newer { Ok(false) } else { Err(Fault::Full) };
            };
            self.clear(folder, &old, true, now_us)?;
            freed += old.bytes;
        }
    }
}

#[cfg(test)]
mod tests;
