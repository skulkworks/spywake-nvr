//! The hardware's H.264 encoder, for the version of a recording that every browser plays (`playable.rs`): a VideoToolbox
//! compression session that isn't real time, and how the recording's colours are meant, which the result says too.

use super::vt::PixelBuffer;
use crate::playable::Timed;
use crate::stream;
use cidre::{arc, cf, cm, os, vt};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use sw_media::{Codec, Parameters};

/// Pictures the encoder may hold at once.
const IN_FLIGHT: usize = 2;
/// Ticks a second of the encoder's times.
const RATE: i32 = 90_000;

/// How a stream's colours are meant and its pixels' aspect, read from its parameter sets by CoreMedia. What a stream doesn't say
/// stays unsaid, so a player makes of the result what it makes of the recording.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Look {
    matrix: Option<Meant>,
    primaries: Option<Meant>,
    transfer: Option<Meant>,
    full_range: bool,
    /// Across and down.
    pub aspect: (u32, u32),
}

/// One of CoreVideo's names and its number in H.264, H.265 and MP4 (ITU-T H.273).
#[derive(Clone, Debug, PartialEq)]
struct Meant {
    name: arc::R<cf::String>,
    number: u16,
}

/// The names CoreVideo has for H.273's numbers; any other counts as unsaid in the file's `colr` box.
const MATRICES: [(&str, u16); 4] = [
    ("ITU_R_709_2", 1),
    ("ITU_R_601_4", 6),
    ("SMPTE_240M_1995", 7),
    ("ITU_R_2020", 9),
];
const PRIMARIES: [(&str, u16); 5] = [
    ("ITU_R_709_2", 1),
    ("EBU_3213", 5),
    ("SMPTE_C", 6),
    ("ITU_R_2020", 9),
    ("P3_D65", 12),
];
const TRANSFERS: [(&str, u16); 7] = [
    ("ITU_R_709_2", 1),
    ("SMPTE_240M_1995", 7),
    ("Linear", 8),
    ("IEC_sRGB", 13),
    ("ITU_R_2020", 14),
    ("SMPTE_ST_2084_PQ", 16),
    ("ITU_R_2100_HLG", 18),
];
const UNSAID: u16 = 2;

impl Look {
    /// What the stream with these parameters says.
    pub(super) fn of(parameters: &Parameters, record: &[u8]) -> Self {
        let mut look = Self {
            aspect: (1, 1),
            ..Self::default()
        };
        if let Some(format) = described(record, parameters.codec) {
            use cm::FormatDescExtKey as Key;
            let text = |key: &Key, names: &[(&str, u16)]| {
                let name = format.ext(key)?.try_as_string()?.retained();
                let told = name.to_string();
                let number = names.iter().find(|(n, _)| *n == told);
                let number = number.map_or(UNSAID, |(_, number)| *number);
                Some(Meant { name, number })
            };
            look.matrix = text(Key::ycbcr_matrix(), &MATRICES);
            look.primaries = text(Key::color_primaries(), &PRIMARIES);
            look.transfer = text(Key::transfer_fn(), &TRANSFERS);
            look.full_range = format
                .ext(Key::full_range_video())
                .and_then(|v| v.try_as_boolean())
                .is_some_and(|v| v.value());
            look.aspect = aspect(&format).unwrap_or((1, 1));
        }
        // A file's own `pasp` box comes before what the stream says.
        if let Some(aspect) = stream::pixel_aspect(parameters) {
            look.aspect = aspect;
        }
        if look.aspect.0 == 0 || look.aspect.1 == 0 {
            look.aspect = (1, 1);
        }
        look
    }

    /// BT.601 or BT.709, in full or video range, or with no word on the matrix.
    #[cfg(test)]
    pub(super) fn for_test(matrix: Option<bool>, full_range: bool) -> Self {
        use cidre::cv::image_buf_attach::ycbcr_matrix;
        let matrix = matrix.map(|is_709| match is_709 {
            true => (ycbcr_matrix::itu_r_709_2(), 1),
            false => (ycbcr_matrix::itu_r_601_4(), 6),
        });
        Self {
            matrix: matrix.map(|(name, number)| Meant {
                name: name.retained(),
                number,
            }),
            full_range,
            aspect: (1, 1),
            ..Self::default()
        }
    }

    /// The file's `colr` box, for players that don't read the stream's own description; empty when there is nothing to say.
    fn colr(&self) -> Vec<u8> {
        if self.matrix.is_none() && self.primaries.is_none() && self.transfer.is_none() {
            return Vec::new();
        }
        let number = |m: &Option<Meant>| m.as_ref().map_or(UNSAID, |m| m.number).to_be_bytes();
        let mut colr = Vec::with_capacity(19);
        colr.extend_from_slice(&19u32.to_be_bytes());
        colr.extend_from_slice(b"colrnclx");
        colr.extend_from_slice(&number(&self.primaries));
        colr.extend_from_slice(&number(&self.transfer));
        colr.extend_from_slice(&number(&self.matrix));
        colr.push(u8::from(self.full_range) << 7);
        colr
    }
}

/// CoreMedia's description of a stream from its parameter sets, which it reads, unlike a whole configuration record.
fn described(record: &[u8], codec: Codec) -> Option<arc::R<cm::VideoFormatDesc>> {
    let sets = stream::parameter_sets(record, codec)?;
    let (at, long): (Vec<_>, Vec<_>) = sets.iter().map(|s| (s.as_ptr(), s.len())).unzip();
    match (codec, at.as_slice(), long.as_slice()) {
        (Codec::H264, [sps, pps], [sps_long, pps_long]) => {
            cm::VideoFormatDesc::with_h264_param_sets(&[*sps, *pps], &[*sps_long, *pps_long], 4)
        }
        (Codec::H264, ..) => return None,
        (Codec::H265, ..) => {
            cm::VideoFormatDesc::with_hevc_param_sets(at.len(), &at, &long, 4, None)
        }
    }
    .ok()
}

fn aspect(format: &cm::VideoFormatDesc) -> Option<(u32, u32)> {
    use cidre::cv::image_buf_attach::aspect_ratio_keys as keys;
    let both = format
        .ext(cm::FormatDescExtKey::pixel_aspect_ratio())?
        .try_as_raw_dictionary()?;
    let side = |key: &cf::String| {
        let side = both.value(key)?.try_as_number()?.to_i32()?;
        u32::try_from(side).ok()
    };
    Some((
        side(keys::horizontal_spacing())?,
        side(keys::vertical_spacing())?,
    ))
}

/// What the encoder's callback fills.
#[derive(Default)]
struct Out {
    pictures: VecDeque<Timed>,
    /// Pictures the encoder is done with, whatever became of them.
    done: usize,
    record: Option<Vec<u8>>,
    failed: Option<i32>,
}

extern "C" fn on_encoded(
    out: *mut Mutex<Out>,
    _frame: *mut c_void,
    status: os::Status,
    _flags: vt::EncodeInfoFlags,
    sample: Option<&cm::SampleBuf>,
) {
    // SAFETY: `out` is `Arc::as_ptr` of the collector owned by the `Encoder` that made the session. The session is invalidated
    // in `Encoder::drop` before that `Arc` is released, and after that VideoToolbox makes no more callbacks. Only shared
    // access is taken, through the mutex.
    let Some(out) = (unsafe { out.cast_const().as_ref() }) else {
        return;
    };
    let mut out = lock(out);
    out.done += 1;
    if status.0 != 0 {
        out.failed.get_or_insert(status.0);
        return;
    }
    // None for a picture it left out.
    let Some(sample) = sample else { return };
    let copied = sample.data_buf().and_then(|block| {
        let mut data = vec![0u8; block.data_len()];
        block.copy_to(0, &mut data).ok().map(|()| data)
    });
    let Some(data) = copied else {
        out.failed.get_or_insert(-1);
        return;
    };
    if out.record.is_none() {
        out.record = sample.format_desc().and_then(|f| f.avcc());
    }
    let (key, tick) = (sample.is_key_frame(), sample.pts().value);
    out.pictures.push_back(Timed { data, key, tick });
}

fn lock(out: &Mutex<Out>) -> MutexGuard<'_, Out> {
    out.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An H.264 High encoder for one size. Times are ticks of 90 kHz, pictures come out in the order they went in.
pub(super) struct Encoder {
    session: arc::R<vt::CompressionSession>,
    out: Arc<Mutex<Out>>,
    width: u16,
    height: u16,
    colr: Vec<u8>,
    /// The times of the pictures sent, the last ones only.
    sent: VecDeque<i64>,
    count: usize,
    force: arc::R<cf::DictionaryOf<cf::String, cf::Type>>,
}

fn status(what: &str, e: os::Error) -> String {
    format!("{what} (status {})", e.0.get())
}

/// A compression session on the hardware's encoder; an error where there is none.
fn session(
    width: u16,
    height: u16,
    out: *mut Mutex<Out>,
) -> Result<arc::R<vt::CompressionSession>, String> {
    let required = vt::video_encoder_spec_keys::require_hw_accelerated_video_encoder();
    let spec = cf::Dictionary::with_keys_values(
        &[required.as_ref()],
        &[cf::Boolean::value_true().as_ref()],
    )
    .ok_or("could not build the encoder specification")?;
    vt::CompressionSession::new(
        u32::from(width),
        u32::from(height),
        cm::VideoCodec::H264,
        Some(&spec),
        None,
        None,
        (!out.is_null()).then_some(on_encoded as vt::compression::session::OutputCallback<_>),
        out,
    )
    .map_err(|e| status("no hardware encoder", e))
}

/// Whether this Mac has a hardware encoder for H.264 at 1080p.
pub(super) fn has_encoder() -> bool {
    session(1920, 1080, std::ptr::null_mut()).is_ok_and(|mut session| {
        session.invalidate();
        true
    })
}

impl Encoder {
    pub(super) fn new(
        (width, height): (u16, u16),
        bits: u32,
        fps: u32,
        look: &Look,
    ) -> Result<Self, String> {
        use vt::compression_props::{keys, profile_level::h264};
        let out = Arc::new(Mutex::new(Out::default()));
        let mut session = session(width, height, Arc::as_ptr(&out).cast_mut())?;
        let (yes, no) = (cf::Boolean::value_true(), cf::Boolean::value_false());
        let whole = |v: u32| cf::Number::from_i64(i64::from(v));
        let mut set = |what: &str, key: &cf::String, value: &cf::Type| {
            session
                .set_prop(key, Some(value))
                .map_err(|e| status(&format!("the encoder refused {what}"), e))
        };
        set("the profile", keys::profile_lvl(), h264::high_auto_lvl())?;
        set("the bit rate", keys::avarage_bit_rate(), &whole(bits))?;
        // Every player shows pictures in the order they come then, and the file needs no second times.
        set("the order", keys::allow_frame_reordering(), no)?;
        // `encode` says where key pictures go.
        set(
            "the key pictures",
            keys::max_key_frame_interval(),
            &whole(100_000),
        )?;
        // Hints, which an encoder may do without.
        let _ = set("", keys::real_time(), no);
        let _ = set("", keys::maximize_power_efficiecy(), yes);
        let _ = set("", keys::expected_frame_rate(), &whole(fps));
        for (what, key, meant) in [
            ("the matrix", keys::ycbcr_matrix(), &look.matrix),
            ("the primaries", keys::color_primaries(), &look.primaries),
            ("the transfer function", keys::transfer_fn(), &look.transfer),
        ] {
            if let Some(meant) = meant {
                set(what, key, &meant.name)?;
            }
        }
        session
            .prepare()
            .map_err(|e| status("the encoder could not start", e))?;
        Ok(Self {
            session,
            out,
            width,
            height,
            colr: look.colr(),
            sent: VecDeque::new(),
            count: 0,
            force: cf::DictionaryOf::with_keys_values(
                &[vt::compression_props::frame_keys::force_key_frame()],
                &[yes.as_ref()],
            ),
        })
    }

    /// Hands over a picture shown from `tick` to `end`. Waits while the encoder holds more than a few.
    pub(super) fn encode(
        &mut self,
        picture: &PixelBuffer,
        tick: i64,
        end: i64,
        key: bool,
    ) -> Result<(), String> {
        picture
            .with_cv(|image| {
                self.session.encode_frame(
                    image,
                    cm::Time::new(tick, RATE),
                    cm::Time::new(end - tick, RATE),
                    key.then_some(&self.force),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            })
            .map_err(|e| status("the encoder refused a picture", e))?;
        self.sent.push_back(tick);
        self.count += 1;
        if self.sent.len() > IN_FLIGHT
            && let Some(oldest) = self.sent.pop_front()
            && self.count - lock(&self.out).done > IN_FLIGHT
        {
            self.session
                .complete_frames(cm::Time::new(oldest, RATE))
                .map_err(|e| status("the encoder failed", e))?;
        }
        Ok(())
    }

    /// Waits for everything handed over.
    pub(super) fn finish(&mut self) -> Result<(), String> {
        self.session
            .complete_all()
            .map_err(|e| status("the encoder failed", e))
    }

    /// The next picture that is done.
    pub(super) fn next(&mut self) -> Result<Option<Timed>, String> {
        let mut out = lock(&self.out);
        match out.failed {
            Some(status) => Err(format!("the encoder failed (status {status})")),
            None => Ok(out.pictures.pop_front()),
        }
    }

    /// What a file says of the pictures, and the codec's name; `None` before the first one is done.
    pub(super) fn parameters(&self) -> Option<(Parameters, String)> {
        let record = lock(&self.out).record.clone()?;
        let [profile, fits, level] = *record.get(1..4)?.first_chunk()?;
        let (width, height) = (self.width, self.height);
        let entry = stream::sample_entry(Codec::H264, width, height, &record, &self.colr);
        let parameters = Parameters {
            codec: Codec::H264,
            sample_entry: entry.into(),
            width,
            height,
        };
        Some((
            parameters,
            format!("avc1.{profile:02x}{fits:02x}{level:02x}"),
        ))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // Before `out` is released, so that no callback can follow.
        self.session.invalidate();
    }
}
