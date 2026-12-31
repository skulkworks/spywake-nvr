//! One picture of a group, decoded at its full coded size from the group's key picture: what a main-stream snapshot
//! rendition is made from.
//!
//! Unlike [`VtDecoder`](super::VtDecoder), which analysis feeds one picture at a time and which refuses streams that
//! reorder pictures, [`decode_group`] is given the whole run of pictures from a key to the one wanted, in decode order,
//! and decodes them in that order. Every picture a picture refers to comes before it in decode order, so reordered
//! H.264 and HEVC (B pictures) decode the same way: VideoToolbox, asked for neither asynchronous decompression nor
//! temporal processing, calls back with each unit's own picture before the decode call returns, and the picture of
//! the unit wanted is kept while every other one is let go at once. Only one decoded picture is held at a time.
//!
//! A key that does not close its group (an HEVC CRA, or an H.264 I picture that is not IDR) can be followed in decode
//! order by leading pictures, shown before it, that refer to pictures before the key. They cannot be decoded from the
//! key and no picture shown after the key refers to them, so they are skipped; a picture shown before the group's key
//! is not a target the group can give (its decode starts at an earlier key).

use super::vt;
use crate::{Picture, VisionError, stream};
use std::sync::Arc;
use std::time::Instant;
use sw_media::{AccessUnit, Parameters};

const STOPPED: &str = "the decode ran past its time limit";

/// Decodes `units`, a key picture and the pictures after it in decode order, up to and including `units[target]`,
/// and returns that picture at its decoded size (rounded down to even sides) with `display_aspect` as its aspect, so
/// a [`StillEncoder`](crate::StillEncoder) scales it to the display proportions as it does an analysis picture.
///
/// The session is marked as not real time ([`vt::DecodeSession::not_real_time`]), so recording's and analysis's
/// decodes come first on the hardware decoder. When `deadline` passes before the target is decoded, the remaining
/// units are not decoded and the call fails with [`VisionError::Failed`].
///
/// Times are presentation times (`wall_us`): units before the target shown before the first unit, the key's leading
/// pictures, are not decoded (see the module's comment).
///
/// Errors: [`VisionError::BadGeometry`] for no units, a `target` past the end or shown before the first unit, a first
/// unit that is not a key, or a display aspect that is not finite and positive; [`VisionError::Unsupported`] when the units' parameters change
/// within the group or VideoToolbox refuses them; [`VisionError::Failed`] for a unit that cannot be decoded, a picture
/// that cannot be read, or the deadline.
pub fn decode_group(
    units: &[AccessUnit],
    target: usize,
    display_aspect: f32,
    deadline: Option<Instant>,
) -> Result<Picture, VisionError> {
    decode_group_until(units, target, display_aspect, &|| {
        deadline.is_some_and(|d| Instant::now() >= d)
    })
}

/// [`decode_group`], asking `stop` before every unit: once it says so no other is decoded, and the call fails with
/// [`VisionError::Failed`].
pub fn decode_group_until(
    units: &[AccessUnit],
    target: usize,
    display_aspect: f32,
    stop: &dyn Fn() -> bool,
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
    // Whether the stream reorders is not asked: decode order is enough here.
    let config = stream::stream_config(parameters)
        .map_err(|reason| VisionError::Unsupported(reason.to_string()))?;
    let mut session = vt::DecodeSession::new(
        parameters.codec,
        parameters.width,
        parameters.height,
        config.record,
        None,
    )
    .map_err(VisionError::Unsupported)?;
    session.not_real_time();
    for unit in &units[..target] {
        if unit.wall_us < first.wall_us {
            continue;
        }
        if stop() {
            return Err(VisionError::Failed(STOPPED.to_string()));
        }
        // Decoded for the pictures that refer to it, and let go at once.
        drop(session.decode(&unit.data).map_err(VisionError::Failed)?);
    }
    if stop() {
        return Err(VisionError::Failed(STOPPED.to_string()));
    }
    let wanted = &units[target];
    let buffer = session.decode(&wanted.data).map_err(VisionError::Failed)?;
    let (width, height) = (buffer.width() & !1, buffer.height() & !1);
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(VisionError::BadGeometry);
    };
    if w < 2 || h < 2 {
        return Err(VisionError::BadGeometry);
    }
    let figures = buffer
        .figures()
        .ok_or_else(|| VisionError::Failed("picture buffer cannot be locked".to_string()))?;
    vt::check_figures(&figures, width, height)
        .map_err(|reason| VisionError::Failed(reason.to_string()))?;
    Ok(Picture::from_pixel_buffer(
        wanted.wall_us,
        wanted.sequence,
        w,
        h,
        display_aspect,
        buffer,
    ))
}
