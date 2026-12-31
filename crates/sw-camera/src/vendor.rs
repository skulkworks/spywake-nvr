use crate::{Error, Result, onvif::Profile, settings::*, transport::Http};
use std::collections::BTreeMap;
pub(crate) type Table = BTreeMap<String, String>;
pub(crate) fn parse(s: &str) -> Table {
    s.lines()
        .filter_map(|line| {
            line.split_once('=')
                .map(|(k, v)| (k.trim_start_matches("table.").into(), v.into()))
        })
        .collect()
}
pub(crate) struct Vendor {
    encode: Table,
    caps: Table,
    widget: Table,
    widget_authenticated: bool,
    ntp: Table,
}
async fn config_observed(h: &Http, key: &'static str) -> Result<(Table, bool)> {
    let (text, authenticated) = h
        .get_observed(
            key,
            "/cgi-bin/configManager.cgi",
            &[("action", "getConfig"), ("name", key)],
        )
        .await?;
    Ok((parse(&text), authenticated))
}
async fn config(h: &Http, key: &'static str) -> Result<Table> {
    Ok(config_observed(h, key).await?.0)
}
fn optional<T: Default>(r: Result<T>) -> Result<T> {
    match r {
        Err(Error::Unsupported) => Ok(T::default()),
        o => o,
    }
}
pub(crate) const WIDGETS: [(Field, &str); 2] = [
    (Field::ClockOverlay, "TimeTitle"),
    (Field::TitleOverlay, "ChannelTitle"),
];
pub(crate) fn widget_switch(channel: u32, field: Field) -> Option<String> {
    let (_, name) = WIDGETS.iter().find(|(f, _)| *f == field)?;
    Some(format!("VideoWidget[{channel}].{name}.EncodeBlend"))
}
pub(crate) fn slot(p: &Profile) -> Result<(u32, String)> {
    let u = p.uri.as_ref().ok_or(Error::Unsupported)?;
    let param = |key: &str| {
        u.query_pairs()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.parse::<u32>().ok())
    };
    let channel = param("channel")
        .and_then(|c| c.checked_sub(1))
        .ok_or(Error::Unsupported)?;
    let subtype = param("subtype").ok_or(Error::Unsupported)?;
    Ok((
        channel,
        if subtype == 0 {
            "MainFormat[0]".into()
        } else {
            format!("ExtraFormat[{}]", subtype - 1)
        },
    ))
}
fn dimensions(s: &str, ntsc: bool) -> Option<[u32; 2]> {
    Some(match s.trim().to_ascii_uppercase().as_str() {
        "1080P" => [1920, 1080],
        "720P" => [1280, 720],
        "VGA" => [640, 480],
        "D1" => [704, if ntsc { 480 } else { 576 }],
        "CIF" => [352, if ntsc { 240 } else { 288 }],
        v => {
            let (w, h) = v.split_once('X')?;
            [w.parse().ok()?, h.parse().ok()?]
        }
    })
}
pub(crate) fn boolean(v: Option<&String>) -> Option<bool> {
    match v?.as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}
fn switches() -> Support {
    Support::Choices(vec![Value::Bool(false), Value::Bool(true)])
}
const LEAVES: &[(Field, &str)] = &[
    (Field::Codec, "Compression"),
    (Field::Fps, "FPS"),
    (Field::Mode, "BitRateControl"),
    (Field::CapKbps, "BitRate"),
    (Field::Quality, "Quality"),
    (Field::GopFrames, "GOP"),
    (Field::SmartCodec, "SmartCodec"),
];
impl Vendor {
    pub async fn read(h: &Http) -> Result<Self> {
        let encode = config(h, "Encode").await?;
        if !encode.keys().any(|k| k.starts_with("Encode[")) {
            return Err(Error::Unsupported);
        }
        let channels: std::collections::BTreeSet<u32> = encode
            .keys()
            .filter_map(|k| k.strip_prefix("Encode[")?.split_once("].")?.0.parse().ok())
            .collect();
        if channels.len() > 256 {
            return Err(Error::Protocol);
        }
        let mut caps = Table::new();
        for ch in channels {
            let table = parse(
                &h.get(
                    "GetConfigCaps",
                    "/cgi-bin/encode.cgi",
                    &[("action", "getConfigCaps"), ("channel", &ch.to_string())],
                )
                .await?,
            );
            // Some firmware numbers a single-channel reply from zero.
            let named = format!("caps[{ch}].");
            let prefix = if table.keys().any(|k| k.starts_with(&named)) {
                named.as_str()
            } else {
                "caps[0]."
            };
            caps.extend(table.iter().filter_map(|(k, v)| {
                Some((format!("{named}{}", k.strip_prefix(prefix)?), v.clone()))
            }));
        }
        let (widget, widget_authenticated) = optional(config_observed(h, "VideoWidget").await)?;
        Ok(Self {
            encode,
            caps,
            widget,
            widget_authenticated,
            ntp: optional(config(h, "NTP").await)?,
        })
    }
    pub fn has_encoder(&self, p: &Profile) -> bool {
        slot(p).is_ok_and(|(ch, slot)| {
            self.encode
                .contains_key(&format!("Encode[{ch}].{slot}.Video.Compression"))
        })
    }
    pub fn profile_overlays(&self, p: &Profile) -> Result<Vec<Overlay>> {
        let (channel, _) = slot(p)?;
        Ok(self.overlays(channel))
    }
    pub fn authenticated_overlays(&self, p: &Profile) -> Result<Vec<Overlay>> {
        if !self.widget_authenticated {
            return Err(Error::AuthenticationRequired);
        }
        self.profile_overlays(p)
    }
    fn overlays(&self, channel: u32) -> Vec<Overlay> {
        WIDGETS
            .into_iter()
            .filter_map(|(field, key)| {
                let prefix = format!("VideoWidget[{channel}].{key}");
                let enabled = boolean(self.widget.get(&format!("{prefix}.EncodeBlend")))?;
                let rect = (0..4)
                    .map(|i| {
                        self.widget
                            .get(&format!("{prefix}.Rect[{i}]"))?
                            .parse::<f64>()
                            .ok()
                            .filter(|v| (0.0..=8192.).contains(v))
                            .map(|v| v / 8192.)
                    })
                    .collect::<Option<Vec<_>>>()
                    .and_then(|v| <[f64; 4]>::try_from(v).ok())
                    .filter(|r| r[2] > r[0] && r[3] > r[1]);
                Some(Overlay {
                    field,
                    enabled,
                    rect,
                })
            })
            .collect()
    }
    pub fn snapshot(&self, p: &Profile, mut options: Options) -> Result<Snapshot> {
        let (ch, slot) = slot(p)?;
        let key = format!("Encode[{ch}].{slot}.Video.");
        let caps = format!("caps[{ch}].{slot}.Video.");
        let get = |k: &str| self.encode.get(&format!("{key}{k}"));
        let cap = |k: &str| self.caps.get(&format!("{caps}{k}"));
        let mut settings = Settings::new();
        for &(f, k) in LEAVES {
            if let Some(v) = get(k) {
                let value = match f {
                    Field::Codec => Some(Value::Text(codec(v))),
                    Field::Mode => Some(Value::Text(v.to_ascii_uppercase())),
                    Field::SmartCodec => boolean(Some(v)).map(Value::Bool),
                    _ => v.parse().ok().map(Value::Number),
                };
                if let Some(value) = value {
                    settings.insert(f, value);
                }
            }
        }
        let size = get("Width")
            .and_then(|s| s.parse().ok())
            .zip(get("Height").and_then(|s| s.parse().ok()))
            .map(|(w, h)| [w, h]);
        if let Some(s) = size {
            settings.insert(Field::Resolution, Value::Size(s));
        }
        if let Some(s) = cap("CompressionTypes") {
            options.insert(
                Field::Codec,
                Support::Choices(s.split(',').map(|v| Value::Text(codec(v.trim()))).collect()),
            );
        }
        if let Some(s) = cap("ResolutionTypes") {
            let pal = size.is_some_and(|[_, h]| matches!(h, 576 | 288));
            options.insert(
                Field::Resolution,
                Support::Choices(
                    s.split(',')
                        .filter_map(|v| dimensions(v, !pal))
                        .map(Value::Size)
                        .collect(),
                ),
            );
        }
        for (f, max) in [
            (Field::Fps, cap("FPSMax")),
            (Field::Quality, get("QualityRange")),
            (Field::GopFrames, cap("GOPMax")),
        ] {
            if let Some(max) = max.and_then(|s| s.parse().ok()) {
                options.insert(
                    f,
                    Support::Range {
                        min: 1.,
                        max,
                        integer: true,
                    },
                );
            }
        }
        let bitrate_bound = |index| {
            self.caps
                .get(&format!("caps[{ch}].BitRateRange[{index}]"))
                .and_then(|v| v.parse::<f64>().ok())
        };
        if let (Some(min), Some(max)) = (bitrate_bound(0), bitrate_bound(1)) {
            options.insert(
                Field::CapKbps,
                Support::Range {
                    min,
                    max,
                    integer: true,
                },
            );
        }
        if let Some(values) = cap("BitRateOptions") {
            let values: Option<Vec<f64>> = values
                .split(',')
                .map(|s| {
                    s.trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v > 0.)
                })
                .collect();
            if let Some(v) = values
                && !v.is_empty()
            {
                // Firmware returns a minimum/maximum pair or an explicit list of selectable rates.
                let support = match v.as_slice() {
                    [min, max] if min <= max => Support::Range {
                        min: *min,
                        max: *max,
                        integer: true,
                    },
                    _ => Support::Choices(v.into_iter().map(Value::Number).collect()),
                };
                options.insert(Field::CapKbps, support);
            }
        }
        if settings.contains_key(&Field::Mode) {
            options.insert(
                Field::Mode,
                Support::Choices(vec![Value::Text("VBR".into()), Value::Text("CBR".into())]),
            );
        }
        if settings.contains_key(&Field::SmartCodec) {
            options.insert(Field::SmartCodec, switches());
        }
        self.widget_settings(ch, &mut settings, &mut options);
        if let Some(s) = self.ntp.get("NTP.Address") {
            settings.insert(Field::NtpServer, Value::Text(s.clone()));
            if let Some(enabled) = boolean(self.ntp.get("NTP.Enable")) {
                settings.insert(Field::NtpEnabled, Value::Bool(enabled));
                options.insert(Field::NtpEnabled, switches());
                options.insert(Field::NtpServer, Support::Server);
            }
        }
        if !settings.contains_key(&Field::Codec) {
            return Err(Error::Unsupported);
        }
        options.retain(|f, _| settings.contains_key(f));
        Ok(Snapshot {
            settings,
            options,
            wire: None,
        })
    }

    fn widget_settings(&self, channel: u32, settings: &mut Settings, options: &mut Options) {
        for (field, name) in WIDGETS {
            let key = format!("VideoWidget[{channel}].{name}.EncodeBlend");
            if let Some(enabled) = boolean(self.widget.get(&key)) {
                settings.insert(field, Value::Bool(enabled));
                let cap = format!("caps[{channel}].VideoWidget.{name}.EncodeBlend");
                if boolean(self.caps.get(&cap)) == Some(true) {
                    options.insert(field, switches());
                }
            }
        }
    }

    pub fn text_snapshot(&self, channel: u32) -> Snapshot {
        let mut snapshot = Snapshot::default();
        self.widget_settings(channel, &mut snapshot.settings, &mut snapshot.options);
        let encode = format!("Encode[{channel}].");
        let widget = format!("VideoWidget[{channel}].");
        let values = self
            .encode
            .iter()
            .filter(|(key, _)| key.starts_with(&encode))
            .chain(
                self.widget
                    .iter()
                    .filter(|(key, _)| key.starts_with(&widget)),
            )
            .chain(&self.ntp)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        snapshot.wire = Some(WidgetConfig { channel, values });
        snapshot
    }

    pub async fn write(&self, h: &Http, p: &Profile, values: &Settings) -> Result<()> {
        let (ch, slot) = slot(p)?;
        let prefix = format!("Encode[{ch}].{slot}.Video.");
        let mut pairs = Vec::new();
        for (f, v) in values {
            match (f, v) {
                (Field::Codec, Value::Text(wanted)) => {
                    let label = self
                        .caps
                        .get(&format!("caps[{ch}].{slot}.Video.CompressionTypes"))
                        .and_then(|list| list.split(',').find(|v| codec(v.trim()) == *wanted))
                        .ok_or(Error::Unsupported)?;
                    pairs.push((format!("{prefix}Compression"), label.trim().into()));
                }
                (Field::Resolution, Value::Size([w, h])) => {
                    pairs.push((format!("{prefix}Width"), w.to_string()));
                    pairs.push((format!("{prefix}Height"), h.to_string()));
                }
                (Field::ClockOverlay | Field::TitleOverlay, Value::Bool(v)) => {
                    pairs.push((widget_switch(ch, *f).ok_or(Error::Invalid)?, v.to_string()));
                }
                (Field::NtpServer, Value::Text(s)) => {
                    pairs.push(("NTP.Address".into(), s.clone()));
                }
                (Field::NtpEnabled, Value::Bool(v)) => {
                    pairs.push(("NTP.Enable".into(), v.to_string()))
                }
                _ => {
                    let leaf = LEAVES
                        .iter()
                        .find(|(field, _)| field == f)
                        .ok_or(Error::Unsupported)?
                        .1;
                    let value = match v {
                        Value::Text(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        Value::Size(_) => return Err(Error::Invalid),
                    };
                    pairs.push((format!("{prefix}{leaf}"), value));
                }
            }
        }
        Self::set(h, pairs).await
    }

    pub async fn set(h: &Http, pairs: Vec<(String, String)>) -> Result<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        let args: Vec<_> = std::iter::once(("action", "setConfig"))
            .chain(
                pairs
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            )
            .collect();
        if h.get("SetConfig", "/cgi-bin/configManager.cgi", &args)
            .await?
            .trim()
            != "OK"
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capability_excerpt_uses_auxiliary_index_and_vendor_names() {
        let p = Profile {
            token: "p".into(),
            encoder: "encoder".into(),
            uri: Some(
                "rtsp://127.0.0.1/stream?channel=1&subtype=2"
                    .parse()
                    .unwrap(),
            ),
            source: None,
            source_configuration: None,
            settings: Settings::new(),
        };
        let vendor = Vendor {
            encode: parse(
                "table.Encode[0].ExtraFormat[1].Video.Compression=H.264\r\ntable.Encode[0].ExtraFormat[1].Video.Width=1280\r\ntable.Encode[0].ExtraFormat[1].Video.Height=720",
            ),
            caps: parse(include_str!("../tests/fixtures/encoder-caps.txt")),
            widget: Table::new(),
            widget_authenticated: false,
            ntp: Table::new(),
        };
        let snapshot = vendor.snapshot(&p, Options::new()).unwrap();
        assert_eq!(snapshot.settings[&Field::Codec], Value::Text("H264".into()));
        assert!(snapshot.options[&Field::Resolution].accepts(&Value::Size([1920, 1080])));
        assert!(snapshot.options[&Field::Codec].accepts(&Value::Text("H265".into())));
        assert!(!snapshot.settings.contains_key(&Field::SmartCodec));
    }
}
