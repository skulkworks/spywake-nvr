//! Decoding and scaling on the graphics card through VA-API.
//!
//! libva is opened when the first card is, so the server starts without it. Each step falls back by itself: a driver
//! without a video processor has its pictures scaled on the processor, and one that does not hand out its pictures has
//! them read back first.

use super::nv12::{Nv12, Scaler};
use super::{Decoded, DecodesOn, Decoding, Engine, Fail};
use kodecs_vaapi::decode::{Config, DecodeError, DecodeErrorKind, Decoder, ExportedFrame};
use kodecs_vaapi::dmabuf::{DmaBuf, Plane};
use kodecs_vaapi::vpp::Processor;
use kodecs_vaapi::{Display, DrmDeviceIterator, Surface, UsageHint};
use kodecs_vaapi::{VA_FOURCC_NV12, VA_RT_FORMAT_YUV420, VA_STATUS_ERROR_DECODING_ERROR};
use std::path::{Path, PathBuf};
use sw_media::{Codec, Parameters};

/// Names the graphics card to use (`/dev/dri/renderD129`), or `none` to decode on the processor. Unset: the first card
/// that decodes the stream.
const NODE: &str = "SPYWAKE_RENDER_NODE";

/// One stream's decoder on a card.
// Fields drop in this order: what was made on a display before the display.
struct Card {
    decoder: Decoder,
    /// Between a large picture and the analysis size, on the processor's display.
    halves: Vec<Surface<()>>,
    /// The card's scaler; `None` when the driver has none, or it failed.
    processor: Option<Processor>,
    scaler: Scaler,
    /// False once the driver refused to hand out a picture: they are then read back whole.
    exports: bool,
    on: Decoding,
}

// SAFETY: `kodecs_vaapi`'s decoder, processor and surfaces are not `Send` only because they share their own state through
// `Rc` and `Cell`. None of those `Rc`s leaves this struct: the pictures that do (`ExportedFrame`) are `Send` themselves.
// So the whole of it moves to another thread together, and every call takes `&mut self`. libva allows a display's calls
// from any thread.
unsafe impl Send for Card {}

/// Opens a decoder for `parameters` on the first card that has one; the error says why each card has not.
pub(super) fn open(parameters: &Parameters) -> Result<Box<dyn Engine>, String> {
    let nodes: Vec<PathBuf> = match std::env::var_os(NODE) {
        Some(node) if node == "none" => return Err(format!("{NODE} is none")),
        Some(node) => vec![node.into()],
        None => DrmDeviceIterator::default().collect(),
    };
    if nodes.is_empty() {
        return Err("no graphics card".to_string());
    }
    let mut refused = Vec::new();
    for node in nodes {
        match open_node(&node, parameters) {
            Ok(card) => return Ok(Box::new(card)),
            Err(e) => refused.push(format!("{}: {e}", node.display())),
        }
    }
    Err(refused.join("; "))
}

fn open_node(node: &Path, parameters: &Parameters) -> Result<Card, String> {
    let mut config = Config::new();
    config.device = Some(node.to_path_buf());
    config.max_size = Some(super::largest(parameters));
    config.codec = match parameters.codec {
        Codec::H264 => kodecs_vaapi::Codec::H264,
        Codec::H265 => kodecs_vaapi::Codec::H265,
    };
    let decoder = Decoder::new(config).map_err(|e| one_line(&text(e)))?;
    let (processor, because) = match Processor::new(node) {
        Ok(processor) => (Some(processor), None),
        Err(e) => (None, Some(no_scaler(&format!("{e:#}")))),
    };
    let vendor = match &processor {
        Some(processor) => processor.display().query_vendor_string().ok(),
        None => Display::open_drm_display(node)
            .ok()
            .and_then(|display| display.query_vendor_string().ok()),
    };
    let name = vendor.map_or_else(|| node.display().to_string(), |v| card_name(&v));
    Ok(Card {
        decoder,
        halves: Vec::new(),
        processor,
        scaler: Scaler::new(),
        exports: true,
        on: Decoding {
            on: DecodesOn::Card(name),
            because,
        },
    })
}

fn no_scaler(reason: &str) -> String {
    format!(
        "the card cannot scale pictures, so the processor does: {}",
        one_line(reason)
    )
}

/// The card's name in a driver's own description of itself: `Mesa Gallium driver 26.2.5 for AMD Radeon RX 6500 XT
/// (radeonsi, navi24, ...)` and `Intel iHD driver for Intel(R) Gen Graphics - 24.1.0 ()`.
fn card_name(vendor: &str) -> String {
    let name = vendor.split_once(" for ").map_or(vendor, |(_, name)| name);
    // The driver's details follow in brackets, after a space: `Intel(R)` is part of a name.
    let name = name.split(" (").next().unwrap_or(name);
    name.split(" - ").next().unwrap_or(name).trim().to_string()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What is at fault: the card, or the stream.
fn fail(e: &DecodeError) -> Fail {
    let reason = one_line(&format!("{e:#}"));
    match &e.kind {
        // The driver's way to say that the bytes do not decode.
        DecodeErrorKind::Driver(status)
            if status.va_status() as u32 == VA_STATUS_ERROR_DECODING_ERROR =>
        {
            Fail::Stream(reason)
        }
        DecodeErrorKind::Driver(_) | DecodeErrorKind::Surface => Fail::Card(reason),
        _ => Fail::Stream(reason),
    }
}

/// Reads a picture out of the card's memory.
pub(super) fn read(frame: &ExportedFrame) -> Result<Nv12, Fail> {
    let read = frame
        .download()
        .map_err(|e| Fail::Card(one_line(&format!("could not read the picture: {e:#}"))))?;
    packed((read.width, read.height), read.data)
}

fn packed((width, height): (u32, u32), data: Vec<u8>) -> Result<Nv12, Fail> {
    Nv12::from_packed(width as usize, height as usize, data)
        .ok_or_else(|| Fail::Card("the picture read back has the wrong size".to_string()))
}

impl Engine for Card {
    fn on(&self) -> &Decoding {
        &self.on
    }

    fn submit(&mut self, unit: &[u8], stamp: u64) -> Result<(), Fail> {
        self.decoder.submit(unit, stamp).map_err(|e| fail(&e))
    }

    fn next(&mut self) -> Result<Option<(u64, Decoded)>, Fail> {
        if self.exports {
            match self.decoder.receive_exported() {
                Ok(frame) => return Ok(frame.map(|f| (f.timestamp, Decoded::Card(f)))),
                // The picture stays queued, to be read back below.
                Err(e) if matches!(e.kind, DecodeErrorKind::Surface) => self.exports = false,
                Err(e) => return Err(fail(&e)),
            }
        }
        let mut data = Vec::new();
        let Some(info) = self.decoder.receive(&mut data).map_err(|e| fail(&e))? else {
            return Ok(None);
        };
        let picture = packed((info.width, info.height), data)?;
        Ok(Some((info.timestamp, Decoded::Memory(picture))))
    }

    fn flush(&mut self) {
        self.decoder.flush();
    }

    fn scale(&mut self, full: &Decoded, to: (usize, usize)) -> Result<Nv12, Fail> {
        if let Decoded::Card(frame) = full
            && (frame.width as usize, frame.height as usize) != to
            && let Some(processor) = &self.processor
        {
            match shrink(processor, &mut self.halves, frame, to) {
                Ok(small) => return read(&small),
                // Scaled on the processor from here on; a card that is gone fails in the read below.
                Err(reason) => {
                    self.on.because = Some(no_scaler(&reason));
                    self.halves.clear();
                    self.processor = None;
                }
            }
        }
        let full = full.read()?;
        if (full.width, full.height) == to {
            return Ok(full.into_owned());
        }
        self.scaler.scale(&full, to).map_err(Fail::Card)
    }
}

/// `frame` stretched to `to` by the card's video processor, through `halves`, which are kept for the next picture.
fn shrink(
    processor: &Processor,
    halves: &mut Vec<Surface<()>>,
    frame: &ExportedFrame,
    to: (usize, usize),
) -> Result<ExportedFrame, String> {
    let source = processor.import(buffer(frame)?).map_err(text)?;
    let side = |v: usize| u32::try_from(v).map_err(text);
    let to = (side(to.0)?, side(to.1)?);
    let sizes = half_sizes((frame.width, frame.height), to);
    if halves.iter().map(Surface::size).ne(sizes.iter().copied()) {
        *halves = sizes
            .into_iter()
            .map(|size| nv12(processor, size))
            .collect::<Result<_, _>>()?;
    }
    let mut last: Option<&Surface<()>> = None;
    for half in halves.iter() {
        match last {
            None => processor.blit(&source, half, None, None),
            Some(before) => processor.blit(before, half, None, None),
        }
        .map_err(text)?;
        last = Some(half);
    }
    match last {
        None => processor.resize(&source, to, None, None),
        Some(half) => processor.resize(half, to, None, None),
    }
    .map_err(text)
}

/// An error and what caused it.
fn text(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

/// The sizes a picture goes through on its way from `from` to `to`: halved while it stays at least as large. The video
/// processor reads 4 source pixels for each it makes, so a larger step skips pixels and turns fine detail into noise.
fn half_sizes(from: (u32, u32), to: (u32, u32)) -> Vec<(u32, u32)> {
    let half = |(w, h): (u32, u32)| ((w / 2) & !1, (h / 2) & !1);
    std::iter::successors(Some(half(from)), |&s| Some(half(s)))
        .take_while(|s| s.0 >= to.0 && s.1 >= to.1 && *s != to)
        .collect()
}

fn nv12(processor: &Processor, (width, height): (u32, u32)) -> Result<Surface<()>, String> {
    let hint = UsageHint::USAGE_HINT_VPP_WRITE | UsageHint::USAGE_HINT_VPP_READ;
    processor
        .display()
        .create_surfaces(
            VA_RT_FORMAT_YUV420,
            Some(VA_FOURCC_NV12),
            width,
            height,
            Some(hint),
            vec![()],
        )
        .ok()
        .and_then(|mut made| made.pop())
        .ok_or_else(|| format!("no room for a {width}x{height} picture"))
}

/// The decoder's own picture as a buffer the video processor's display can take; only descriptors are copied.
fn buffer(frame: &ExportedFrame) -> Result<DmaBuf, String> {
    let mut objects = frame.objects();
    // A `DmaBuf` is one buffer with both planes in it.
    let (Some(object), None, [layer]) = (objects.next(), objects.next(), frame.layers()) else {
        return Err("the driver hands out a picture in several parts".to_string());
    };
    Ok(DmaBuf {
        drm_format: layer.drm_format,
        modifier: object.modifier,
        width: frame.width,
        height: frame.height,
        planes: (0..(layer.num_planes as usize).min(4))
            .map(|i| Plane {
                offset: layer.offset[i],
                pitch: layer.pitch[i],
            })
            .collect(),
        fd: object.try_clone_fd().map_err(text)?,
        color: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_pictures_are_halved_and_sub_streams_are_not() {
        let to = (640, 360);
        assert_eq!(half_sizes((3840, 2160), to), [(1920, 1080), (960, 540)]);
        assert_eq!(half_sizes((2560, 1440), to), [(1280, 720)]);
        assert_eq!(half_sizes((1280, 720), to), []);
        assert_eq!(half_sizes((704, 480), to), []);
    }

    #[test]
    fn a_card_is_named_without_its_driver() {
        for (vendor, name) in [
            (
                "Mesa Gallium driver 26.2.5-arch1.1 for AMD Radeon RX 6500 XT (radeonsi, navi24, ACO, DRM 3.64)",
                "AMD Radeon RX 6500 XT",
            ),
            (
                "Intel iHD driver for Intel(R) Gen Graphics - 24.1.0 ()",
                "Intel(R) Gen Graphics",
            ),
            ("VDPAU backend", "VDPAU backend"),
        ] {
            assert_eq!(card_name(vendor), name);
        }
    }
}
