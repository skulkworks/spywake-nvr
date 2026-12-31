//! Sound on one live lane that asked for it: its place on its stream's sound bus. As with tracks the lane keeps no queue.
//! It reads one block when it is the socket's turn for one and writes it at once; a lane that fell behind loses blocks and
//! starts afresh. A lane without sound has none of this.
use std::{
    sync::Arc,
    task::{Context, Poll},
};
use sw_ingest::{SoundBus, SoundCodec, SoundFormat, SoundItem, SoundSubscription};
use sw_wire::{Sound, SoundBlock};
use tokio_util::sync::ReusableBoxFuture;

/// One wait for the next item, owning the subscription and handing it back (as `live::Receive`).
type Receive = ReusableBoxFuture<'static, (Option<SoundItem>, SoundSubscription)>;
async fn receive(mut sub: SoundSubscription) -> (Option<SoundItem>, SoundSubscription) {
    (sub.next().await, sub)
}

pub(super) struct LaneSound {
    /// None while the stream isn't there; looked up again every second.
    receive: Option<Receive>,
    /// The format last sent. The next block starts afresh without one, or when its own differs.
    format: Option<Arc<SoundFormat>>,
    /// There is no sound now, and the client hasn't been told.
    end_due: bool,
    sequence: u64,
    until_us: i64,
}
impl LaneSound {
    /// Listen from now on. A stream that sends no sound at the moment is said so at once.
    pub fn new(bus: Option<SoundBus>) -> Self {
        Self {
            end_due: !bus.as_ref().is_some_and(SoundBus::flowing),
            receive: bus.map(|b| ReusableBoxFuture::new(receive(b.subscribe()))),
            format: None,
            sequence: 0,
            until_us: 0,
        }
    }
    pub fn detached(&self) -> bool {
        self.receive.is_none()
    }
    /// The stream is there again, or for the first time.
    pub fn attach(&mut self, bus: Option<SoundBus>) {
        self.receive = bus.map(|b| ReusableBoxFuture::new(receive(b.subscribe())));
    }
    /// A block was left out: the next one starts afresh.
    pub fn skip(&mut self) {
        self.format = None;
    }
    /// Word that there is no sound from here on.
    pub fn end(&self) -> Sound {
        Sound::End {
            sequence: self.sequence,
            pts_us: self.until_us,
        }
    }
    /// The next block to write, or the end of them.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Sound> {
        loop {
            if std::mem::take(&mut self.end_due) {
                self.format = None;
                return Poll::Ready(self.end());
            }
            let Some(wait) = self.receive.as_mut() else {
                return Poll::Pending;
            };
            let (item, sub) = std::task::ready!(wait.poll(cx));
            let Some(item) = item else {
                self.receive = None;
                self.end_due = self.format.is_some();
                continue;
            };
            wait.set(receive(sub));
            match item {
                SoundItem::Block(unit) => {
                    let reset = self.format.as_ref() != Some(&unit.format);
                    if reset {
                        self.format = Some(unit.format.clone());
                    }
                    self.sequence = unit.sequence;
                    self.until_us = unit.wall_us + i64::from(unit.duration_us);
                    return Poll::Ready(Sound::Block(SoundBlock {
                        sequence: unit.sequence,
                        pts_us: unit.wall_us,
                        duration_us: unit.duration_us,
                        reset,
                        codec: match unit.format.codec {
                            SoundCodec::Aac => sw_wire::SoundCodec::Aac,
                            SoundCodec::Ulaw => sw_wire::SoundCodec::Ulaw,
                            SoundCodec::Alaw => sw_wire::SoundCodec::Alaw,
                            SoundCodec::Opus => sw_wire::SoundCodec::Opus,
                        },
                        channels: unit.format.channels,
                        rate: unit.format.rate,
                        config: if reset {
                            unit.format.config.clone()
                        } else {
                            Default::default()
                        },
                        data: unit.data,
                    }));
                }
                SoundItem::End => self.end_due = true,
                SoundItem::Lagged => self.skip(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_ingest::SoundUnit;

    fn unit(sequence: u64, rate: u32) -> SoundUnit {
        SoundUnit {
            data: axum::body::Bytes::from_static(b"block"),
            format: Arc::new(SoundFormat {
                codec: SoundCodec::Aac,
                rate,
                channels: 1,
                config: axum::body::Bytes::from_static(&[0x14, 0x08]),
            }),
            wall_us: sequence as i64 * 64_000,
            duration_us: 64_000,
            sequence,
        }
    }
    fn next(lane: &mut LaneSound) -> Option<Sound> {
        match lane.poll_next(&mut Context::from_waker(std::task::Waker::noop())) {
            Poll::Ready(sound) => Some(sound),
            Poll::Pending => None,
        }
    }
    fn block(sound: Option<Sound>) -> (u64, bool, usize) {
        let Some(Sound::Block(b)) = sound else {
            panic!("not a block: {sound:?}")
        };
        (b.sequence, b.reset, b.config.len())
    }

    #[test]
    fn the_format_goes_with_the_first_block_and_with_every_fresh_start() {
        let bus = SoundBus::default();
        let mut lane = LaneSound::new(Some(bus.clone()));
        // Nothing is arriving yet, which the client is told once.
        assert!(matches!(next(&mut lane), Some(Sound::End { .. })));
        assert_eq!(next(&mut lane), None);
        for (sequence, rate) in [(1, 16_000), (2, 16_000), (3, 8_000)] {
            bus.publish(unit(sequence, rate));
        }
        assert_eq!(block(next(&mut lane)), (1, true, 2));
        assert_eq!(block(next(&mut lane)), (2, false, 0));
        assert_eq!(block(next(&mut lane)), (3, true, 2));
        bus.end();
        bus.publish(unit(4, 8_000));
        assert!(matches!(
            next(&mut lane),
            Some(Sound::End { sequence: 3, pts_us }) if pts_us == 4 * 64_000
        ));
        assert_eq!(block(next(&mut lane)), (4, true, 2));
        // Far behind: what was missed is gone, and the next one starts afresh.
        for sequence in 5..=400 {
            bus.publish(unit(sequence, 8_000));
        }
        let (sequence, reset, _) = block(next(&mut lane));
        assert!(sequence > 5 && reset);
        // The stream goes away and comes back.
        while next(&mut lane).is_some() {}
        drop(bus);
        assert!(matches!(next(&mut lane), Some(Sound::End { .. })));
        assert!(lane.detached() && next(&mut lane).is_none());
        let bus = SoundBus::default();
        lane.attach(Some(bus.clone()));
        bus.publish(unit(1, 8_000));
        assert_eq!(block(next(&mut lane)), (1, true, 2));
    }
}
