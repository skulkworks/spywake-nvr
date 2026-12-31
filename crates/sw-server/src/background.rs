//! The one rule for work that can wait and needs what the detector runs on: video checks ([`crate::checks`]) and the
//! search's pictures ([`crate::search`]). Enhance ([`crate::enhance`]), which somebody waits for, asks too, and after a moment
//! takes its turn beside the cameras ([`Room::insist`]), but never beside one of the others.
//!
//! Either takes a [`Turn`] for each picture it gives a model. There is one turn at a time in the whole server, and none
//! while the cameras need the engine ([`sw_analysis::runtime::Runtime::spare`], where the limits are written down), so a
//! live picture waits at most for one detection that had already begun. Where both want a turn they alternate, so an hour's
//! check doesn't keep new events out of the search.

use crate::analysis::live::SharedRuntime;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};
use sw_cadence::GiveWay;

/// How soon to ask again when only a live picture or the other's turn is in the way.
const MOMENT: Duration = Duration::from_millis(5);
/// How soon to ask again when the cameras need all of it.
const CAMERAS: Duration = Duration::from_secs(1);
/// For how long somebody turned down is taken to be waiting still.
const WANTS: Duration = Duration::from_millis(100);

/// Who takes turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// The search's pictures.
    Search,
    /// A video check.
    Check,
    /// A piece of a picture that is enhanced.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Enhance,
}

/// How long to wait before asking again.
pub fn wait(why: GiveWay) -> Duration {
    match why {
        GiveWay::Moment => MOMENT,
        GiveWay::Cameras => CAMERAS,
    }
}

/// What the detector runs on, as work that can wait sees it.
pub struct Room {
    runtime: SharedRuntime,
    held: AtomicBool,
    turns: Mutex<Turns>,
}

#[derive(Default)]
struct Turns {
    taken: bool,
    last: Option<Who>,
    /// Who was last turned down, and when.
    wants: Option<(Who, Instant)>,
}

/// Leave to give a model one picture; dropped when it is done.
#[derive(Default)]
pub struct Turn(Option<Arc<Room>>);

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(room) = &self.0 {
            room.lock().taken = false;
        }
    }
}

impl Room {
    /// The room beside the detection of `runtime`.
    pub fn new(runtime: SharedRuntime) -> Arc<Room> {
        Arc::new(Room {
            runtime,
            held: AtomicBool::new(false),
            turns: Mutex::default(),
        })
    }

    /// Whether to leave the engine alone whatever the cameras do: it is being timed, or another model is tried out.
    pub fn hold(&self, held: bool) {
        self.held.store(held, Ordering::Release);
    }

    fn lock(&self) -> MutexGuard<'_, Turns> {
        self.turns.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the cameras leave room now. Never waits itself: while the runtime is being started or changed there is none.
    fn spare(&self) -> Result<(), GiveWay> {
        if self.held.load(Ordering::Acquire) {
            return Err(GiveWay::Cameras);
        }
        let guard = match self.runtime.try_read() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(GiveWay::Moment),
        };
        guard.as_ref().map_or(Ok(()), |runtime| runtime.spare())
    }

    /// A turn for one picture, or why there is none now.
    pub fn turn(self: &Arc<Self>, who: Who) -> Result<Turn, GiveWay> {
        let mut turns = self.lock();
        let others = turns
            .wants
            .is_some_and(|(other, at)| other != who && at.elapsed() < WANTS);
        let may = match self.spare() {
            // Before whose turn it is: who hears this asks again in a second, not in a moment.
            Err(GiveWay::Cameras) => Err(GiveWay::Cameras),
            _ if turns.taken || others && turns.last == Some(who) => Err(GiveWay::Moment),
            spare => spare,
        };
        if let Err(why) = may {
            // Someone else's want isn't overwritten while it is fresh: theirs is the next turn.
            if !others {
                turns.wants = Some((who, Instant::now()));
            }
            return Err(why);
        }
        if turns.wants.is_some_and(|(wanted, _)| wanted == who) {
            turns.wants = None;
        }
        (turns.taken, turns.last) = (true, Some(who));
        Ok(Turn(Some(self.clone())))
    }

    /// A turn although the cameras leave no room, for work somebody waits for; none while another has the turn, and the next
    /// is this one's then.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn insist(self: &Arc<Self>, who: Who) -> Option<Turn> {
        let mut turns = self.lock();
        if turns.taken {
            turns.wants = Some((who, Instant::now()));
            return None;
        }
        if turns.wants.is_some_and(|(wanted, _)| wanted == who) {
            turns.wants = None;
        }
        (turns.taken, turns.last) = (true, Some(who));
        Some(Turn(Some(self.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_turn_at_a_time_and_nobody_is_kept_out() {
        let room = Room::new(SharedRuntime::default());
        let check = room.turn(Who::Check).ok().unwrap();
        assert_eq!(room.turn(Who::Search).err(), Some(GiveWay::Moment));
        drop(check);
        // The search was turned down: the next is its own, however soon the check asks.
        assert_eq!(room.turn(Who::Check).err(), Some(GiveWay::Moment));
        drop(room.turn(Who::Search).ok().unwrap());
        drop(room.turn(Who::Check).ok().unwrap());
        // Nobody else asks: turn after turn.
        std::thread::sleep(WANTS);
        for _ in 0..3 {
            drop(room.turn(Who::Check).ok().unwrap());
        }
        room.hold(true);
        assert_eq!(room.turn(Who::Search).err(), Some(GiveWay::Cameras));
        assert_eq!(room.turn(Who::Check).err(), Some(GiveWay::Cameras));
    }

    #[test]
    fn who_insists_goes_beside_the_cameras_and_never_beside_another_turn() {
        let room = Room::new(SharedRuntime::default());
        let search = room.turn(Who::Search).ok().unwrap();
        assert!(room.insist(Who::Enhance).is_none());
        drop(search);
        // The next turn is its own.
        assert_eq!(room.turn(Who::Search).err(), Some(GiveWay::Moment));
        room.hold(true);
        assert_eq!(room.turn(Who::Enhance).err(), Some(GiveWay::Cameras));
        let piece = room.insist(Who::Enhance).unwrap();
        room.hold(false);
        assert_eq!(room.turn(Who::Search).err(), Some(GiveWay::Moment));
        drop(piece);
        drop(room.turn(Who::Search).ok().unwrap());
    }
}
