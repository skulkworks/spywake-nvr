//! Each lane retains a bounded prefix and walks the shared broadcast continuation only when polled.
use std::{
    collections::VecDeque,
    task::{Context, Poll, ready},
};
use sw_ingest::{LiveItem, PacketBus, Subscription};
use sw_media::AccessUnit;
use tokio_util::sync::ReusableBoxFuture;

/// One wait for the next broadcast item. It owns the subscription and hands it back, so a lane keeps a single
/// allocation for its whole life instead of a new future on every wake.
type Receive = ReusableBoxFuture<'static, (Option<LiveItem>, Subscription)>;
async fn receive(mut sub: Subscription) -> (Option<LiveItem>, Subscription) {
    (sub.next_item().await, sub)
}

pub(super) struct Live {
    /// `None` once the source has gone away.
    receive: Option<Receive>,
    prefix: VecDeque<AccessUnit>,
    still: bool,
    waiting: bool,
    pub retained: usize,
}
pub(super) enum Output {
    Picture {
        unit: AccessUnit,
        reset: bool,
        still: bool,
        edge: bool,
    },
    Detached,
}
fn size(u: &AccessUnit) -> usize {
    u.data.len() + u.parameters.sample_entry.len() + std::mem::size_of::<AccessUnit>()
}
impl Live {
    pub fn new(bus: Option<PacketBus>, budget: usize) -> Self {
        let mut subscription =
            bus.map(|b| b.subscribe_bounded(budget, sw_media::MAX_LIVE_PREFIX_FRAMES));
        let (prefix, still) = subscription
            .as_mut()
            .map(|s| (std::mem::take(&mut s.snapshot.frames), s.snapshot.truncated))
            .unwrap_or_default();
        Self {
            retained: prefix.iter().map(size).sum(),
            receive: subscription.map(|s| ReusableBoxFuture::new(receive(s))),
            prefix: prefix.into(),
            still,
            waiting: true,
        }
    }
    pub fn parameters(&self) -> Option<&sw_media::Parameters> {
        self.prefix.front().map(|u| u.parameters.as_ref())
    }
    /// The size of the lane's first picture, while it is there and has yet to be sent.
    pub fn first_bytes(&self) -> Option<usize> {
        self.prefix
            .front()
            .filter(|_| self.waiting)
            .map(|u| u.data.len())
    }
    pub fn detached(&self) -> bool {
        self.receive.is_none()
    }
    /// The next picture, or `Detached` once when the source goes away; after that never ready.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Output> {
        if let Some(unit) = self.prefix.pop_front() {
            self.retained -= size(&unit);
            let reset = self.waiting;
            self.waiting = self.still;
            return Poll::Ready(Output::Picture {
                unit,
                reset,
                still: self.still,
                edge: false,
            });
        }
        let Some(wait) = self.receive.as_mut() else {
            return Poll::Pending;
        };
        loop {
            let (item, sub) = ready!(wait.poll(cx));
            match item {
                None => {
                    self.receive = None;
                    return Poll::Ready(Output::Detached);
                }
                Some(item) => {
                    wait.set(receive(sub));
                    match item {
                        LiveItem::Frame(unit) if unit.key || !self.waiting => {
                            let reset = std::mem::replace(&mut self.waiting, false);
                            return Poll::Ready(Output::Picture {
                                unit,
                                reset,
                                still: false,
                                edge: true,
                            });
                        }
                        LiveItem::Frame(_) => {}
                        _ => self.waiting = true,
                    }
                }
            }
        }
    }
}
