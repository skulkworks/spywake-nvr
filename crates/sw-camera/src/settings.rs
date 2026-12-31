//! Profile settings and the evidence used to decide whether a change is supported.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// Video profile and device-wide fields understood by the drivers.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    /// Video compression format.
    Codec,
    /// Width and height in pixels.
    Resolution,
    /// Configured frames per second.
    Fps,
    /// Bitrate cap in decimal kilobits per second.
    CapKbps,
    /// Constant or variable bitrate control.
    Mode,
    /// Device-specific encoder quality.
    Quality,
    /// Configured distance between intra frames, in frames.
    GopFrames,
    /// Vendor adaptive codec switch.
    SmartCodec,
    /// Burned-in clock switch.
    ClockOverlay,
    /// Burned-in channel title switch.
    TitleOverlay,
    /// Camera time server.
    NtpServer,
    /// Device-wide NTP enable switch when reported separately.
    NtpEnabled,
}
/// One setting expressed in the units named by its field.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Value {
    /// Pixel width and height.
    Size([u32; 2]),
    /// Numeric field, including fractional frame rates.
    Number(f64),
    /// Codec, bitrate mode or server.
    Text(String),
    /// On or off.
    Bool(bool),
}
impl Value {
    /// Finite numeric value.
    pub fn number(&self) -> Option<f64> {
        if let Self::Number(n) = self {
            Some(*n)
        } else {
            None
        }
    }
    /// Pixel dimensions.
    pub fn size(&self) -> Option<[u32; 2]> {
        if let Self::Size(v) = self {
            Some(*v)
        } else {
            None
        }
    }
    /// String field.
    pub fn text(&self) -> Option<&str> {
        if let Self::Text(s) = self {
            Some(s)
        } else {
            None
        }
    }
}
/// A partial set of settings. Absence means unknown or unrequested.
pub type Settings = BTreeMap<Field, Value>;
/// Values an individual profile advertises.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// Enumerated options.
    Choices(Vec<Value>),
    /// Inclusive numeric bounds, optionally restricted to integral values.
    Range {
        /// Lower bound.
        min: f64,
        /// Upper bound.
        max: f64,
        /// Require integral values.
        integer: bool,
    },
    /// A single NTP hostname or IP literal.
    Server,
}
impl Support {
    /// Test a request against the camera's options.
    pub fn accepts(&self, v: &Value) -> bool {
        match self {
            Self::Choices(c) => c.contains(v),
            Self::Range { min, max, integer } => v.number().is_some_and(|n| {
                n.is_finite() && n >= *min && n <= *max && (!integer || n.fract() == 0.)
            }),
            Self::Server => v.text().is_some_and(|s| {
                s.parse::<std::net::IpAddr>().is_ok()
                    || (!s.is_empty()
                        && s.len() <= 253
                        && s.split('.').all(|l| {
                            !l.is_empty()
                                && l.len() <= 63
                                && !l.starts_with('-')
                                && !l.ends_with('-')
                                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        }))
            }),
        }
    }
}
/// Per-field supported values.
pub type Options = BTreeMap<Field, Support>;
/// Fractional bounding box measured from the top left corner.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Overlay {
    /// Clock or title.
    pub field: Field,
    /// Whether encoded into the video.
    pub enabled: bool,
    /// Left, top, right, bottom if known.
    pub rect: Option<[f64; 4]>,
}
/// Current profile settings and independently read options.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    /// Current settings, including global fields when available.
    pub settings: Settings,
    /// Admissible values for writable fields.
    pub options: Options,
    /// Lossless read-back used by restricted camera text writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<WidgetConfig>,
}

/// Raw configuration of the selected channel, including settings without typed equivalents.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WidgetConfig {
    pub(crate) channel: u32,
    pub(crate) values: BTreeMap<String, String>,
}

impl WidgetConfig {
    pub(crate) fn unchanged(&self, actual: &Self, changed: &Settings) -> bool {
        let ignored: Vec<_> = changed
            .keys()
            .filter_map(|field| crate::vendor::widget_switch(self.channel, *field))
            .collect();
        let kept = |key: &String| !ignored.contains(key);
        self.channel == actual.channel
            && self
                .values
                .iter()
                .filter(|(k, _)| kept(k))
                .eq(actual.values.iter().filter(|(k, _)| kept(k)))
    }
}
pub(crate) fn codec(s: &str) -> String {
    match s.to_ascii_uppercase().replace('.', "").as_str() {
        "HEVC" | "H265" => "H265".into(),
        "AVC" | "H264" => "H264".into(),
        x => x.into(),
    }
}

impl Snapshot {
    /// True when the device offers the value, the field can be restored, and the recorder can verify the result.
    pub fn supports(&self, field: Field, value: &Value) -> bool {
        self.settings
            .get(&field)
            .zip(self.options.get(&field))
            .is_some_and(|(original, options)| options.accepts(value) && options.accepts(original))
            && (field != Field::Codec || matches!(value.text(), Some("H264" | "H265")))
    }
}
