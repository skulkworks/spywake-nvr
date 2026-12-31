//! Camera selection, profile reads and per-stream health.
use crate::{
    Error, Login, Result,
    measure::{self, Measurement},
    onvif::{Onvif, Profile},
    settings::*,
    transport::Http,
    vendor::Vendor,
};
use async_trait::async_trait;
use serde::Serialize;
use std::{net::SocketAddr, time::Duration};
use tokio::sync::Mutex;

/// Driver operations consumed by the plan engine. A profile is identified by its ONVIF token.
#[async_trait]
pub trait Driver: Send + Sync {
    /// Read settings and options from the device now.
    async fn read(&self, profile: &str) -> Result<Snapshot>;
    /// Apply a validated change; acknowledgement alone conveys no verification.
    async fn write(&self, profile: &str, desired: &Settings) -> Result<()>;
    /// Write with the original review and whether this write restores it.
    async fn write_reviewed(
        &self,
        profile: &str,
        desired: &Settings,
        _review: Option<(&Snapshot, bool)>,
    ) -> Result<()> {
        self.write(profile, desired).await
    }
    /// Observe a fresh RTSP session.
    async fn measure(&self, profile: &str, window: Duration) -> Result<Measurement>;
    /// Request an intra picture through ONVIF.
    async fn keyframe(&self, profile: &str) -> Result<()>;
}
// Both configuration protocols operate on the same ONVIF media profile identity.
#[async_trait]
trait Encoder: Sync {
    async fn read(&self, media: &Onvif, profile: &Profile, options: Options) -> Result<Snapshot>;
    async fn apply(&self, media: &Onvif, profile: &Profile, values: &Settings) -> Result<()>;
    async fn overlays(&self, media: &Onvif, profile: &Profile) -> Result<Vec<Overlay>>;
}
struct OnvifMedia;

#[async_trait]
impl Encoder for OnvifMedia {
    async fn read(&self, media: &Onvif, p: &Profile, options: Options) -> Result<Snapshot> {
        let mut snap = Snapshot {
            settings: p.settings.clone(),
            options,
            wire: None,
        };
        match media.ntp().await {
            Ok(Some(server)) => {
                snap.settings.insert(Field::NtpServer, Value::Text(server));
                snap.options.insert(Field::NtpServer, Support::Server);
            }
            Ok(None) | Err(Error::Unsupported) => {}
            Err(e) => return Err(e),
        }
        match media.overlays(p).await {
            Ok(overlays) => {
                for field in [Field::ClockOverlay, Field::TitleOverlay] {
                    snap.settings.insert(
                        field,
                        Value::Bool(overlays.iter().any(|o| o.field == field && o.enabled)),
                    );
                }
            }
            Err(Error::Unsupported) => {}
            Err(e) => return Err(e),
        }
        snap.options.retain(|f, _| snap.settings.contains_key(f));
        Ok(snap)
    }
    async fn apply(&self, media: &Onvif, p: &Profile, values: &Settings) -> Result<()> {
        media.write(p, values).await
    }
    async fn overlays(&self, media: &Onvif, p: &Profile) -> Result<Vec<Overlay>> {
        media.overlays(p).await
    }
}
#[async_trait]
impl Encoder for Vendor {
    async fn read(&self, _: &Onvif, p: &Profile, options: Options) -> Result<Snapshot> {
        self.snapshot(p, options)
    }
    async fn apply(&self, media: &Onvif, p: &Profile, values: &Settings) -> Result<()> {
        self.write(&media.http, p, values).await
    }
    async fn overlays(&self, _: &Onvif, p: &Profile) -> Result<Vec<Overlay>> {
        self.profile_overlays(p)
    }
}
fn backend<'a>(vendor: Option<&'a Vendor>, p: &Profile) -> &'a dyn Encoder {
    match vendor {
        Some(v) if v.has_encoder(p) => v,
        _ => &OnvifMedia,
    }
}
/// Authenticated device with a single RTSP measurement slot.
pub struct Camera {
    pub(crate) onvif: Onvif,
    vendor: bool,
    stream: Mutex<()>,
}
/// Credential-free management URL and selected configuration driver.
#[derive(Debug, Clone, Serialize)]
pub struct Management {
    /// Absolute ONVIF device service URL. Used for discovery and profile tokens by both drivers.
    pub url: url::Url,
    /// Configuration driver ("onvif" or "dahua").
    pub driver: &'static str,
}
/// Which profiles to record and the reason.
#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    /// Main profile token.
    pub main: Option<String>,
    /// Auxiliary profile token when a distinct usable stream exists.
    pub sub: Option<String>,
    /// Explanation for the profile selection.
    pub reason: &'static str,
}
/// One profile, including failures when a device advertises an unusable URI.
#[derive(Debug, Serialize)]
pub struct StreamHealth {
    /// Advertised profile identity and stream endpoint.
    pub profile: Profile,
    /// Encoder sizes offered for this profile.
    pub offered_sizes: Vec<[u32; 2]>,
    /// Typed overlays for this profile. Devices sometimes provide only an anchor.
    pub overlays: Vec<Overlay>,
    /// Acceptance of the synchronization request for this token, when tested.
    pub accepts_key_request: Option<bool>,
    /// Settings and capabilities read for this profile.
    pub current: Snapshot,
    /// Compressed video observations, when available.
    pub measurement: Option<Measurement>,
    /// Probe-time stream state.
    pub state: &'static str,
    /// The latest RTP picture is over one configured key interval past the last key or stream start.
    pub key_overdue: bool,
    /// Stable codes derived from this profile.
    pub warnings: Vec<&'static str>,
}
/// Probe result; the server owns ingest uptime and reconnect counters.
#[derive(Debug, Serialize)]
pub struct Probe {
    /// Reported manufacturer.
    pub make: String,
    /// Reported model.
    pub model: String,
    /// Camera minus server UTC at the request midpoint, in microseconds.
    pub clock_offset_us: Option<i64>,
    /// Management endpoint and selected driver.
    pub management: Management,
    /// Name of the selected configuration driver.
    pub driver: &'static str,
    /// Overlay observations for the selected main profile.
    pub overlays: Vec<Overlay>,
    /// Keyframe acceptance for the selected main profile.
    pub keyframe_request: Option<bool>,
    /// Health for every advertised profile, including auxiliary streams.
    pub streams: Vec<StreamHealth>,
    /// Selected recording and analysis profiles.
    pub choice: Choice,
    /// Warnings about the available profile selection.
    pub warnings: Vec<&'static str>,
    /// Union of the advertised auxiliary resolutions.
    pub available_sub_sizes: Vec<[u32; 2]>,
}
/// Prefer maximum main resolution and the smallest distinct sub of at least 720 lines.
/// When all secondary profiles are smaller, use the largest one.
pub fn choose(profiles: &[Profile]) -> Choice {
    let mut sorted: Vec<_> = profiles
        .iter()
        .filter(|p| {
            p.uri.is_some()
                && p.settings
                    .get(&Field::Codec)
                    .and_then(Value::text)
                    .is_some_and(|s| matches!(s, "H264" | "H265"))
        })
        .filter_map(|p| Some((p, p.settings.get(&Field::Resolution)?.size()?)))
        .collect();
    sorted.sort_by_key(|(p, [w, h])| (u64::from(*w) * u64::from(*h), &p.token));
    let main = sorted.pop().map(|(p, _)| p);
    sorted.retain(|(p, _)| {
        main.is_none_or(|m| p.uri != m.uri && p.encoder != m.encoder && p.source == m.source)
    });
    let best = sorted
        .iter()
        .find(|(_, [_, h])| *h >= 720)
        .or_else(|| sorted.last());
    let reason = match (main, best) {
        (None, _) => "No usable video profile was found.",
        (_, None) => {
            "The largest usable profile is the main stream. No distinct auxiliary profile from the same source is usable."
        }
        (_, Some((_, [_, h]))) if *h >= 720 => {
            "The main stream has the most pixels. The auxiliary stream is the smallest distinct profile offering at least 720 lines."
        }
        _ => {
            "The main stream has the most pixels. All auxiliary streams are below 720 lines, so the largest usable auxiliary profile was selected."
        }
    };
    Choice {
        main: main.map(|p| p.token.clone()),
        sub: best.map(|(p, _)| p.token.clone()),
        reason,
    }
}
impl Camera {
    /// Detect ONVIF media and vendor configuration support for the selected socket address.
    pub async fn connect(
        addr: SocketAddr,
        login: Login,
        device_path: Option<&str>,
    ) -> Result<Self> {
        let mut url = url::Url::parse(&format!("http://{addr}/")).map_err(|_| Error::Invalid)?;
        url.set_path(device_path.unwrap_or("/onvif/device_service"));
        Self::connect_url(addr, url, login).await
    }
    /// Connect to a discovered HTTP(S) device URL pinned to the selected socket address.
    /// TLS verifies the original hostname against the system trust store.
    /// A URL with no path (an owner's bare `http://camera`) means the standard ONVIF device service: no camera
    /// answers ONVIF at the root, which serves its web page instead.
    pub async fn connect_url(addr: SocketAddr, url: url::Url, login: Login) -> Result<Self> {
        let path = match url.path() {
            "" | "/" => "/onvif/device_service".to_owned(),
            p => p.to_owned(),
        };
        let onvif = Onvif::open(Http::new(addr, login, url)?, Some(&path)).await?;
        let vendor = match Vendor::read(&onvif.http).await {
            Ok(_) => true,
            Err(Error::Unsupported) => false,
            Err(e) => return Err(e),
        };
        Ok(Self {
            onvif,
            vendor,
            stream: Mutex::new(()),
        })
    }
    /// Authorize reuse of this login after the owner has resolved a refusal, lockout or inconclusive exchange.
    pub fn clear_login_stop(&mut self) {
        self.onvif.http.clear_login_stop();
    }
    /// Set the additional RTSP ports approved for this camera's probes and settings verification.
    /// Port 554 is always permitted. Supply ports from owner input or a selected same-IP
    /// discovery proposal. An advertised stream URI cannot grant its own approval.
    #[must_use]
    pub fn with_approved_rtsp_ports(mut self, ports: &[u16]) -> Self {
        self.onvif.approved_rtsp_ports = ports.to_vec();
        self
    }
    /// Credential-free management endpoint suitable for a configuration backup.
    pub fn management(&self) -> Result<Management> {
        Ok(Management {
            url: self.onvif.management_url(),
            driver: if self.vendor { "dahua" } else { "onvif" },
        })
    }
    /// Whether the camera has the vendor's configuration interface.
    pub(crate) fn has_vendor(&self) -> bool {
        self.vendor
    }
    /// True once a request that carried this login, over HTTP or RTSP, was answered with success.
    /// A device that answers everything without asking for a login leaves it false.
    pub fn login_proven(&self) -> bool {
        self.onvif
            .http
            .proven
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Take the login as not accepted until the camera accepts it again, before using this connection after a while.
    pub fn doubt_login(&self) {
        self.onvif.http.reset_proven();
    }
    /// Current profiles with credential-free stream URIs.
    pub async fn profiles(&self) -> Result<Vec<Profile>> {
        self.onvif.profiles().await
    }

    /// Resolve a configured stream to its Dahua hardware channel and ONVIF token.
    pub async fn text_profiles(&self, endpoints: &[url::Url]) -> Result<Vec<(u32, String)>> {
        if !self.vendor {
            return Err(Error::Unsupported);
        }
        let profiles = self.profiles().await?;
        endpoints
            .iter()
            .map(|endpoint| {
                let profile = profiles
                    .iter()
                    .find(|p| p.serves(endpoint))
                    .ok_or(Error::Stale)?;
                Ok((crate::vendor::slot(profile)?.0, profile.token.clone()))
            })
            .collect()
    }

    async fn text_device(&self, channel: u32, streams: &[(url::Url, String)]) -> Result<Snapshot> {
        let vendor = self.vendor().await?.ok_or(Error::Unsupported)?;
        let profiles = self.profiles().await?;
        if streams.is_empty() {
            return Err(Error::Invalid);
        }
        for (endpoint, token) in streams {
            let p = profiles
                .iter()
                .find(|p| p.token == *token && p.serves(endpoint))
                .ok_or(Error::Stale)?;
            if crate::vendor::slot(p)?.0 != channel {
                return Err(Error::Stale);
            }
            if !vendor.has_encoder(p) {
                return Err(Error::Unsupported);
            }
        }
        Ok(vendor.text_snapshot(channel))
    }

    /// Read the shared widget settings only after checking every reviewed profile's channel.
    pub async fn read_text(
        &self,
        channel: u32,
        streams: &[(url::Url, String)],
    ) -> Result<Snapshot> {
        let snapshot = self.text_device(channel, streams).await?;
        let wire = snapshot.wire.as_ref().ok_or(Error::Invalid)?;
        for (field, _) in crate::vendor::WIDGETS {
            let key = crate::vendor::widget_switch(channel, field).ok_or(Error::Invalid)?;
            if wire.values.contains_key(&key) && !snapshot.settings.contains_key(&field) {
                return Err(Error::VerificationMismatch);
            }
        }
        Ok(snapshot)
    }

    /// Compare the setter's own read with the review and recheck the binding before sending.
    pub async fn write_text(
        &self,
        channel: u32,
        streams: &[(url::Url, String)],
        values: &Settings,
        reviewed: &Snapshot,
        restoring: bool,
        check_binding: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        let snapshot = self.text_device(channel, streams).await?;
        if !restoring && &snapshot != reviewed {
            return Err(Error::Stale);
        }
        let original = reviewed.wire.as_ref().ok_or(Error::Invalid)?;
        let current = snapshot.wire.as_ref().ok_or(Error::Invalid)?;
        let mut pairs = Vec::new();
        for (&field, value) in values {
            let key = crate::vendor::widget_switch(channel, field).ok_or(Error::Invalid)?;
            let Value::Bool(enabled) = value else {
                return Err(Error::Invalid);
            };
            if !restoring && (*enabled || !snapshot.supports(field, value)) {
                return Err(Error::Unsupported);
            }
            let desired = if restoring {
                original.values.get(&key).ok_or(Error::Invalid)?.clone()
            } else {
                enabled.to_string()
            };
            if current.values.get(&key) != Some(&desired) {
                pairs.push((key, desired));
            }
        }
        check_binding.await?;
        Vendor::set(&self.onvif.http, pairs).await
    }
    async fn sample(&self, url: &url::Url, window: Duration) -> Result<Measurement> {
        let http = &self.onvif.http;
        http.guarded(measure::measure_proving(
            url,
            &http.login,
            window,
            Some(http.proven.clone()),
        ))
        .await
    }
    async fn profile(&self, id: &str) -> Result<Profile> {
        self.profiles()
            .await?
            .into_iter()
            .find(|p| p.token == id)
            .ok_or(Error::Stale)
    }
    async fn snapshot(&self, p: &Profile, vendor: Option<&Vendor>) -> Result<Snapshot> {
        let options = match self.onvif.options(p).await {
            Ok(o) => o,
            Err(Error::Unsupported) => Options::new(),
            Err(e) => return Err(e),
        };
        backend(vendor, p).read(&self.onvif, p, options).await
    }
    async fn vendor(&self) -> Result<Option<Vendor>> {
        if self.vendor {
            Ok(Some(Vendor::read(&self.onvif.http).await?))
        } else {
            Ok(None)
        }
    }
    /// The burned-in overlays of one profile, with their rectangles where the device reports them: the vendor
    /// interface does; ONVIF Media1 gives only an anchor, so its overlays have no rectangle. `Unsupported` when the
    /// device reports none of either.
    pub async fn overlays(&self, id: &str) -> Result<Vec<Overlay>> {
        let p = self.profile(id).await?;
        let vendor = self.vendor().await?;
        match vendor.as_ref() {
            Some(vendor) if vendor.has_encoder(&p) => vendor.authenticated_overlays(&p),
            _ => self.onvif.overlays(&p).await,
        }
    }
    /// Probe advertised streams sequentially and test keyframe acceptance on each usable profile.
    pub async fn probe(&self, window: Duration) -> Result<Probe> {
        let _lock = self.stream.lock().await;
        let profiles = self.profiles().await?;
        let vendor = self.vendor().await?;
        let mut streams = vec![];
        let mut usable = vec![];
        for mut profile in profiles {
            let mut current = self.snapshot(&profile, vendor.as_ref()).await?;
            let rectangles = backend(vendor.as_ref(), &profile)
                .overlays(&self.onvif, &profile)
                .await;
            let overlay_unknown = matches!(rectangles, Err(Error::Unsupported));
            let overlays = match rectangles {
                Ok(v) => {
                    for field in [Field::ClockOverlay, Field::TitleOverlay] {
                        current.settings.entry(field).or_insert_with(|| {
                            Value::Bool(v.iter().any(|o| o.field == field && o.enabled))
                        });
                    }
                    v
                }
                Err(Error::Unsupported) => vec![],
                Err(e) => return Err(e),
            };
            profile.settings = current.settings.clone();
            let measured = if let Some(u) = &profile.uri {
                self.sample(u, window).await
            } else {
                Err(Error::Unsupported)
            };
            let hevc = current
                .options
                .get(&Field::Codec)
                .is_some_and(|s| s.accepts(&Value::Text("H265".into())));
            let (measurement, state, mut warnings) = match measured {
                Ok(m) => {
                    let w = measure::warnings(&current.settings, &m, hevc, self.onvif.offset_us);
                    if m.largest_key_bytes.is_some()
                        && let Some(size) = m.size.or_else(|| {
                            profile
                                .settings
                                .get(&Field::Resolution)
                                .and_then(Value::size)
                        })
                    {
                        let mut observed = profile.clone();
                        observed
                            .settings
                            .insert(Field::Resolution, Value::Size(size));
                        usable.push(observed);
                        (Some(m), "live", w)
                    } else {
                        (Some(m), "stalled", w)
                    }
                }
                Err(Error::SessionRefused) => (None, "refused", vec![]),
                Err(Error::Unsupported) => (None, "unsupported", vec![]),
                Err(
                    e @ (Error::Refused
                    | Error::LoginUnknown
                    | Error::BasicOnly
                    | Error::Protocol
                    | Error::UnsupportedEndpoint(_)),
                ) => return Err(e),
                Err(Error::Locked) => return Err(Error::Locked),
                Err(Error::Invalid) => return Err(Error::Invalid),
                Err(_) => (None, "offline", vec![]),
            };
            let offered_sizes = match current.options.get(&Field::Resolution) {
                Some(Support::Choices(v)) => v.iter().filter_map(Value::size).collect(),
                _ => vec![],
            };
            let accepts_key_request = if state == "live" {
                match self.keyframe(&profile.token).await {
                    Ok(()) => Some(true),
                    Err(Error::Unsupported) => Some(false),
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            if overlay_unknown || overlays.iter().any(|o| o.enabled && o.rect.is_none()) {
                warnings.push("overlays_unaligned");
            }
            let interval = current
                .settings
                .get(&Field::GopFrames)
                .and_then(Value::number)
                .zip(current.settings.get(&Field::Fps).and_then(Value::number))
                .filter(|(g, f)| *g > 0. && *f > 0.)
                .map(|(g, f)| g / f * 1e6);
            let key_overdue = measurement
                .as_ref()
                .and_then(|m| m.open_key_interval_us)
                .zip(interval)
                .is_some_and(|(age, interval)| age as f64 > interval);
            streams.push(StreamHealth {
                key_overdue,
                offered_sizes,
                overlays,
                accepts_key_request,
                profile,
                current,
                measurement,
                state,
                warnings,
            });
        }
        let choice = choose(&usable);
        let mut warnings = vec![];
        let keyframe_request = streams
            .iter()
            .find(|h| Some(&h.profile.token) == choice.main.as_ref())
            .and_then(|h| h.accepts_key_request);
        let overlays = streams
            .iter()
            .find(|h| Some(&h.profile.token) == choice.main.as_ref())
            .map(|h| h.overlays.clone())
            .unwrap_or_default();
        let main = streams
            .iter()
            .find(|h| Some(&h.profile.token) == choice.main.as_ref());
        let size = |h: &StreamHealth| {
            h.measurement.as_ref().and_then(|m| m.size).or_else(|| {
                h.current
                    .settings
                    .get(&Field::Resolution)
                    .and_then(Value::size)
            })
        };
        let only_small = streams.len() == 1 && main.and_then(size).is_some_and(|[_, h]| h < 720);
        let mut available_sub_sizes = Vec::new();
        for sub in streams.iter().filter(|h| {
            main.is_some_and(|m| {
                m.profile.uri != h.profile.uri
                    && m.profile.encoder != h.profile.encoder
                    && m.profile.source == h.profile.source
            })
        }) {
            available_sub_sizes.extend(sub.offered_sizes.iter().copied());
            if sub.offered_sizes.is_empty() {
                available_sub_sizes.extend(size(sub));
            }
        }
        available_sub_sizes.sort();
        available_sub_sizes.dedup();
        let all_small = (!available_sub_sizes.is_empty()
            && available_sub_sizes.iter().all(|[_, h]| *h < 720))
            || only_small;
        if let Some(sub) = streams
            .iter_mut()
            .find(|h| Some(&h.profile.token) == choice.sub.as_ref())
        {
            if size(sub).is_some_and(|[_, h]| h < 480) {
                sub.warnings.push("sub_under_480");
                warnings.push("sub_under_480");
            }
            if all_small {
                sub.warnings.push("sub_under_720");
            }
        } else {
            warnings.push("no_sub");
        }
        if all_small {
            warnings.push("sub_under_720");
        }
        Ok(Probe {
            make: self.onvif.make.clone(),
            model: self.onvif.model.clone(),
            clock_offset_us: self.onvif.offset_us,
            management: self.management()?,
            driver: if self.vendor { "dahua" } else { "onvif" },
            overlays,
            keyframe_request,
            streams,
            choice,
            warnings,
            available_sub_sizes,
        })
    }
}
#[async_trait]
impl Driver for Camera {
    async fn read(&self, id: &str) -> Result<Snapshot> {
        let p = self.profile(id).await?;
        self.snapshot(&p, self.vendor().await?.as_ref()).await
    }
    async fn write(&self, id: &str, desired: &Settings) -> Result<()> {
        let p = self.profile(id).await?;
        let vendor = self.vendor().await?;
        let snap = self.snapshot(&p, vendor.as_ref()).await?;
        if desired.is_empty()
            || !desired.iter().all(|(f, v)| {
                snap.options.get(f).is_some_and(|o| o.accepts(v))
                    && (*f != Field::Codec || matches!(v.text(), Some("H264" | "H265")))
            })
        {
            return Err(Error::Unsupported);
        }
        backend(vendor.as_ref(), &p)
            .apply(&self.onvif, &p, desired)
            .await
    }
    async fn measure(&self, id: &str, window: Duration) -> Result<Measurement> {
        let _lock = self.stream.lock().await;
        let p = self.profile(id).await?;
        self.sample(p.uri.as_ref().ok_or(Error::Unsupported)?, window)
            .await
    }
    async fn keyframe(&self, id: &str) -> Result<()> {
        self.onvif.keyframe(id).await
    }
}
