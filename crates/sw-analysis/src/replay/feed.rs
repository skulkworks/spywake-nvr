//! A camera's stored footage as its analysis would have been given it: decoded in order, with resets, recording gaps and
//! the stall watchdog played on picture time. What is done with the pictures is the [`Watch`]'s.

use sw_geom::Us;
use sw_media::AccessUnit;
use sw_vision::{Decoder, Picture, VisionError};

use super::{Footage, FootageItem, STALL_AFTER_US, STALL_TICK_US};
use crate::camera::LOST_GAP_US;
use crate::missing::Missing;

/// What looks at the pictures.
pub(super) trait Watch {
    /// The next picture, with its native one when that was asked for. `lost`: pictures before it were lost to the decoder,
    /// not left unsent. False when it could not be looked at.
    fn picture(&mut self, picture: Picture, native: Option<Picture>, lost: bool) -> bool;
    /// No picture for 2 s at `at_us`, and every 250 ms after that.
    fn stall(&mut self, at_us: Us);
    /// The source started again.
    fn source_boundary(&mut self);
    /// Pictures don't follow on from the last one.
    fn broke(&mut self) {}
    /// A gap in the recording.
    fn gap(&mut self) {}
    /// The decoder refused a unit.
    fn refused(&mut self) {}
}

/// Reads and decodes one camera's footage.
pub(super) struct Feed {
    footage: Box<dyn Footage>,
    decoder: Box<dyn Decoder>,
    /// Whether the native pictures are wanted.
    native: bool,
    start_us: Us,
    end_us: Us,
    need_key: bool,
    /// A [`FootageItem::Reset`] read and not yet applied: it has no time of its own, so it takes that of the unit that
    /// follows it.
    reset_pending: bool,
    /// Why pictures are missing since the last analysed one.
    missing: Missing,
    /// Picture time of the next stall tick, while no picture has come for 2 s.
    next_stall_us: Option<Us>,
    /// Time of the last unit read: as live, a gap is carried only while units keep coming.
    last_unit_us: Option<Us>,
    /// Time of the last picture looked at.
    last_us: Option<Us>,
}

impl Feed {
    /// The footage from `start_us` to `end_us` (excluded).
    pub(super) fn new(
        footage: Box<dyn Footage>,
        decoder: Box<dyn Decoder>,
        native: bool,
        start_us: Us,
        end_us: Us,
    ) -> Feed {
        Feed {
            footage,
            decoder,
            native,
            start_us,
            end_us,
            need_key: true,
            reset_pending: false,
            missing: Missing::default(),
            next_stall_us: None,
            last_unit_us: None,
            last_us: None,
        }
    }

    /// Time of the last picture looked at.
    pub(super) fn last_us(&self) -> Option<Us> {
        self.last_us
    }

    /// Reads one item and has `watch` look at what comes of it. False at the end of the footage.
    pub(super) fn step(&mut self, watch: &mut impl Watch) -> Result<bool, String> {
        match self.footage.next_item()? {
            None => {
                // No unit follows: the reset is at the last unit's time, whose ticks have run.
                self.apply_reset(watch);
                return Ok(false);
            }
            Some(FootageItem::Unit(unit)) => {
                if unit.wall_us >= self.end_us {
                    // A reset waiting for this unit's time is past the replayed hours, as the unit is.
                    return Ok(false);
                }
                // The ticks due before this unit, before anything it brings (a reset, a refusal) is known: the
                // live watchdog made them as the time passed.
                self.stall_until(unit.wall_us, watch);
                self.apply_reset(watch);
                self.last_unit_us = Some(unit.wall_us);
                self.unit(&unit, watch);
            }
            Some(FootageItem::Reset) => self.reset_pending = true,
            Some(FootageItem::Gap { start_us, .. }) => {
                self.stall_until(start_us.min(self.end_us), watch);
                self.apply_reset(watch);
                watch.gap();
                self.missing.source_broke();
                self.reset_decoder(watch);
            }
        }
        Ok(true)
    }

    /// The footage ended before the hours did: the live watchdog would have stalled the camera.
    pub(super) fn run_out(&mut self, watch: &mut impl Watch) {
        self.stall_until(self.end_us, watch);
    }

    /// Applies a [`FootageItem::Reset`] still waiting.
    fn apply_reset(&mut self, watch: &mut impl Watch) {
        if std::mem::take(&mut self.reset_pending) {
            self.missing.source_broke();
            self.reset_decoder(watch);
            watch.source_boundary();
        }
    }

    fn reset_decoder(&mut self, watch: &mut impl Watch) {
        self.decoder.reset();
        self.need_key = true;
        watch.broke();
    }

    fn unit(&mut self, unit: &AccessUnit, watch: &mut impl Watch) {
        if self.need_key && !unit.key {
            return;
        }
        let decoded = if self.native {
            self.decoder.decode_with_native(unit)
        } else {
            self.decoder.decode(unit).map(|o| o.map(|p| (p, None)))
        };
        match decoded {
            Ok(Some((picture, native))) => {
                self.need_key = false;
                let at_us = picture.at_us();
                if at_us >= self.start_us && watch.picture(picture, native, self.missing.lost()) {
                    self.missing = Missing::default();
                    self.last_us = Some(at_us);
                    self.next_stall_us = Some(at_us.saturating_add(STALL_AFTER_US));
                }
            }
            Ok(None) => self.need_key = false,
            Err(VisionError::NeedKey) => {
                self.need_key = true;
                watch.broke();
            }
            Err(_) => {
                watch.refused();
                self.missing.unit_refused();
                self.reset_decoder(watch);
            }
        }
    }

    /// Stall ticks at the picture times the live watchdog would have used, before `t`.
    fn stall_until(&mut self, t: Us, watch: &mut impl Watch) {
        while let Some(at_us) = self.next_stall_us
            && at_us < t
        {
            let carried = self.missing.lost()
                && self
                    .last_us
                    .is_some_and(|last| at_us.saturating_sub(last) <= LOST_GAP_US)
                && self
                    .last_unit_us
                    .is_some_and(|last| at_us.saturating_sub(last) < STALL_AFTER_US);
            if !carried {
                watch.stall(at_us);
                // As live: the step is stalled, so the gap is a plain one, whatever the decoder refuses from here.
                self.missing.source_broke();
            }
            self.next_stall_us = Some(at_us.saturating_add(STALL_TICK_US));
        }
    }
}
