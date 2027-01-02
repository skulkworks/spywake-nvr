//! What makes the version of a clip that every browser plays (`sw_serve::PlayableMaker`): the computer's own decoder and
//! encoder (`sw_vision::make_playable`), and the archive's MP4 boxes around the result (`sw_store::TrackWriter`). Sound goes
//! in as the export has it, which every browser plays already.
//!
//! Only a Mac has one so far; elsewhere, and on a Mac without a hardware encoder, only the original is sent.
//!
//! **Live work comes first.** The thread runs below recording and analysis ([`crate::giving_way`]), neither the decoder nor
//! the encoder is asked for real time, and the decoder has one picture of it at a time.

use sw_serve::PlayableMaker;

/// The maker for this computer.
pub fn maker() -> std::sync::Arc<dyn PlayableMaker> {
    std::sync::Arc::new(Maker)
}

struct Maker;

#[cfg(target_os = "macos")]
mod mac {
    use super::Maker;
    use std::io::{self, Write};
    use sw_media::{Recorded, SoundTrack};
    use sw_serve::{
        PLAYABLE_BITS, PLAYABLE_FPS, PLAYABLE_LONG, PLAYABLE_SHORT, Playable, PlayableError,
        PlayableMaker,
    };
    use sw_store::{MuxError, TrackPicture, TrackWriter};
    use sw_vision::playable::{PlayableFault, PlayableLimits, PlayablePiece};
    use tokio_util::sync::CancellationToken;

    const LIMITS: PlayableLimits = PlayableLimits {
        long: PLAYABLE_LONG,
        short: PLAYABLE_SHORT,
        fps: PLAYABLE_FPS,
        bits: PLAYABLE_BITS,
    };

    impl PlayableMaker for Maker {
        fn available(&self) -> bool {
            sw_vision::can_make_playable()
        }

        fn make(
            &self,
            recording: &mut dyn Iterator<Item = io::Result<Recorded>>,
            sound: Option<&SoundTrack>,
            out: &mut dyn Write,
            cancel: &CancellationToken,
        ) -> Result<Playable, PlayableError> {
            let mut out = Some(out);
            let mut track = None;
            let mut write = |piece: PlayablePiece<'_>| {
                if let PlayablePiece::Pictures(parameters, _) = piece
                    && let Some(out) = out.take()
                {
                    track = Some(TrackWriter::new(out, parameters, sound).map_err(written)?);
                }
                let Some(track) = &mut track else {
                    return Err(io::Error::other("the file could not be begun"));
                };
                match piece {
                    PlayablePiece::Pictures(_, pictures) => {
                        let pictures: Vec<_> = pictures
                            .iter()
                            .map(|p| TrackPicture {
                                data: &p.data,
                                ticks: p.ticks,
                                key: p.key,
                            })
                            .collect();
                        track.fragment(&pictures)
                    }
                    PlayablePiece::Sound(run) => track.sound(&run),
                }
                .map_err(written)
            };
            let made = crate::giving_way::giving_way(|| {
                let stop = || cancel.is_cancelled();
                sw_vision::make_playable(recording, &LIMITS, &stop, &mut write)
            });
            let made = made.map_err(|fault| match fault {
                PlayableFault::NoEncoder => PlayableError::Unsupported,
                PlayableFault::Stopped => PlayableError::Cancelled,
                PlayableFault::Io(error) => PlayableError::Io(error),
                PlayableFault::Failed(why) => PlayableError::Failed(why),
            })?;
            if made.refused > 0 {
                eprintln!(
                    "a clip's version for every browser lacks {} pictures the decoder refused",
                    made.refused
                );
            }
            Ok(Playable {
                width: made.width,
                height: made.height,
                codec: made.codec,
                duration_us: made.duration_us,
            })
        }
    }

    fn written(error: MuxError) -> io::Error {
        match error {
            MuxError::Io(error) => error,
            other => io::Error::other(other),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl PlayableMaker for Maker {
    fn available(&self) -> bool {
        false
    }

    fn make(
        &self,
        _recording: &mut dyn Iterator<Item = std::io::Result<sw_media::Recorded>>,
        _sound: Option<&sw_media::SoundTrack>,
        _out: &mut dyn std::io::Write,
        _cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<sw_serve::Playable, sw_serve::PlayableError> {
        Err(sw_serve::PlayableError::Unsupported)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use sw_media::{AccessUnit, Codec, Parameters, Recorded};
    use sw_serve::PlayableError;

    #[test]
    fn it_says_why_there_is_none_and_writes_nothing_then() {
        let unit = AccessUnit {
            data: vec![0, 0, 0, 1, 0x65].into(),
            parameters: Arc::new(Parameters {
                codec: Codec::H264,
                sample_entry: vec![].into(),
                width: 640,
                height: 360,
            }),
            key: true,
            wall_us: 0,
            arrival_us: 0,
            camera_tick: 0,
            sequence: 0,
            nominal_ticks: 4500,
        };
        let make = |first: std::io::Result<AccessUnit>, cancelled: bool| {
            let (mut out, cancel) = (vec![], tokio_util::sync::CancellationToken::new());
            if cancelled {
                cancel.cancel();
            }
            let mut first = std::iter::once(first.map(Recorded::Picture));
            let made = maker().make(&mut first, None, &mut out, &cancel);
            assert!(out.is_empty());
            made.map(|_| ())
        };
        let gone = || Err(std::io::ErrorKind::NotFound.into());
        assert!(matches!(
            make(Ok(unit.clone()), true),
            Err(PlayableError::Cancelled)
        ));
        assert!(matches!(make(gone(), false), Err(PlayableError::Io(_))));
        assert!(matches!(
            make(Ok(unit), false),
            Err(PlayableError::Failed(_))
        ));
    }
}
