use crate::{
    Error, Result,
    settings::*,
    transport::{DEVICE, Http, MEDIA, xml},
};
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use time::{Date, Month, OffsetDateTime, Time};
use url::Url;
pub(crate) fn doc(raw: &str) -> Result<Document<'_>> {
    Document::parse(raw).map_err(|_| Error::Protocol)
}
pub(crate) fn child<'a, 'i>(n: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|n| n.has_tag_name(tag))
}
pub(crate) fn deep<'a, 'i>(n: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    n.descendants().find(|n| n.has_tag_name(tag))
}
pub(crate) fn val<'a>(n: Node<'a, '_>, tag: &str) -> Option<&'a str> {
    child(n, tag)?.text()
}
fn supported_profile<'a>(options: Node<'a, '_>, codec: &str) -> Result<(&'static str, &'a str)> {
    let tag = match codec {
        "H264" => "H264Profile",
        "H265" => "H265Profile",
        "MPEG4" => "Mpeg4Profile",
        _ => return Err(Error::Unsupported),
    };
    for field in [format!("{tag}sSupported"), format!("{tag}Supported")] {
        if let Some(value) = options
            .descendants()
            .filter(|n| n.has_tag_name(codec))
            .find_map(|n| val(n, &field))
        {
            return Ok((tag, value));
        }
    }
    Err(Error::Unsupported)
}
fn number(n: Node<'_, '_>, tag: &str) -> Option<f64> {
    val(n, tag)?.parse().ok()
}
fn dim(n: Node<'_, '_>) -> Option<[u32; 2]> {
    Some([
        val(n, "Width")?.parse().ok()?,
        val(n, "Height")?.parse().ok()?,
    ])
}
const DEVICE_PATH: &str = "/onvif/device_service";
/// A camera-advertised media profile. A stream URI is always pinned to the selected device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    /// ONVIF media profile token.
    pub token: String,
    /// Encoder configuration token, possibly shared across media profiles.
    pub encoder: String,
    /// Credential-free RTSP URI pinned to the selected device.
    pub uri: Option<Url>,
    /// Configured encoder values.
    pub settings: Settings,
    /// Physical video source token when supplied.
    pub source: Option<String>,
    /// Configuration token identifying the OSD plane for this profile.
    pub source_configuration: Option<String>,
}
impl Profile {
    /// Whether this profile's stream is the configured `endpoint`. Cameras add transport-only query pairs to the
    /// addresses they advertise (Dahua firmware appends `unicast=true&proto=Onvif`) and may spell out or leave off
    /// the default RTSP port, so those are ignored; every other part must match, query pairs in any order.
    pub fn serves(&self, endpoint: &Url) -> bool {
        self.uri
            .as_ref()
            .is_some_and(|uri| same_stream(uri, endpoint))
    }
}
const TRANSPORT_ONLY: &[&str] = &["unicast", "proto"];
fn same_stream(a: &Url, b: &Url) -> bool {
    let port = |u: &Url| u.port().or_else(|| (u.scheme() == "rtsp").then_some(554));
    let pairs = |u: &Url| {
        let mut v: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| !TRANSPORT_ONLY.iter().any(|t| k.eq_ignore_ascii_case(t)))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        v.sort();
        v
    };
    a.scheme() == b.scheme()
        // Compared as text: `rtsp` is not a scheme the URL parser knows, so a parsed address holds its IP as a
        // name while a pinned one holds an IP.
        && a.host_str().is_some_and(|h| b.host_str().is_some_and(|k| h.eq_ignore_ascii_case(k)))
        && port(a) == port(b)
        && a.path() == b.path()
        && a.username() == b.username()
        && pairs(a) == pairs(b)
}
pub(crate) struct Onvif {
    pub http: Http,
    device_url: Url,
    media_url: Url,
    pub(crate) approved_rtsp_ports: Vec<u16>,
    pub offset_us: Option<i64>,
    pub make: String,
    pub model: String,
}
impl Onvif {
    pub async fn open(http: Http, path: Option<&str>) -> Result<Self> {
        let path = path.unwrap_or(DEVICE_PATH);
        if !path.starts_with('/') || path.starts_with("//") || path.contains(['?', '#']) {
            return Err(Error::Invalid);
        }
        let now_us = || (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64;
        let device_url = http.url(path)?;
        let before = now_us();
        let utc = match http
            .soap(&device_url, DEVICE, "GetSystemDateAndTime", "", None)
            .await
        {
            Ok(raw) => Some(parse_time(&raw)?),
            Err(Error::AuthenticationRequired | Error::Unsupported) => None,
            Err(e) => return Err(e),
        };
        http.valid_clock
            .store(utc.is_some(), std::sync::atomic::Ordering::Relaxed);
        let after = now_us();
        let mut o = Self {
            media_url: http.url("/onvif/media_service")?,
            approved_rtsp_ports: Vec::new(),
            device_url,
            http,
            offset_us: utc
                .map(|s| clock_offset(s, i64::midpoint(before, after)))
                .transpose()?,
            make: String::new(),
            model: String::new(),
        };
        let info = match o
            .http
            .soap(&o.device_url, DEVICE, "GetDeviceInformation", "", None)
            .await
        {
            Err(Error::AuthenticationRequired) if utc.is_some() => {
                o.device("GetDeviceInformation", "").await?
            }
            other => other?,
        };
        let root = doc(&info)?;
        let get = |s| {
            deep(root.root(), s)
                .and_then(|n| n.text())
                .unwrap_or("")
                .to_owned()
        };
        o.make = get("Manufacturer");
        o.model = get("Model");
        let caps = o
            .device("GetCapabilities", "<m:Category>Media</m:Category>")
            .await?;
        let d = doc(&caps)?;
        let url = deep(d.root(), "Media")
            .and_then(|n| val(n, "XAddr"))
            .ok_or(Error::Protocol)?;
        o.media_url = o.pinned(url, o.http.scheme())?;
        Ok(o)
    }
    pub fn management_url(&self) -> Url {
        self.device_url.clone()
    }
    fn pinned(&self, raw: &str, scheme: &str) -> Result<Url> {
        let mut u = Url::parse(raw).map_err(|_| Error::Protocol)?;
        if !self.http.matches_host(&u) {
            return Err(Error::UnsupportedEndpoint(None));
        }
        if u.scheme() != scheme || !crate::transport::clean_endpoint(&u, Some(&self.http.login)) {
            return Err(Error::Protocol);
        }
        if scheme == "rtsp" {
            let port = u.port().unwrap_or(554);
            if port == 0 || (port != 554 && !self.approved_rtsp_ports.contains(&port)) {
                return Err(Error::UnsupportedEndpoint(Some(port)));
            }
        } else if u.port_or_known_default() != Some(self.http.addr.port()) {
            return Err(Error::UnsupportedEndpoint(None));
        }
        u.set_password(None).map_err(|_| Error::Protocol)?;
        u.set_username("").map_err(|_| Error::Protocol)?;
        u.set_fragment(None);
        if scheme == "rtsp" {
            u.set_ip_host(self.http.addr.ip())
                .map_err(|_| Error::Protocol)?;
        }
        Ok(u)
    }
    pub async fn device(&self, op: &'static str, body: &str) -> Result<String> {
        self.http
            .soap(
                &self.device_url,
                DEVICE,
                op,
                body,
                self.offset_us
                    .map(|us| OffsetDateTime::now_utc() + time::Duration::microseconds(us)),
            )
            .await
    }
    pub async fn media(&self, op: &'static str, body: &str) -> Result<String> {
        self.http
            .soap(
                &self.media_url,
                MEDIA,
                op,
                body,
                self.offset_us
                    .map(|us| OffsetDateTime::now_utc() + time::Duration::microseconds(us)),
            )
            .await
    }
    pub async fn profiles(&self) -> Result<Vec<Profile>> {
        let raw = self.media("GetProfiles", "").await?;
        let mut profiles = parse_profiles(&raw)?;
        for p in &mut profiles {
            let body = format!(
                "<m:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></m:StreamSetup><m:ProfileToken>{}</m:ProfileToken>",
                xml(&p.token)
            );
            match self.media("GetStreamUri", &body).await {
                Ok(reply) => {
                    let root = doc(&reply)?;
                    p.uri = deep(root.root(), "Uri")
                        .and_then(|n| n.text())
                        .map(|s| self.pinned(s, "rtsp"))
                        .transpose()?;
                }
                Err(Error::Unsupported) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(profiles)
    }
    pub async fn keyframe(&self, profile: &str) -> Result<()> {
        self.media(
            "SetSynchronizationPoint",
            &format!("<m:ProfileToken>{}</m:ProfileToken>", xml(profile)),
        )
        .await
        .map(drop)
    }
    pub async fn options(&self, p: &Profile) -> Result<Options> {
        let body = format!(
            "<m:ConfigurationToken>{}</m:ConfigurationToken><m:ProfileToken>{}</m:ProfileToken>",
            xml(&p.encoder),
            xml(&p.token)
        );
        let raw = self
            .media("GetVideoEncoderConfigurationOptions", &body)
            .await?;
        let d = doc(&raw)?;
        let root = deep(d.root(), "Options").ok_or(Error::Protocol)?;
        let mut caps = Options::new();
        let encoding = p
            .settings
            .get(&Field::Codec)
            .and_then(Value::text)
            .unwrap_or("");
        let range = |n: Node<'_, '_>, s: &str| {
            let r = deep(n, s)?;
            Some(Support::Range {
                min: number(r, "Min")?,
                max: number(r, "Max")?,
                integer: true,
            })
        };
        if let Some(r) = range(root, "QualityRange") {
            caps.insert(Field::Quality, r);
        }
        if let Some(c) = deep(root, encoding) {
            let sizes = c
                .children()
                .filter(|n| n.has_tag_name("ResolutionsAvailable"))
                .filter_map(dim)
                .map(Value::Size)
                .collect();
            caps.insert(Field::Resolution, Support::Choices(sizes));
            for (f, k) in [
                (Field::GopFrames, "GovLengthRange"),
                (Field::Fps, "FrameRateRange"),
                (Field::CapKbps, "BitrateRange"),
            ] {
                if let Some(r) = root
                    .descendants()
                    .filter(|n| n.has_tag_name(encoding))
                    .find_map(|n| range(n, k))
                {
                    caps.insert(f, r);
                }
            }
        }
        let enc = ["JPEG", "MPEG4", "H264", "H265"]
            .into_iter()
            .filter(|s| deep(root, s).is_some())
            .map(|s| Value::Text(s.into()))
            .collect();
        caps.insert(Field::Codec, Support::Choices(enc));
        Ok(caps)
    }
    pub async fn overlays(&self, p: &Profile) -> Result<Vec<Overlay>> {
        let token = p
            .source_configuration
            .as_deref()
            .ok_or(Error::Unsupported)?;
        let filter = format!(
            "<m:ConfigurationToken>{}</m:ConfigurationToken>",
            xml(token)
        );
        let raw = self.media("GetOSDs", &filter).await?;
        let d = doc(&raw)?;
        Ok(d.descendants()
            .filter(|n| n.has_tag_name("OSDs"))
            .filter_map(|n| {
                let ty = deep(n, "TextString").and_then(|t| val(t, "Type"))?;
                let field = match ty {
                    "Date" | "Time" | "DateAndTime" => Field::ClockOverlay,
                    "Plain" => Field::TitleOverlay,
                    _ => return None,
                };
                // Media1 Position is an anchor only. Its dimensions are not a rectangle.
                Some(Overlay {
                    field,
                    enabled: true,
                    rect: None,
                })
            })
            .collect())
    }
    pub async fn ntp(&self) -> Result<Option<String>> {
        let reply = self.device("GetNTP", "").await?;
        let d = doc(&reply)?;
        let Some(n) = deep(d.root(), "NTPInformation") else {
            return Ok(None);
        };
        if val(n, "FromDHCP") != Some("false")
            || n.children().filter(|c| c.has_tag_name("NTPManual")).count() != 1
        {
            return Ok(None);
        }
        Ok(child(n, "NTPManual")
            .and_then(|n| {
                ["DNSname", "IPv4Address", "IPv6Address"]
                    .into_iter()
                    .find_map(|s| val(n, s))
            })
            .map(str::to_owned))
    }
    pub async fn write(&self, p: &Profile, settings: &Settings) -> Result<()> {
        if settings.keys().any(|f| *f != Field::NtpServer) {
            let raw = self.media("GetProfiles", "").await?;
            let d = doc(&raw)?;
            let cfg = d
                .descendants()
                .find(|n| {
                    n.has_tag_name("VideoEncoderConfiguration")
                        && n.attribute("token") == Some(&p.encoder)
                })
                .ok_or(Error::Stale)?;
            let mut body = format!("<m:Configuration token=\"{}\"", xml(&p.encoder));
            // Re-emit in-scope namespace declarations around preserved vendor extensions.
            for ns in cfg.namespaces() {
                if let Some(prefix) = ns.name() {
                    if !matches!(prefix, "m" | "tt" | "xml") {
                        body += &format!(" xmlns:{prefix}=\"{}\"", xml(ns.uri()));
                    }
                } else {
                    body += &format!(" xmlns=\"{}\"", xml(ns.uri()));
                }
            }
            let switch = settings
                .get(&Field::Codec)
                .and_then(Value::text)
                .filter(|s| Some(*s) != val(cfg, "Encoding"));
            let mut replacement = if let Some(target) = switch {
                let query = format!(
                    "<m:ConfigurationToken>{}</m:ConfigurationToken><m:ProfileToken>{}</m:ProfileToken>",
                    xml(&p.encoder),
                    xml(&p.token)
                );
                let options = self
                    .media("GetVideoEncoderConfigurationOptions", &query)
                    .await?;
                let d = doc(&options)?;
                let (profile_tag, profile) = supported_profile(d.root(), target)?;
                let gop = settings
                    .get(&Field::GopFrames)
                    .or_else(|| p.settings.get(&Field::GopFrames))
                    .and_then(Value::number)
                    .ok_or(Error::Unsupported)?;
                Some(format!(
                    "<tt:{target}><tt:GovLength>{gop}</tt:GovLength><tt:{profile_tag}>{}</tt:{profile_tag}></tt:{target}>",
                    xml(profile)
                ))
            } else {
                None
            };
            body.push('>');
            for n in cfg.children().filter(|n| n.is_element()) {
                let tag = n.tag_name().name();
                match tag {
                    "Encoding" if settings.contains_key(&Field::Codec) => {
                        body += &format!(
                            "<tt:Encoding>{}</tt:Encoding>",
                            xml(settings[&Field::Codec].text().ok_or(Error::Invalid)?)
                        )
                    }
                    "Resolution" if settings.contains_key(&Field::Resolution) => {
                        let [w, h] = settings[&Field::Resolution].size().ok_or(Error::Invalid)?;
                        body += &format!(
                            "<tt:Resolution><tt:Width>{w}</tt:Width><tt:Height>{h}</tt:Height></tt:Resolution>"
                        );
                    }
                    "Quality" if settings.contains_key(&Field::Quality) => {
                        body += &format!(
                            "<tt:Quality>{}</tt:Quality>",
                            settings[&Field::Quality].number().ok_or(Error::Invalid)?
                        )
                    }
                    "RateControl" | "H264" | "MPEG4" | "H265" => {
                        let target = settings
                            .get(&Field::Codec)
                            .and_then(Value::text)
                            .unwrap_or(tag);
                        if tag != "RateControl" && tag != target {
                            if let Some(block) = replacement.take() {
                                body += &block;
                            }
                            continue;
                        }
                        body += &format!("<tt:{tag}>");
                        for leaf in n.children().filter(|c| c.is_element()) {
                            let name = leaf.tag_name().name();
                            let field = match name {
                                "FrameRateLimit" => Some(Field::Fps),
                                "BitrateLimit" => Some(Field::CapKbps),
                                "GovLength" => Some(Field::GopFrames),
                                _ => None,
                            };
                            if let Some(v) =
                                field.and_then(|f| settings.get(&f)).and_then(Value::number)
                            {
                                body += &format!("<tt:{name}>{v}</tt:{name}>");
                            } else {
                                body += &raw[leaf.range()];
                            }
                        }
                        body += &format!("</tt:{tag}>");
                    }
                    _ => body += &raw[n.range()],
                }
            }
            if let Some(block) = replacement {
                body += &block;
            }
            body += "</m:Configuration><m:ForcePersistence>true</m:ForcePersistence>";
            self.media("SetVideoEncoderConfiguration", &body).await?;
        }
        if let Some(server) = settings.get(&Field::NtpServer).and_then(Value::text) {
            let (kind, tag) = match server.parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(_)) => ("IPv4", "IPv4Address"),
                Ok(_) => ("IPv6", "IPv6Address"),
                Err(_) => ("DNS", "DNSname"),
            };
            self.device("SetNTP",&format!("<m:FromDHCP>false</m:FromDHCP><m:NTPManual><tt:Type>{kind}</tt:Type><tt:{tag}>{}</tt:{tag}></m:NTPManual>",xml(server))).await?;
        }
        Ok(())
    }
}
pub(crate) const MAX_CLOCK_OFFSET: i64 = (1_i64 << 53) - 1;
pub(crate) fn clock_offset(seconds: i64, midpoint_us: i64) -> Result<i64> {
    let offset = i128::from(seconds) * 1_000_000 - i128::from(midpoint_us);
    if offset.abs() > i128::from(MAX_CLOCK_OFFSET) {
        return Err(Error::Protocol);
    }
    Ok(offset as i64)
}
pub(crate) fn parse_time(raw: &str) -> Result<i64> {
    let d = doc(raw)?;
    let utc = deep(d.root(), "UTCDateTime").ok_or(Error::Protocol)?;
    let n = |s| {
        deep(utc, s)
            .and_then(|v| v.text())
            .and_then(|v| v.parse::<u8>().ok())
            .ok_or(Error::Protocol)
    };
    let year = deep(utc, "Year")
        .and_then(|v| v.text())
        .and_then(|v| v.parse().ok())
        .ok_or(Error::Protocol)?;
    let date = Date::from_calendar_date(
        year,
        Month::try_from(n("Month")?).map_err(|_| Error::Protocol)?,
        n("Day")?,
    )
    .map_err(|_| Error::Protocol)?;
    Ok(date
        .with_time(
            Time::from_hms(n("Hour")?, n("Minute")?, n("Second")?).map_err(|_| Error::Protocol)?,
        )
        .assume_utc()
        .unix_timestamp())
}
pub(crate) fn parse_profiles(raw: &str) -> Result<Vec<Profile>> {
    let d = doc(raw)?;
    let mut profiles = vec![];
    for n in d.descendants().filter(|n| n.has_tag_name("Profiles")) {
        let Some(c) = child(n, "VideoEncoderConfiguration") else {
            continue;
        };
        let mut s = Settings::new();
        if let Some(v) = val(c, "Encoding") {
            s.insert(Field::Codec, Value::Text(codec(v)));
        }
        if let Some(v) = child(c, "Resolution").and_then(dim) {
            s.insert(Field::Resolution, Value::Size(v));
        }
        for (f, key) in [
            (Field::Fps, "FrameRateLimit"),
            (Field::CapKbps, "BitrateLimit"),
            (Field::GopFrames, "GovLength"),
            (Field::Quality, "Quality"),
        ] {
            if let Some(v) = deep(c, key)
                .and_then(|n| n.text())
                .and_then(|s| s.parse().ok())
            {
                s.insert(f, Value::Number(v));
            }
        }
        profiles.push(Profile {
            token: n.attribute("token").ok_or(Error::Protocol)?.into(),
            encoder: c.attribute("token").ok_or(Error::Protocol)?.into(),
            source_configuration: child(n, "VideoSourceConfiguration")
                .and_then(|v| v.attribute("token"))
                .map(str::to_owned),
            source: child(n, "VideoSourceConfiguration")
                .and_then(|v| val(v, "SourceToken"))
                .map(str::to_owned),
            settings: s,
            uri: None,
        });
    }
    if profiles.is_empty() {
        return Err(Error::Unsupported);
    }
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    #[test]
    fn advertised_dahua_address_serves_the_configured_stream() {
        let profile = |uri: &str| Profile {
            token: "p".into(),
            encoder: "e".into(),
            uri: Some(uri.parse().unwrap()),
            settings: Default::default(),
            source: None,
            source_configuration: None,
        };
        let mut main = profile(
            "rtsp://192.0.2.7:554/cam/realmonitor?channel=1&subtype=0&unicast=true&proto=Onvif",
        );
        // As `Onvif::pinned` leaves it: the host set as an IP.
        if let Some(u) = main.uri.as_mut() {
            u.set_ip_host("192.0.2.7".parse().unwrap()).unwrap();
        }
        let sub = profile(
            "rtsp://192.0.2.7:554/cam/realmonitor?channel=1&subtype=1&unicast=true&proto=Onvif",
        );
        let configured: Url = "rtsp://192.0.2.7:554/cam/realmonitor?channel=1&subtype=0"
            .parse()
            .unwrap();
        assert!(main.serves(&configured));
        assert!(!sub.serves(&configured));
        assert!(
            main.serves(
                &"rtsp://192.0.2.7/cam/realmonitor?subtype=0&channel=1"
                    .parse()
                    .unwrap()
            )
        );
        assert!(
            !main.serves(
                &"rtsp://192.0.2.8:554/cam/realmonitor?channel=1&subtype=0"
                    .parse()
                    .unwrap()
            )
        );
        assert!(
            !main.serves(
                &"rtsp://192.0.2.7:8554/cam/realmonitor?channel=1&subtype=0"
                    .parse()
                    .unwrap()
            )
        );
        assert!(
            !main.serves(
                &"rtsp://192.0.2.7:554/cam/realmonitor?channel=2&subtype=0"
                    .parse()
                    .unwrap()
            )
        );
        assert!(
            !main.serves(
                &"rtsp://192.0.2.7:554/cam/realmonitor?channel=1"
                    .parse()
                    .unwrap()
            )
        );
        assert!(!profile("rtsp://192.0.2.7/a").serves(&"rtsp://192.0.2.7/b".parse().unwrap()));
    }

    use super::*;
    #[test]
    fn standard_codec_profile_options_win_over_legacy_names() {
        let d = doc("<Options><H264><H264ProfileSupported>Baseline</H264ProfileSupported></H264><H264><H264ProfilesSupported>Main</H264ProfilesSupported></H264><H265><H265ProfileSupported>Main</H265ProfileSupported></H265><MPEG4><Mpeg4ProfilesSupported>SP</Mpeg4ProfilesSupported></MPEG4></Options>").unwrap();
        assert_eq!(
            supported_profile(d.root(), "H264").unwrap(),
            ("H264Profile", "Main")
        );
        assert_eq!(
            supported_profile(d.root(), "H265").unwrap(),
            ("H265Profile", "Main")
        );
        assert_eq!(
            supported_profile(d.root(), "MPEG4").unwrap(),
            ("Mpeg4Profile", "SP")
        );
    }

    #[test]
    fn clock_offset_matches_contract_precision() {
        assert_eq!(MAX_CLOCK_OFFSET, sw_api::MAX_EXACT);
        for sign in [-1, 1] {
            assert_eq!(
                clock_offset(0, sign * MAX_CLOCK_OFFSET),
                Ok(-sign * MAX_CLOCK_OFFSET)
            );
            assert_eq!(
                clock_offset(0, sign * (MAX_CLOCK_OFFSET + 1)),
                Err(Error::Protocol)
            );
        }
    }
    #[test]
    fn reads_namespaced_profile_fields() {
        let p = parse_profiles(include_str!("../tests/fixtures/profile.xml"))
            .unwrap()
            .remove(0);
        assert_eq!(p.token, "example");
        assert_eq!(p.encoder, "encoder");
        assert_eq!(p.source.as_deref(), Some("sensor"));
        assert_eq!(p.settings[&Field::Resolution], Value::Size([640, 480]));
        assert_eq!(p.settings[&Field::GopFrames], Value::Number(80.));
        assert!(parse_profiles("<Profiles/>").is_err());
    }
}
