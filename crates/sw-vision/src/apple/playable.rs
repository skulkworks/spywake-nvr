//! A recording made over into H.264 that every browser plays. VideoToolbox decodes each picture on the hardware and scales it
//! on its way out, as it does for analysis, and the hardware's encoder takes the same buffer: the processor only passes
//! them on.
//!
//! Pictures are decoded in the order they were recorded, one at a time, and put into the order they are shown in afterwards
//! ([`crate::playable`]). At most eight scaled ones are alive at once.
//!
//! It gives way: neither session is real time, and one picture at a time is asked of the decoder.

use super::vt::{self, PixelBuffer};
use super::vt_encode::{self, Encoder, Look};
use crate::playable::{
    Fragments, Heard, Keys, MadePlayable, PlayableFault, PlayableLimits, PlayablePiece, Thinner,
    Timeline, bits, fit, ticks,
};
use crate::stream;
use std::io;
use std::sync::{Arc, OnceLock};
use sw_media::{AccessUnit, Parameters, Recorded};

/// Whether this Mac has the hardware encoder [`make_playable`] needs. Asked of the hardware once.
pub fn can_make_playable() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(vt_encode::has_encoder)
}

/// Makes over `recording`, whose pictures are in the order they were decoded in and begin with a key picture. Every fragment,
/// at most 2 seconds long and beginning with a key picture, is given to `write` once it is done, and after it the sound that
/// begins while it is shown. Nothing is done to the sound. `stop` is asked before every picture.
///
/// Times are the recording's own spacing from 0 on, or as they come after [`Recorded::Begins`]; a gap is closed. A picture the decoder refuses is left out with those
/// that refer to it, and the one before it is shown longer; if that happens to more than half of them the whole fails, as it
/// does when the recording changes its size or its colours.
pub fn make_playable(
    recording: &mut dyn Iterator<Item = io::Result<Recorded>>,
    limits: &PlayableLimits,
    stop: &dyn Fn() -> bool,
    write: &mut dyn FnMut(PlayablePiece<'_>) -> io::Result<()>,
) -> Result<MadePlayable, PlayableFault> {
    if !can_make_playable() {
        return Err(PlayableFault::NoEncoder);
    }
    let mut work = Work {
        limits,
        source: None,
        timeline: Timeline::new(),
        thinner: Thinner::new(limits.fps),
        pending: None,
        keys: Keys::default(),
        first: None,
        encoder: None,
        fragments: Fragments::default(),
        heard: Heard::default(),
        end: 0,
        written: 0,
        decoded: 0,
        refused: 0,
    };
    for recorded in recording {
        if stop() {
            return Err(PlayableFault::Stopped);
        }
        match recorded? {
            Recorded::Picture(unit) => work.take(&unit)?,
            Recorded::Begins => {
                work.timeline.begins();
                continue;
            }
            Recorded::Sound(run) => {
                work.heard.add(run);
                continue;
            }
        }
        work.write(write)?;
    }
    if stop() {
        return Err(PlayableFault::Stopped);
    }
    work.finish(write)
}

/// The recording's format and what decodes it.
struct Source {
    parameters: Arc<Parameters>,
    look: Look,
    size: (u16, u16),
    nal_len: usize,
    /// None after a refused picture, until the next key picture.
    session: Option<vt::DecodeSession>,
}

struct Work<'a> {
    limits: &'a PlayableLimits,
    source: Option<Source>,
    timeline: Timeline<PixelBuffer>,
    thinner: Thinner,
    /// The last picture kept: how long it is shown is known when the next one is.
    pending: Option<(i64, PixelBuffer)>,
    keys: Keys,
    /// The tick of the first picture: not 0 when the recording's first ones were refused.
    first: Option<i64>,
    encoder: Option<Encoder>,
    fragments: Fragments,
    heard: Heard,
    /// The tick at which the last picture written ends.
    end: i64,
    written: u64,
    decoded: u64,
    refused: u64,
}

impl Work<'_> {
    /// Decodes one picture of the recording and encodes what has become certain by it.
    fn take(&mut self, unit: &AccessUnit) -> Result<(), PlayableFault> {
        let same = self.source.as_ref().is_some_and(|s| {
            Arc::ptr_eq(&s.parameters, &unit.parameters) || s.parameters == unit.parameters
        });
        let fresh = !same || self.source.as_ref().is_some_and(|s| s.session.is_none());
        let own_us = i64::from(unit.nominal_ticks) * 100 / 9;
        if fresh && !unit.key {
            // It can't be decoded without what is missing, but its time has passed.
            self.timeline.next(unit.wall_us, own_us, false, false);
            self.refused += 1;
            return Ok(());
        }
        if fresh {
            self.start(&unit.parameters)?;
        }
        let Some(time) = self.timeline.next(unit.wall_us, own_us, unit.key, fresh) else {
            return Ok(());
        };
        let Some(source) = &mut self.source else {
            return Ok(());
        };
        let codec = source.parameters.codec;
        let whole = stream::scan_unit(&unit.data, source.nal_len, codec).is_ok();
        let session = source.session.as_mut().filter(|_| whole);
        match session.map(|session| session.decode(&unit.data)) {
            Some(Ok(mut picture)) => {
                picture.clear_colours();
                self.decoded += 1;
                self.timeline.decoded(time, picture);
            }
            Some(Err(_)) | None => {
                self.refused += 1;
                source.session = None;
            }
        }
        self.encode()
    }

    /// Starts decoding at a key picture, with the parameters it has.
    fn start(&mut self, parameters: &Arc<Parameters>) -> Result<(), PlayableFault> {
        let fail = |why: &str| PlayableFault::Failed(why.to_owned());
        let config = stream::stream_config(parameters).map_err(fail)?;
        let look = Look::of(parameters, config.record);
        let coded = (parameters.width, parameters.height);
        let size = fit(coded, look.aspect, self.limits);
        if let Some(before) = &self.source
            && (before.size != size || before.look != look)
        {
            return Err(fail("the recording changes its format"));
        }
        let (codec, (width, height)) = (parameters.codec, coded);
        let mut session =
            vt::DecodeSession::in_own_range(codec, width, height, config.record, size)
                .map_err(PlayableFault::Failed)?;
        session.not_real_time();
        self.source = Some(Source {
            parameters: Arc::clone(parameters),
            look,
            size,
            nal_len: config.nal_len,
            session: Some(session),
        });
        Ok(())
    }

    /// Encodes the pictures whose order and length are certain.
    fn encode(&mut self) -> Result<(), PlayableFault> {
        while let Some((time, picture)) = self.timeline.shown() {
            if self.thinner.keep(time)
                && let Some((before, pending)) = self.pending.replace((time, picture))
            {
                self.send(&pending, before, time)?;
            }
        }
        Ok(())
    }

    /// Hands a picture shown from `time` to `end` to the encoder.
    fn send(&mut self, picture: &PixelBuffer, time: i64, end: i64) -> Result<(), PlayableFault> {
        let encoder = match (&mut self.encoder, &self.source) {
            (Some(encoder), _) => encoder,
            (none, Some(source)) => none.insert(
                Encoder::new(
                    source.size,
                    bits(source.size, self.limits),
                    self.limits.fps,
                    &source.look,
                )
                .map_err(PlayableFault::Failed)?,
            ),
            (None, None) => return Ok(()),
        };
        let (tick, end) = (ticks(time), ticks(end));
        self.first.get_or_insert(tick);
        let key = self.keys.at(tick, end);
        encoder
            .encode(picture, tick, end, key)
            .map_err(PlayableFault::Failed)
    }

    /// Writes the fragments that are done.
    fn write(
        &mut self,
        write: &mut dyn FnMut(PlayablePiece<'_>) -> io::Result<()>,
    ) -> Result<(), PlayableFault> {
        let Some(encoder) = &mut self.encoder else {
            return Ok(());
        };
        while let Some(picture) = encoder.next().map_err(PlayableFault::Failed)? {
            let begins = picture.tick;
            if let Some(fragment) = self.fragments.add(picture) {
                self.written += fragment.len() as u64;
                write(PlayablePiece::Pictures(&described(encoder)?.0, &fragment))?;
                self.end = begins;
                // Right behind it, also when the encoder gives back several at once.
                while let Some(run) = self.heard.next(self.first.unwrap_or(0), self.end) {
                    write(PlayablePiece::Sound(run))?;
                }
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        write: &mut dyn FnMut(PlayablePiece<'_>) -> io::Result<()>,
    ) -> Result<MadePlayable, PlayableFault> {
        let end = self.timeline.finish();
        self.encode()?;
        if let Some((time, last)) = self.pending.take() {
            self.send(&last, time, end)?;
        }
        if self.refused > self.decoded {
            return Err(PlayableFault::Failed(format!(
                "the decoder refused {} pictures of {}",
                self.refused,
                self.refused + self.decoded
            )));
        }
        let Some(encoder) = &mut self.encoder else {
            return Err(PlayableFault::Failed("there is no picture".to_owned()));
        };
        encoder.finish().map_err(PlayableFault::Failed)?;
        self.write(write)?;
        let end = ticks(end);
        let last = self.fragments.take(end);
        let Some(encoder) = &self.encoder else {
            return Err(PlayableFault::Failed("there is no picture".to_owned()));
        };
        let (parameters, codec) = described(encoder)?;
        if let Some(last) = last {
            self.written += last.len() as u64;
            write(PlayablePiece::Pictures(&parameters, &last))?;
            self.end = end;
        }
        let first = self.first.unwrap_or(0);
        while let Some(run) = self.heard.next(first, self.end) {
            write(PlayablePiece::Sound(run))?;
        }
        Ok(MadePlayable {
            width: parameters.width,
            height: parameters.height,
            codec,
            duration_us: u64::try_from(end - self.first.unwrap_or(0)).unwrap_or(0) * 100 / 9,
            pictures: self.written,
            refused: self.refused,
        })
    }
}

fn described(encoder: &Encoder) -> Result<(Parameters, String), PlayableFault> {
    encoder
        .parameters()
        .ok_or_else(|| PlayableFault::Failed("the encoder gave no parameters".to_owned()))
}
