//! One redacted record per camera HTTP or RTSP exchange.
use crate::Error;
use http_auth::PasswordClient;
use std::{io::Write, time::Instant};

pub(crate) fn scheme(client: &PasswordClient) -> &'static str {
    match client {
        PasswordClient::Digest(_) => "digest",
        PasswordClient::Basic(_) => "basic",
        _ => "unknown",
    }
}

// Rendered labels come from local constants. Request URIs, raw headers, bodies,
// error chains and camera-provided status text never enter the output.
pub(crate) struct Step {
    started: Option<Instant>,
    protocol: &'static str,
    name: &'static str,
    auth: &'static str,
    pub status: Option<u16>,
    offered: Option<String>,
    pub transport: Option<&'static str>,
    pub outcome: &'static str,
}
impl Step {
    pub fn new(
        enabled: bool,
        protocol: &'static str,
        name: &'static str,
        auth: &'static str,
    ) -> Self {
        Self {
            started: enabled.then(Instant::now),
            protocol,
            name,
            auth,
            status: None,
            offered: None,
            transport: None,
            // An outer deadline can cancel a pending exchange before the socket returns.
            outcome: "interrupted",
        }
    }
    pub fn offers<'a>(&mut self, headers: impl Iterator<Item = &'a str>) {
        if self.started.is_none() {
            return;
        }
        // Only fixed labels enter diagnostics. An unknown scheme can itself contain
        // identifying text. Never log it or any authentication parameters.
        const NAMES: [&str; 6] = ["digest", "basic", "bearer", "negotiate", "ntlm", "other"];
        let mut present = [false; NAMES.len()];
        for header in headers {
            if let Ok(challenges) = http_auth::parse_challenges(header) {
                for offer in challenges {
                    let i = NAMES
                        .iter()
                        .position(|s| offer.scheme.eq_ignore_ascii_case(s))
                        .unwrap_or(NAMES.len() - 1);
                    present[i] = true;
                }
            }
        }
        let names = NAMES
            .into_iter()
            .zip(present)
            .filter_map(|(name, seen)| seen.then_some(name))
            .collect::<Vec<_>>();
        self.offered = Some(if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(",")
        });
    }

    pub fn error(&mut self, error: Error) {
        if self.status.is_none() && self.transport.is_none() {
            self.transport = Some("closed");
        }
        self.outcome = match error {
            Error::AuthenticationRequired => "authentication_required",
            Error::BasicOnly => "basic_only",
            Error::Refused => "refused",
            Error::Locked => "locked",
            Error::LoginUnknown => "login_unknown",
            Error::Offline => "offline",
            Error::UnsupportedEndpoint(_) => "unsupported_endpoint",
            Error::Protocol => "invalid_response",
            Error::Unsupported => "unsupported",
            Error::Temporary => "temporary",
            Error::TopicsTooLarge => "topics_too_large",
            Error::NoCredential => "login_needed",
            Error::SessionRefused => "session_refused",
            Error::Invalid => "invalid_input",
            _ => "failed",
        };
    }
    pub fn http_error(&mut self, error: &reqwest::Error) {
        self.transport = Some(if error.is_timeout() {
            "timeout"
        } else {
            "closed"
        });
    }
}
impl Drop for Step {
    fn drop(&mut self) {
        let Some(started) = self.started else { return };
        let status = self
            .status
            .map(|n| n.to_string())
            .unwrap_or_else(|| self.transport.unwrap_or("timeout").to_owned());
        let mut stderr = std::io::stderr().lock();
        let _ = write!(
            stderr,
            "protocol={} step={} auth={} status={status}",
            self.protocol, self.name, self.auth
        );
        if let Some(names) = &self.offered {
            let _ = write!(stderr, " offered={names}");
        }
        if let (Some(_), Some(end)) = (self.status, self.transport) {
            let _ = write!(stderr, " transport={end}");
        }
        let _ = writeln!(
            stderr,
            " elapsed_ms={} outcome={}",
            started.elapsed().as_millis(),
            self.outcome
        );
    }
}
