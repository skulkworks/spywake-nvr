//! Which picture is embedded next, and when.
//!
//! There is no queue: the store is asked for the newest event whose picture has no vectors, so new events, a restart and
//! old events are one question. Time, the model and whether the detector has room are handed in.
use crate::background::{Turn as Leave, wait};
use std::time::Duration;
use sw_analysis_store::{Missing, Place, SearchStore, StoreError, StoreReader};
use sw_cadence::GiveWay;
use sw_vision::{Pictures, Rgb};
use uuid::Uuid;

/// The most pictures the model is given in a second. Detection never waits longer than one of them takes.
pub const PER_SECOND: u32 = 5;
/// How often new events are looked for, and how far back that looks.
const RECENT_EVERY: Duration = Duration::from_secs(1);
const RECENT_US: i64 = 24 * 3600 * 1_000_000;
/// Between two looks over events that turned out to be done.
const LOOK: Duration = Duration::from_millis(20);
/// How soon the picture drive is tried again.
const AWAY: Duration = Duration::from_secs(30);
/// All events are gone over again this often: one may have got a new picture days after it began.
const AGAIN: Duration = Duration::from_secs(6 * 3600);
/// A finished model with more events than this to go is filling again: search was off for a while, say.
const FEW: u64 = 100;
/// The width of the stored still the cuts are made from.
const STILL: u16 = 640;

/// Asks for leave to give the model one picture ([`crate::background`]).
pub type Ask<'a> = &'a dyn Fn() -> Result<Leave, GiveWay>;

/// A model to embed with.
pub struct Model {
    /// Its number in the store.
    pub id: i64,
    /// The side of the square it takes, in pixels.
    pub side: usize,
    /// Its picture half.
    pub pictures: Box<dyn Pictures>,
}

/// What a turn did.
#[derive(Debug, PartialEq, Eq)]
pub enum Turn {
    /// Gave the model a picture.
    Ran,
    /// Nothing to do for so long.
    Wait(Duration),
    /// The model being filled has gone through every event for the first time.
    Finished,
}

/// How far a model is with new events.
struct Recent {
    model: Model,
    from: Place,
    at: Duration,
}

/// The walk over all events with the model being filled, from the newest back.
struct Walk {
    at: Place,
    /// It goes over events a finished model has mostly done, so nobody is told of it.
    quiet: bool,
    /// Finished: when to begin again.
    again: Option<Duration>,
    /// The model never got to the end before.
    first: bool,
    /// Events from days ago were added since it began.
    added: bool,
}

/// An event being embedded.
struct Job {
    model: usize,
    event: Missing,
    /// The pictures still to do, the next one last.
    left: Vec<Rgb>,
    done: Vec<Vec<i8>>,
    /// Where the walk goes on from, if it found the event.
    walk: Option<Place>,
}

/// Fills in vectors, one picture a turn.
pub struct Worker {
    store: SearchStore,
    reader: StoreReader,
    models: Vec<Recent>,
    walk: Walk,
    job: Option<Job>,
    next_run: Duration,
    /// The event the model last failed on.
    failed: Option<Uuid>,
}

impl Worker {
    /// A worker for `model`, which has gone through every event before if it is `complete`. `beside` is the model
    /// searches still go by while `model` is new: it gets new events only.
    pub fn new(
        store: SearchStore,
        reader: StoreReader,
        model: Model,
        complete: bool,
        beside: Option<Model>,
        now_us: i64,
    ) -> Result<Worker, StoreError> {
        let quiet = complete && store.waiting(model.id, Place::NEWEST, now_us)? <= FEW;
        let models = beside.into_iter().chain([model]);
        let models = models.map(|model| Recent {
            model,
            from: Place::NEWEST,
            at: Duration::ZERO,
        });
        Ok(Worker {
            store,
            reader,
            models: models.collect(),
            walk: Walk {
                at: Place::NEWEST,
                quiet,
                again: None,
                first: !complete,
                added: false,
            },
            job: None,
            next_run: Duration::ZERO,
            failed: None,
        })
    }

    /// While the model is being filled: every event from this time on is done.
    pub fn filled_from(&self, now_us: i64) -> Option<i64> {
        let filling = !self.walk.quiet && self.walk.again.is_none();
        filling.then(|| self.walk.at.start_us.min(now_us))
    }

    /// Events were added that are older than those a turn looks for: goes over them all again, after this time when it is
    /// still at the first.
    pub fn added(&mut self) {
        if self.walk.quiet {
            (self.walk.at, self.walk.again) = (Place::NEWEST, None);
        } else {
            self.walk.added = true;
        }
    }

    /// How many events still need vectors of the model numbered `model`.
    pub fn waiting(&self, model: i64, now_us: i64) -> Result<u64, StoreError> {
        self.store.waiting(model, Place::NEWEST, now_us)
    }

    /// Goes one step on: `up` is a clock that only goes forward, and `ask` says whether detection has room now.
    pub fn turn(&mut self, now_us: i64, up: Duration, ask: Ask<'_>) -> anyhow::Result<Turn> {
        if up < self.next_run {
            return Ok(Turn::Wait(self.next_run - up));
        }
        let mut leave = match ask() {
            Ok(leave) => Some(leave),
            Err(why) => return Ok(Turn::Wait(wait(why))),
        };
        if self.job.is_none() {
            // Reading the pictures takes a few milliseconds, and nobody waits for that.
            leave = None;
            match self.find(now_us, up) {
                Ok(None) => {}
                Ok(Some(turn)) => return Ok(turn),
                Err(StoreError::ImageVolumeAway(_)) => return Ok(Turn::Wait(AWAY)),
                Err(error) => return Err(error.into()),
            }
        }
        let Some(mut job) = self.job.take() else {
            return Ok(Turn::Wait(LOOK));
        };
        let mut ran = false;
        if let Some(picture) = job.left.pop() {
            let _leave = match leave.map_or_else(ask, Ok) {
                Ok(leave) => leave,
                Err(why) => {
                    job.left.push(picture);
                    self.job = Some(job);
                    return Ok(Turn::Wait(wait(why)));
                }
            };
            self.next_run = up + Duration::from_secs(1) / PER_SECOND;
            match self.models[job.model].model.pictures.vector(&picture) {
                Ok(vector) => job.done.push(sw_vision::small(&vector)),
                // Twice on the same event: that picture is left out, so it can't hold up the others for good.
                Err(_) if self.failed == Some(job.event.uuid) => {
                    job.left.clear();
                    job.done.clear();
                }
                Err(error) => {
                    self.failed = Some(job.event.uuid);
                    return Err(anyhow::anyhow!("the search model failed: {error}"));
                }
            }
            ran = true;
        }
        if !job.left.is_empty() {
            self.job = Some(job);
            return Ok(Turn::Ran);
        }
        let id = self.models[job.model].model.id;
        self.store.put(&job.event, id, &job.done)?;
        if let Some(place) = job.walk {
            self.walk.at = place;
        }
        Ok(if ran { Turn::Ran } else { Turn::Wait(LOOK) })
    }

    /// The event the model last failed on, for the worker that takes over from this one.
    pub fn failed_on(&self) -> Option<Uuid> {
        self.failed
    }

    /// Goes on from a worker that failed on `event`.
    pub fn after(&mut self, event: Option<Uuid>) {
        self.failed = event;
    }

    /// Looks for the next event and reads its pictures. `None`: there is a job now.
    fn find(&mut self, now_us: i64, up: Duration) -> Result<Option<Turn>, StoreError> {
        for n in 0..self.models.len() {
            let recent = &mut self.models[n];
            if up < recent.at {
                continue;
            }
            recent.at = up + RECENT_EVERY;
            let floor = now_us.saturating_sub(RECENT_US);
            let step = self
                .store
                .next(recent.model.id, recent.from, floor, now_us)?;
            let over = step.end || step.missing.is_some();
            recent.from = if over { Place::NEWEST } else { step.at };
            if let Some(event) = step.missing {
                self.job = Some(self.begin(n, event, None)?);
                return Ok(None);
            }
        }
        // The next look for new events.
        let next = self.models.iter().map(|r| r.at).min().unwrap_or(up);
        let rest = next.saturating_sub(up).max(LOOK);
        if let Some(again) = self.walk.again {
            if up < again {
                return Ok(Some(Turn::Wait(rest)));
            }
            self.walk.again = None;
            self.walk.at = Place::NEWEST;
        }
        let last = self.models.len() - 1;
        let id = self.models[last].model.id;
        let step = self.store.next(id, self.walk.at, i64::MIN, now_us)?;
        if let Some(event) = step.missing {
            self.job = Some(self.begin(last, event, Some(step.at))?);
            return Ok(None);
        }
        self.walk.at = step.at;
        if !step.end {
            return Ok(Some(Turn::Wait(LOOK)));
        }
        let added = std::mem::take(&mut self.walk.added);
        self.walk.again = Some(if added { up } else { up + AGAIN });
        self.walk.quiet = true;
        if std::mem::take(&mut self.walk.first) {
            self.store.set_complete(id)?;
            return Ok(Some(Turn::Finished));
        }
        Ok(Some(Turn::Wait(rest)))
    }

    fn begin(&self, model: usize, event: Missing, walk: Option<Place>) -> Result<Job, StoreError> {
        let mut left = pictures(&self.reader, &event, self.models[model].model.side)?;
        left.reverse();
        Ok(Job {
            model,
            event,
            left,
            done: vec![],
            walk,
        })
    }
}

/// A box of a snapshot's stored list.
#[derive(serde::Deserialize)]
struct Boxed {
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    /// Not in the oldest lists, where every box counts.
    #[serde(default = "yes")]
    active: bool,
}

fn yes() -> bool {
    true
}

/// What the model is given of an event: the crop of its subject, or the whole picture without one, and for objects each
/// one's own cut. None when its picture can't be read.
fn pictures(reader: &StoreReader, event: &Missing, side: usize) -> Result<Vec<Rgb>, StoreError> {
    let read = |image: Result<Option<sw_analysis_store::StoredImage>, StoreError>| match image {
        Ok(image) => Ok(image.and_then(|i| Rgb::from_webp(&i.bytes).ok())),
        // The drive is there, and this picture isn't readable on it.
        Err(StoreError::Io(_)) => Ok(None),
        Err(error) => Err(error),
    };
    let crop = read(reader.snapshot_subject_image(event.picture))?;
    let objects = reader
        .incident(event.uuid)?
        .is_some_and(|e| e.row.kind == "object");
    let whole = match (&crop, objects) {
        (Some(_), false) => None,
        _ => read(reader.snapshot_image(event.picture, Some(STILL)))?,
    };
    let Some(first) = crop.as_ref().or(whole.as_ref()) else {
        return Ok(vec![]);
    };
    let mut out = vec![first.squashed(side)];
    if let Some(whole) = whole.as_ref().filter(|_| objects) {
        let boxes = reader.snapshot_boxes(event.picture)?.unwrap_or_default();
        let boxes: Vec<Boxed> = serde_json::from_str(&boxes).unwrap_or_default();
        let fraction = |v: u16| f64::from(v) / f64::from(u16::MAX);
        let boxes: Vec<[f64; 4]> = boxes
            .iter()
            .filter(|b| b.active)
            .map(|b| [b.x, b.y, b.width, b.height].map(fraction))
            .collect();
        let cuts = sw_vision::object_cuts(&boxes, whole.width(), whole.height());
        out.extend(cuts.into_iter().map(|cut| whole.cut(cut, side)));
    }
    Ok(out)
}
