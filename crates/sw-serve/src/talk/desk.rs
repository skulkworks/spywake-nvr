//! Who talks through which camera: one at a time.
use super::Cut;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use sw_api::Id;
use sw_ingest::{Monitor, State};
use tokio::{sync::oneshot, task::JoinHandle, time::Instant};

/// Somebody who talked there within this time needs no new tone.
const TONE_AGAIN: Duration = Duration::from_secs(60);
/// So many talks in a row that broke the recording turn the speaker off.
const BROKE: u32 = 2;

/// The cameras somebody talks or talked through since the server started.
#[derive(Default)]
pub(crate) struct Desk(Mutex<BTreeMap<Id, Place>>);

#[derive(Default)]
struct Place {
    /// Who talks now.
    talker: Option<String>,
    /// When somebody last did.
    spoken: Option<Instant>,
    /// The connection of the talk before, while it still ends.
    tail: Option<Tail>,
    /// Talks in a row that broke the recording.
    broke: u32,
}

/// What is left to do for a camera once its talk is over: the last words, and hanging up.
pub(super) struct Tail {
    cut: oneshot::Sender<()>,
    done: JoinHandle<()>,
}
impl Tail {
    pub(super) fn new<F: Future<Output = ()> + Send + 'static>(
        work: impl FnOnce(Cut) -> F,
    ) -> Self {
        let (cut, receiver) = oneshot::channel();
        Self {
            cut,
            done: tokio::spawn(work(receiver)),
        }
    }
    /// Hurries it, and waits until the camera is free.
    pub(super) async fn end(self) {
        let _ = self.cut.send(());
        let _ = self.done.await;
    }
}

/// A camera's one place, held by whoever talks. Dropping it lets the next one in.
pub(super) struct Claim {
    desk: Arc<Desk>,
    camera: Id,
}

impl Desk {
    fn places(&self) -> MutexGuard<'_, BTreeMap<Id, Place>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the camera's place for `name`, or says who has it.
    pub(super) fn claim(self: &Arc<Self>, camera: &Id, name: &str) -> Result<Claim, String> {
        let mut places = self.places();
        let place = places.entry(camera.clone()).or_default();
        if let Some(who) = &place.talker {
            return Err(who.clone());
        }
        place.talker = Some(name.to_owned());
        Ok(Claim {
            desk: self.clone(),
            camera: camera.clone(),
        })
    }

    /// Notes whether a camera's recording held while somebody began to talk: true when it has now broken too often.
    pub(super) fn recording_held(&self, camera: &Id, held: bool) -> bool {
        let mut places = self.places();
        let place = places.entry(camera.clone()).or_default();
        place.broke = if held { 0 } else { place.broke + 1 };
        let off = place.broke >= BROKE;
        if off {
            // Once somebody has turned it on again it takes as many again.
            place.broke = 0;
        }
        off
    }
}

impl Claim {
    fn place<T>(&self, op: impl FnOnce(&mut Place) -> T) -> T {
        op(self.desk.places().entry(self.camera.clone()).or_default())
    }
    /// What the talk before left, which has to end first.
    pub(super) fn tail(&mut self) -> Option<Tail> {
        self.place(|p| p.tail.take())
    }
    /// Whether nobody has talked there for a while, so a tone goes first.
    pub(super) fn quiet_there(&self) -> bool {
        self.place(|p| p.spoken.is_none_or(|at| at.elapsed() >= TONE_AGAIN))
    }
    /// Lets the next one in, once `tail` is done.
    pub(super) fn leave(self, tail: Tail) {
        self.place(|p| p.tail = Some(tail));
    }
    /// The same after a talk.
    pub(super) fn spoke(self, tail: Tail) {
        self.place(|p| p.spoken = Some(Instant::now()));
        self.leave(tail);
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        self.place(|p| p.talker = None);
    }
}

/// How a camera's streams did before its speaker was opened.
pub(super) struct Recording(Vec<(Arc<Monitor>, u64)>);
impl Recording {
    /// Those of `lanes` that are live now.
    pub(super) fn now(lanes: Vec<Arc<Monitor>>) -> Self {
        let live = lanes.into_iter().filter_map(|lane| {
            let health = lane.status();
            (health.state == State::Live).then_some((lane, health.reconnect_count))
        });
        Self(live.collect())
    }
    /// Whether one of them has broken off since.
    pub(super) fn broke(&self) -> bool {
        self.0.iter().any(|(lane, reconnects)| {
            let health = lane.status();
            health.reconnect_count > *reconnects
                || !matches!(health.state, State::Live | State::WaitingForKeyframe)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn one_talks_at_a_time_and_only_the_first_in_a_while_needs_a_tone() {
        let desk = Arc::new(Desk::default());
        let camera = Id::try_from("0198c0de-0000-7000-8000-000000000001".to_owned()).unwrap();
        let mut sam = desk.claim(&camera, "Sam").unwrap();
        assert!(sam.quiet_there() && sam.tail().is_none());
        assert_eq!(desk.claim(&camera, "Kim").err().as_deref(), Some("Sam"));
        // The last words take a while, and the next talk doesn't wait for them.
        sam.spoke(Tail::new(|cut| async move {
            tokio::select! {
                _ = cut => {}
                () = tokio::time::sleep(Duration::from_secs(100)) => {}
            }
        }));
        let mut kim = desk.claim(&camera, "Kim").unwrap();
        assert!(!kim.quiet_there());
        let before = Instant::now();
        kim.tail().unwrap().end().await;
        assert_eq!(before.elapsed(), Duration::ZERO);
        // Nothing was said, so the minute goes on counting from Sam.
        kim.leave(Tail::new(|_| async {}));
        tokio::time::advance(TONE_AGAIN).await;
        assert!(desk.claim(&camera, "Sam").unwrap().quiet_there());
    }

    #[test]
    fn a_recording_that_breaks_twice_in_a_row_costs_the_speaker() {
        let desk = Desk::default();
        let camera = Id::try_from("0198c0de-0000-7000-8000-000000000001".to_owned()).unwrap();
        let held = [false, true, false, false, false, false];
        let off: Vec<_> = held
            .iter()
            .map(|held| desk.recording_held(&camera, *held))
            .collect();
        assert_eq!(off, [false, false, false, true, false, true]);
    }
}
