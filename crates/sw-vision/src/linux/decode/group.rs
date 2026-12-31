//! One picture of a group, decoded at its full coded size from the group's key picture: what a main-stream snapshot
//! rendition is made from. See `apple/group.rs`, whose promises these are.

use super::annexb::AnnexB;
use super::nv12::Nv12;
use super::{DecodedPicture, ENGINES, Engines, Fail, Open};
use crate::{Picture, VisionError, stream};
use std::sync::Arc;
use std::time::Instant;
use sw_media::{AccessUnit, Parameters};

/// Decodes `units`, a key picture and the pictures after it in decode order, up to and including `units[target]`,
/// and returns that picture at its decoded size with `display_aspect` as its aspect, so a
/// [`StillEncoder`](crate::StillEncoder) scales it to the display proportions as it does an analysis picture.
///
/// Decoded on the graphics card, else on the processor, unless the card got as far as a unit that is itself damaged. When `deadline` passes before the target is decoded, the
/// remaining units are not decoded and the call fails with [`VisionError::Failed`].
///
/// Times are presentation times (`wall_us`): units before the target shown before the first unit are the key's leading
/// pictures, which refer to pictures before the key, so they are not decoded.
///
/// Errors: [`VisionError::BadGeometry`] for no units, a `target` past the end or shown before the first unit, a first
/// unit that is not a key, or a display aspect that is not finite and positive; [`VisionError::Unsupported`] when the
/// units' parameters change within the group or no decoder takes them; [`VisionError::Failed`] for a unit that cannot be
/// decoded, a picture that cannot be read, or the deadline.
pub fn decode_group(
    units: &[AccessUnit],
    target: usize,
    display_aspect: f32,
    deadline: Option<Instant>,
) -> Result<Picture, VisionError> {
    decode_with(ENGINES, units, target, display_aspect, deadline)
}

pub(super) fn decode_with(
    engines: Engines,
    units: &[AccessUnit],
    target: usize,
    display_aspect: f32,
    deadline: Option<Instant>,
) -> Result<Picture, VisionError> {
    let first = units.first().ok_or(VisionError::BadGeometry)?;
    if target >= units.len() || !first.key || units[target].wall_us < first.wall_us {
        return Err(VisionError::BadGeometry);
    }
    if !display_aspect.is_finite() || display_aspect <= 0.0 {
        return Err(VisionError::BadGeometry);
    }
    let parameters: &Arc<Parameters> = &first.parameters;
    if units[..=target]
        .iter()
        .any(|u| !Arc::ptr_eq(&u.parameters, parameters) && u.parameters != *parameters)
    {
        return Err(VisionError::Unsupported(
            "the stream's parameters change within the group".to_string(),
        ));
    }
    let unsupported = |reason: &str| VisionError::Unsupported(reason.to_string());
    let config = stream::stream_config(parameters).map_err(unsupported)?;
    let mut annexb = AnnexB::new(parameters, &config, false).map_err(unsupported)?;
    // The lengths are checked before anything goes by them.
    for unit in &units[..=target] {
        stream::scan_unit(&unit.data, config.nal_len, parameters.codec)
            .map_err(|reason| VisionError::Failed(reason.to_string()))?;
    }
    let mut on = |open: Open| one_picture(open, &mut annexb, units, target, deadline);
    // When neither gives the picture, the processor's reason is the better one.
    let mut full = match on(engines.card) {
        Err(stopped) if stopped.start_over && !passed(deadline) => on(engines.software),
        other => other,
    }
    .map_err(|stopped| stopped.error)?;
    if annexb.full_range() {
        full.limit_range();
    }
    let (Ok(width), Ok(height)) = (u16::try_from(full.width), u16::try_from(full.height)) else {
        return Err(VisionError::BadGeometry);
    };
    if width < 2 || height < 2 {
        return Err(VisionError::BadGeometry);
    }
    let wanted = &units[target];
    Ok(Picture::from_decoded(
        wanted.wall_us,
        wanted.sequence,
        (width, height),
        display_aspect,
        DecodedPicture::ready(full, None),
    ))
}

fn passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

/// Why a decoder gave no picture.
struct Stopped {
    error: VisionError,
    /// Another decoder may do better: this one was at fault, or did not take the stream.
    start_over: bool,
}

/// The picture of `units[target]`, from one decoder. Each unit's place is its stamp, which its picture carries through
/// any reordering; every other picture is let go as it comes.
fn one_picture(
    open: Open,
    annexb: &mut AnnexB,
    units: &[AccessUnit],
    target: usize,
    deadline: Option<Instant>,
) -> Result<Nv12, Stopped> {
    let first = &units[0];
    let mut engine = open(&first.parameters).map_err(|reason| Stopped {
        error: VisionError::Unsupported(reason),
        start_over: true,
    })?;
    let mut given = false;
    // Once a decoder has given pictures of the stream, a unit it cannot decode is the unit's fault.
    let stopped = |fail: Fail, given: bool| Stopped {
        start_over: !given || matches!(fail, Fail::Card(_)),
        error: fail.into(),
    };
    for (place, unit) in units.iter().enumerate().take(target + 1) {
        if unit.wall_us < first.wall_us {
            continue;
        }
        if passed(deadline) {
            return Err(Stopped {
                error: VisionError::Failed("the decode ran past its time limit".to_string()),
                start_over: false,
            });
        }
        engine
            .submit(annexb.unit(unit), place as u64)
            .map_err(|e| stopped(e, given))?;
        // The pictures held back for reordering come out at the end.
        if place == target {
            engine.flush();
        }
        while let Some((stamp, picture)) = engine.next().map_err(|e| stopped(e, given))? {
            given = true;
            if stamp == target as u64 {
                return picture
                    .read()
                    .map(|picture| picture.into_owned())
                    .map_err(|e| stopped(e, given));
            }
        }
    }
    let nothing = Fail::Stream("the decoder returned no picture".to_string());
    Err(stopped(nothing, given))
}
