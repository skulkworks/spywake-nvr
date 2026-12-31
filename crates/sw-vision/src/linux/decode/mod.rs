//! Camera video to pictures on Linux: on the graphics card through VA-API, else on the processor.
//!
//! [`LinuxDecoder`] keeps every promise of the Mac's `VtDecoder` (`apple/mod.rs`): what it returns for each unit is
//! decided here, and the two [`Engine`]s only decode and scale. `vaapi.rs` is the card, `software.rs` the processor.
//!
//! **Which of the two** is decided for each camera when its stream starts. The card is asked first. A camera goes to the
//! processor when there is no card, when the card does not take its stream (10-bit video, say), and for good when the card
//! fails while it runs. [`Decoding`] says where a camera is decoded, and why not on the card.
//!
//! **Pictures leave the card's memory** at the analysis size, scaled there, so little is copied. The full-size picture
//! that a camera with tiles also gets stays on the card until somebody looks at it (`picture.rs`).

mod annexb;
mod group;
mod nv12;
mod picture;
mod software;
// Its one `unsafe` is a `Send` for the card's decoder.
#[allow(unsafe_code)]
mod vaapi;

#[cfg(test)]
mod tests;

pub use group::decode_group;
pub(crate) use picture::DecodedPicture;
pub use picture::unreadable_reads;

use crate::{Decoder, Picture, VisionError, stream};
use annexb::AnnexB;
use nv12::Nv12;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use sw_media::{AccessUnit, Parameters};

/// Width of every analysis picture.
const OUTPUT_WIDTH: u16 = 640;

/// Display aspect used when analysis settings give none, as on the Mac.
const DEFAULT_ASPECT: f32 = 16.0 / 9.0;

/// Smallest and largest display aspect accepted, which keeps the picture height between 160 and 1280.
const ASPECTS: std::ops::RangeInclusive<f32> = 0.5..=4.0;

/// Pictures up to this many pixels (1080p) are sooner decoded one by one on the processor than on a card that has to be
/// opened first: 4 against 19 ms for a sub stream's key picture, 48 against 36 ms at 4K (Ryzen 9 5900XT, RX 6500 XT).
const SMALL: u32 = 1920 * 1088;

/// A card that could not be opened, or gave nothing where the processor gave nothing either, is left alone for this long.
const ASK_AGAIN: Duration = Duration::from_secs(60);

/// Most analysis pictures of one decoder alive at once.
const LIVE_LIMIT: usize = 8;

/// What decodes a camera's video.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodesOn {
    /// A graphics card, by name.
    Card(String),
    /// The processor.
    Processor,
}

/// Where a camera's video is decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoding {
    /// What decodes it.
    pub on: DecodesOn,
    /// Why some or all of the work is not on a graphics card; `None` when all of it is.
    pub because: Option<String>,
}

/// Why a decoder gave no picture.
enum Fail {
    /// The unit, or the stream: another decoder may take it.
    Stream(String),
    /// The stream, whatever its units hold: this decoder has no support for its kind.
    Unsupported(String),
    /// The card: nothing more is to be had from it.
    Card(String),
}

impl From<Fail> for VisionError {
    fn from(fail: Fail) -> Self {
        match fail {
            Fail::Unsupported(reason) => VisionError::Unsupported(reason),
            Fail::Stream(reason) | Fail::Card(reason) => VisionError::Failed(reason),
        }
    }
}

/// A decoded picture at its own size, wherever its decoder left it.
enum Decoded {
    Memory(Nv12),
    Card(kodecs_vaapi::decode::ExportedFrame),
    H265(rusty_h265::Frame),
}

impl Decoded {
    /// The picture as NV12 in memory.
    fn read(&self) -> Result<Cow<'_, Nv12>, Fail> {
        let made = match self {
            Decoded::Memory(picture) => return Ok(Cow::Borrowed(picture)),
            Decoded::Card(frame) => return vaapi::read(frame).map(Cow::Owned),
            Decoded::H265(frame) => software::from_h265(frame),
        };
        made.map(Cow::Owned)
            .ok_or_else(|| Fail::Unsupported("HEVC video that is not 4:2:0".to_string()))
    }

    fn size(&self) -> (usize, usize) {
        match self {
            Decoded::Memory(picture) => (picture.width, picture.height),
            Decoded::Card(frame) => (frame.width as usize, frame.height as usize),
            Decoded::H265(frame) => (frame.width, frame.height),
        }
    }
}

/// Decodes one stream and scales its pictures.
trait Engine: Send {
    /// Where the work is done, now.
    fn on(&self) -> &Decoding;
    /// Decodes one Annex B unit. Its picture comes out of [`next`](Self::next) with `stamp`.
    fn submit(&mut self, unit: &[u8], stamp: u64) -> Result<(), Fail>;
    /// The next picture that is due, with its unit's stamp. Asked until there is none before the next `submit`.
    fn next(&mut self) -> Result<Option<(u64, Decoded)>, Fail>;
    /// Makes every picture still held back for reordering due.
    fn flush(&mut self);
    /// The picture stretched to `to`.
    fn scale(&mut self, full: &Decoded, to: (usize, usize)) -> Result<Nv12, Fail>;
}

/// Opens an engine for a stream, or says why it cannot.
type Open = fn(&Parameters) -> Result<Box<dyn Engine>, String>;

/// The two decoders to choose from; tests put others in their place.
#[derive(Clone, Copy)]
struct Engines {
    card: Open,
    software: Open,
}

const ENGINES: Engines = Engines {
    card: vaapi::open,
    software: software::open,
};

/// The largest coded picture a stream of these parameters may have: its own size rounded up to HEVC's largest block. A
/// damaged parameter set in the stream can then not ask for the memory of 8K pictures.
fn largest(parameters: &Parameters) -> (u32, u32) {
    let side = |v: u16| u32::from(v).next_multiple_of(64);
    (side(parameters.width), side(parameters.height))
}

/// Told where a camera is decoded: when its stream starts and whenever that changes.
type Tell = Box<dyn FnMut(&Decoding) + Send>;

/// Decodes H.264 and HEVC access units into 640-wide NV12 analysis pictures.
///
/// States: after construction, after [`Decoder::reset`], after a change of parameters and after a failed decode,
/// every unit up to the next key unit returns [`VisionError::NeedKey`] and is not decoded. A stream that reorders
/// pictures returns [`VisionError::Reordered`] for every unit until its parameters change. A configuration that cannot
/// be read or a stream that no decoder takes (interlaced or 4:2:2 H.264, say) returns [`VisionError::Unsupported`] at each
/// key unit, without its card being opened again; a unit that cannot be decoded, or whose
/// picture refers to one that was lost, returns [`VisionError::Failed`].
///
/// For H.264 the first B slice decides that a stream reorders, so a few pictures may be returned before `Reordered`;
/// HEVC streams are refused at their first key unit, from the sequence parameter set.
///
/// A decoder has at most 8 analysis pictures alive at once. A picture is alive from when `decode` returns it until its
/// last clone is dropped. When 8 are alive, `decode` still decodes the unit (so later pictures stay correct), returns
/// `Ok(None)` and adds one to the [`pool_full_counter`](Self::pool_full_counter).
pub struct LinuxDecoder {
    height: u16,
    aspect: f32,
    state: State,
    /// The last parameters found to reorder, kept across `reset` so their next key unit is refused at once.
    reordering: Option<Arc<Parameters>>,
    pool_full: Arc<AtomicU64>,
    /// Held by every live picture of this decoder; its count less one is the number alive.
    live: Arc<()>,
    engines: Engines,
    one_picture: bool,
    not_on_card: Option<NotOnCard>,
    ask_again: Duration,
    tell: Option<Tell>,
    told: Option<Decoding>,
}

/// Why a camera with a card is decoded on the processor.
enum NotOnCard {
    /// No card could be opened, when it was last asked. Asked again as the stream starts, [`ASK_AGAIN`] later at the
    /// earliest: a server can be up before its card is.
    Unavailable(Instant, String),
    /// The card does not take the stream with these parameters.
    Refused(Arc<Parameters>, String),
    /// The card failed while decoding this camera, which then stays off it.
    Failed(String),
}

impl NotOnCard {
    fn reason(&self) -> String {
        match self {
            NotOnCard::Unavailable(_, reason)
            | NotOnCard::Refused(_, reason)
            | NotOnCard::Failed(reason) => reason.clone(),
        }
    }
}

enum State {
    NeedKey,
    Reordered(Arc<Parameters>),
    Decoding(Box<Active>),
}

struct Active {
    parameters: Arc<Parameters>,
    annexb: AnnexB,
    nal_len: usize,
    engine: Box<dyn Engine>,
    on_card: bool,
    /// The engine has given a picture of this stream, so a unit it cannot decode is the unit's fault.
    proved: bool,
}

impl LinuxDecoder {
    /// Makes a decoder whose pictures are 640 wide at `display_aspect` (width / height), 16:9 when `None`.
    ///
    /// The height is `640 / display_aspect` rounded to an even number: 360 for 16:9, 480 for 4:3. Returns
    /// [`VisionError::BadGeometry`] for an aspect that is not finite or is outside 0.5 to 4.0. No card is opened before
    /// the first key unit.
    pub fn new(display_aspect: Option<f32>) -> Result<Self, VisionError> {
        Self::with_engines(display_aspect, ENGINES)
    }

    fn with_engines(display_aspect: Option<f32>, engines: Engines) -> Result<Self, VisionError> {
        let aspect = display_aspect.unwrap_or(DEFAULT_ASPECT);
        if !aspect.is_finite() || !ASPECTS.contains(&aspect) {
            return Err(VisionError::BadGeometry);
        }
        // Within ASPECTS the value is between 80 and 640, so the conversion cannot truncate.
        let half = (f32::from(OUTPUT_WIDTH) / aspect / 2.0).round() as u16;
        Ok(Self {
            height: half.saturating_mul(2),
            aspect,
            state: State::NeedKey,
            reordering: None,
            pool_full: Arc::new(AtomicU64::new(0)),
            live: Arc::new(()),
            engines,
            one_picture: false,
            not_on_card: None,
            ask_again: ASK_AGAIN,
            tell: None,
            told: None,
        })
    }

    /// Has `tell` called with where this camera is decoded: when its first stream starts, and whenever that changes.
    pub fn on_change(mut self, tell: impl FnMut(&Decoding) + Send + 'static) -> Self {
        self.tell = Some(Box::new(tell));
        self
    }

    /// For a decoder made for a single picture: a small one is decoded on the processor, whatever cards there are.
    pub fn for_one_picture(mut self) -> Self {
        self.one_picture = true;
        self
    }

    /// Count of units decoded but not output because 8 pictures of this decoder were alive.
    pub fn pool_full_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.pool_full)
    }

    /// Starts decoding at a key unit with new parameters, on the card unless this camera is off it.
    fn start(&mut self, parameters: &Arc<Parameters>) -> Result<(), VisionError> {
        if self
            .reordering
            .as_ref()
            .is_some_and(|known| same(known, parameters))
        {
            self.state = State::Reordered(Arc::clone(parameters));
            return Err(VisionError::Reordered);
        }
        let unsupported = |reason: &str| VisionError::Unsupported(reason.to_string());
        let config = stream::stream_config(parameters).map_err(unsupported)?;
        if config.reorders {
            self.reordering = Some(Arc::clone(parameters));
            self.state = State::Reordered(Arc::clone(parameters));
            return Err(VisionError::Reordered);
        }
        let annexb = AnnexB::new(parameters, &config, true).map_err(unsupported)?;
        let pixels = u32::from(parameters.width) * u32::from(parameters.height);
        let try_card = match &self.not_on_card {
            _ if self.one_picture && pixels <= SMALL => false,
            None => true,
            Some(NotOnCard::Unavailable(asked, _)) => asked.elapsed() >= self.ask_again,
            Some(NotOnCard::Refused(refused, _)) => !same(refused, parameters),
            Some(NotOnCard::Failed(_)) => false,
        };
        let card = try_card.then(|| (self.engines.card)(parameters));
        let (engine, on_card) = match card {
            Some(Ok(engine)) => {
                self.not_on_card = None;
                (engine, true)
            }
            other => {
                if let Some(Err(reason)) = other {
                    self.not_on_card = Some(NotOnCard::Unavailable(Instant::now(), reason));
                }
                let software =
                    (self.engines.software)(parameters).map_err(VisionError::Unsupported)?;
                (software, false)
            }
        };
        self.state = State::Decoding(Box::new(Active {
            parameters: Arc::clone(parameters),
            annexb,
            nal_len: config.nal_len,
            engine,
            on_card,
            proved: false,
        }));
        Ok(())
    }

    /// Passes on where the camera is decoded, if that is news.
    fn say(&mut self) {
        let (State::Decoding(active), Some(tell)) = (&self.state, &mut self.tell) else {
            return;
        };
        let mut now = active.engine.on().clone();
        if !active.on_card {
            now.because = self.not_on_card.as_ref().map(NotOnCard::reason);
        }
        if self.told.as_ref() != Some(&now) {
            tell(&now);
            self.told = Some(now);
        }
    }

    /// Decodes one unit, on the processor if the card turns out not to be up to it. Failures need not reset the state:
    /// [`Self::decode_any`] does that for all of them.
    fn decode_unit(
        &mut self,
        unit: &AccessUnit,
        keep_native: bool,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        let changed = match &self.state {
            State::NeedKey => true,
            State::Reordered(p) => !same(p, &unit.parameters),
            State::Decoding(active) => !same(&active.parameters, &unit.parameters),
        };
        if changed {
            self.state = State::NeedKey;
            if !unit.key {
                return Err(VisionError::NeedKey);
            }
            self.start(&unit.parameters)?;
        }
        let active = match &mut self.state {
            State::Decoding(active) => active,
            State::Reordered(_) => return Err(VisionError::Reordered),
            State::NeedKey => return Err(VisionError::NeedKey),
        };
        let b_slice = stream::scan_unit(&unit.data, active.nal_len, unit.parameters.codec)
            .map_err(|reason| VisionError::Failed(reason.to_string()))?;
        if b_slice {
            // H.264 parameter sets need not say whether a stream reorders, so the first B slice decides.
            self.reordering = Some(Arc::clone(&unit.parameters));
            self.state = State::Reordered(Arc::clone(&unit.parameters));
            return Err(VisionError::Reordered);
        }
        let (on_card, proved) = (active.on_card, active.proved);
        let why = match self.picture(unit, keep_native) {
            Ok(picture) => return Ok(picture),
            Err(Fail::Card(reason)) if on_card => NotOnCard::Failed(reason),
            Err(Fail::Stream(reason) | Fail::Unsupported(reason)) if on_card && !proved => {
                NotOnCard::Refused(Arc::clone(&unit.parameters), reason)
            }
            Err(e) => return Err(e.into()),
        };
        let reason = why.reason();
        let card_failed = matches!(why, NotOnCard::Failed(_));
        self.not_on_card = Some(why);
        if !unit.key {
            return Err(VisionError::Failed(reason));
        }
        self.start(&unit.parameters)?;
        self.picture(unit, keep_native).map_err(|e| {
            // A unit that neither decoder takes is damaged, which says nothing about the card. A kind of stream that
            // neither supports stays off it.
            if !card_failed && !matches!(e, Fail::Unsupported(_)) {
                self.not_on_card = Some(NotOnCard::Unavailable(Instant::now(), reason));
            }
            e.into()
        })
    }

    /// Decodes one unit with the engine in use, and scales its picture.
    fn picture(
        &mut self,
        unit: &AccessUnit,
        keep_native: bool,
    ) -> Result<Option<(Picture, Option<Picture>)>, Fail> {
        let State::Decoding(active) = &mut self.state else {
            return Ok(None);
        };
        let Active { annexb, engine, .. } = active.as_mut();
        engine.submit(annexb.unit(unit), unit.sequence)?;
        let mut mine = None;
        while let Some((stamp, picture)) = engine.next()? {
            // Another unit's picture never carries this one's time.
            if stamp == unit.sequence {
                mine = Some(picture);
            }
        }
        let full =
            mine.ok_or_else(|| Fail::Stream("the decoder returned no picture".to_string()))?;
        // Pictures are made only here, on the decoding thread, so the count cannot rise between this check and the
        // new picture; pictures dropped on other threads can only lower it.
        if Arc::strong_count(&self.live).saturating_sub(1) >= LIVE_LIMIT {
            self.pool_full.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        let size = (usize::from(OUTPUT_WIDTH), usize::from(self.height));
        let full_range = annexb.full_range();
        let mut small = engine.scale(&full, size)?;
        if full_range {
            small.limit_range();
        }
        active.proved = true;
        let picture = Picture::from_decoded(
            unit.wall_us,
            unit.sequence,
            (OUTPUT_WIDTH, self.height),
            self.aspect,
            DecodedPicture::ready(small, Some(Arc::clone(&self.live))),
        );
        let native = if !keep_native {
            None
        } else if full.size() == size {
            // The coded size is the analysis size: the same picture serves as both.
            Some(picture.clone())
        } else {
            let side = |v: usize| {
                u16::try_from(v)
                    .ok()
                    .filter(|v| *v >= 2 && v.is_multiple_of(2))
            };
            let (width, height) = full.size();
            side(width).zip(side(height)).map(|size| {
                Picture::from_decoded(
                    unit.wall_us,
                    unit.sequence,
                    size,
                    self.aspect,
                    DecodedPicture::unread(full, full_range),
                )
            })
        };
        self.say();
        Ok(Some((picture, native)))
    }

    fn decode_any(
        &mut self,
        unit: &AccessUnit,
        keep_native: bool,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        let result = self.decode_unit(unit, keep_native);
        // The one place a failure sends the decoder back to waiting for a key.
        if matches!(
            result,
            Err(VisionError::Failed(_) | VisionError::Unsupported(_))
        ) {
            self.state = State::NeedKey;
        }
        result
    }
}

/// True if two units share their parameters: the same `Arc`, or equal contents.
fn same(a: &Arc<Parameters>, b: &Arc<Parameters>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

impl Decoder for LinuxDecoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, VisionError> {
        self.decode_any(unit, false).map(|o| o.map(|(p, _)| p))
    }

    fn decode_with_native(
        &mut self,
        unit: &AccessUnit,
    ) -> Result<Option<(Picture, Option<Picture>)>, VisionError> {
        self.decode_any(unit, true)
    }

    fn reset(&mut self) {
        self.state = State::NeedKey;
    }
}
