//! Credential boundary for Retina. Retina only connects to the per-session loopback
//! endpoint. Every upstream request goes over one selected TCP connection.
use crate::{
    Error, Login, Result,
    trace::{Step, scheme},
    transport::{challenge, refusal},
};
use bytes::{Buf, BytesMut};
use futures_util::StreamExt;
use http_auth::PasswordParams;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};
use tokio::{
    io::{AsyncRead, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_util::codec::{Decoder, FramedRead};
use url::Url;
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct Wire;
pub(crate) enum Frame {
    Data(Vec<u8>),
    Control {
        line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
}
pub(crate) type Headers = Vec<(String, String)>;
pub(crate) fn get<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}
impl Decoder for Wire {
    type Item = Frame;
    type Error = std::io::Error;
    fn decode(&mut self, buf: &mut BytesMut) -> std::io::Result<Option<Frame>> {
        let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
        if buf.first() == Some(&b'$') {
            if buf.len() < 4 {
                return Ok(None);
            }
            let end = 4 + u16::from_be_bytes([buf[2], buf[3]]) as usize;
            return Ok((buf.len() >= end).then(|| Frame::Data(buf.split_to(end).to_vec())));
        }
        let Some(n) = buf.windows(4).position(|x| x == b"\r\n\r\n") else {
            if buf.len() > 32768 {
                return Err(bad());
            }
            return Ok(None);
        };
        if n > 32768 {
            return Err(bad());
        }
        let mut lines = std::str::from_utf8(&buf[..n])
            .map_err(|_| bad())?
            .split("\r\n");
        let line = lines.next().ok_or_else(bad)?.to_owned();
        let mut headers = Vec::new();
        let mut length = None;
        for h in lines {
            let (k, v) = h.split_once(':').ok_or_else(bad)?;
            let v = v.trim();
            if k.eq_ignore_ascii_case("Content-Length") {
                if length.is_some() {
                    return Err(bad());
                }
                length = Some(v.parse::<usize>().map_err(|_| bad())?);
            }
            headers.push((k.to_owned(), v.to_owned()));
        }
        let len = length.unwrap_or(0);
        if len > 1024 * 1024 {
            return Err(bad());
        }
        if buf.len() < n + 4 + len {
            return Ok(None);
        }
        buf.advance(n + 4);
        Ok(Some(Frame::Control {
            line,
            headers,
            body: buf.split_to(len).to_vec(),
        }))
    }
}
fn rtsp_method(verb: Option<&str>) -> Result<&'static str> {
    let verb = verb.ok_or(Error::Protocol)?;
    [
        "DESCRIBE",
        "SETUP",
        "PLAY",
        "TEARDOWN",
        "OPTIONS",
        "GET_PARAMETER",
    ]
    .into_iter()
    .find(|&allowed| allowed == verb)
    .ok_or(Error::Unsupported)
}

pub(crate) async fn frame<R: AsyncRead + Unpin>(r: &mut FramedRead<R, Wire>) -> Result<Frame> {
    r.next().await.ok_or(Error::Offline)?.map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            Error::Protocol
        } else {
            Error::Offline
        }
    })
}
pub(crate) async fn send<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    line: &str,
    headers: &Headers,
    body: &[u8],
) -> Result<()> {
    if line.contains(['\r', '\n']) {
        return Err(Error::Protocol);
    }
    let mut msg = format!("{line}\r\n");
    for (k, v) in headers {
        if k.is_empty()
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || v.contains(['\r', '\n'])
        {
            return Err(Error::Protocol);
        }
        if !k.eq_ignore_ascii_case("Content-Length") {
            msg.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    msg.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    w.write_all(msg.as_bytes())
        .await
        .map_err(|_| Error::Offline)?;
    w.write_all(body).await.map_err(|_| Error::Offline)
}

// Bind upstream absolute references to this session's loopback URL. The path token
// identifies the session while the selected TCP socket fixes the camera destination.
struct Routes {
    camera: Url,
    local: Url,
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case("rtsp")
        && b.scheme().eq_ignore_ascii_case("rtsp")
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && a.port().unwrap_or(554) == b.port().unwrap_or(554)
        && a.username().is_empty()
        && a.password().is_none()
        && a.fragment().is_none()
}
impl Routes {
    fn to_client(&self, reference: &str) -> Result<String> {
        if reference.starts_with("//") || reference.contains('\\') {
            return Err(Error::UnsupportedEndpoint(None));
        }
        let path = match Url::parse(reference) {
            Ok(u) if same_origin(&u, &self.camera) => u[url::Position::BeforePath..].to_owned(),
            Ok(_) => return Err(Error::UnsupportedEndpoint(None)),
            Err(url::ParseError::RelativeUrlWithoutBase) if reference.starts_with('/') => {
                reference.to_owned()
            }
            Err(url::ParseError::RelativeUrlWithoutBase) => return Ok(reference.to_owned()),
            Err(_) => return Err(Error::UnsupportedEndpoint(None)),
        };
        let root = &self.local;
        let slash = if path.starts_with('/') { "" } else { "/" };
        Ok(format!("{root}{slash}{path}"))
    }

    fn to_camera(&self, reference: &str) -> Result<String> {
        let u = Url::parse(reference).map_err(|_| Error::UnsupportedEndpoint(None))?;
        if !same_origin(&u, &self.local) {
            return Err(Error::UnsupportedEndpoint(None));
        }
        let suffix = u[url::Position::BeforePath..]
            .strip_prefix(self.local.path())
            .filter(|s| s.starts_with('/') || s.is_empty() || s.starts_with('?'))
            .ok_or(Error::UnsupportedEndpoint(None))?;
        let origin = &self.camera[..url::Position::BeforePath];
        let slash = if suffix.starts_with('/') { "" } else { "/" };
        Ok(format!("{origin}{slash}{suffix}"))
    }

    fn header(&self, name: &str, value: &str) -> Result<String> {
        if name.eq_ignore_ascii_case("Content-Base")
            || name.eq_ignore_ascii_case("Content-Location")
        {
            return self.to_client(value);
        }
        if name.eq_ignore_ascii_case("RTP-Info") {
            let mut records = Vec::new();
            for record in value.split(',') {
                let mut params = Vec::new();
                for param in record.split(';') {
                    match param.split_once('=') {
                        Some((key, uri)) if key.trim().eq_ignore_ascii_case("url") => {
                            params.push(format!("{key}={}", self.to_client(uri.trim())?))
                        }
                        _ => params.push(param.to_owned()),
                    }
                }
                records.push(params.join(";"));
            }
            return Ok(records.join(","));
        }
        Ok(value.to_owned())
    }

    fn sdp(&self, body: &[u8]) -> Result<Vec<u8>> {
        let mut output = String::new();
        for line in std::str::from_utf8(body)
            .map_err(|_| Error::Protocol)?
            .split_inclusive('\n')
        {
            if let Some(reference) = line.strip_prefix("a=control:") {
                let uri = reference.trim_end_matches(['\r', '\n']);
                output.push_str("a=control:");
                output.push_str(&self.to_client(uri)?);
                output.push_str(&reference[uri.len()..]);
            } else {
                output.push_str(line);
            }
        }
        Ok(output.into_bytes())
    }
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Pending {
    None,
    Login,
    Teardown,
}

pub(crate) struct Relay {
    pub url: Url,
    task: JoinHandle<Result<()>>,
    pending: Arc<AtomicU8>,
}
impl Relay {
    /// Relay one RTSP session, and set `proven` when a request that carried the login is answered with success.
    pub async fn start(
        remote: &Url,
        login: &Login,
        proven: Option<Arc<AtomicBool>>,
    ) -> Result<Self> {
        let host = remote
            .host_str()
            .ok_or(Error::Invalid)?
            .trim_matches(['[', ']']);
        let ip: std::net::IpAddr = host.parse().map_err(|_| Error::Invalid)?;
        let addr = std::net::SocketAddr::new(ip, remote.port().unwrap_or(554));
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| Error::Offline)?;
        let local = listener.local_addr().map_err(|_| Error::Offline)?;
        let routes = Routes {
            camera: remote.clone(),
            local: Url::parse(&format!("rtsp://{local}/{}", Uuid::new_v4()))
                .map_err(|_| Error::Invalid)?,
        };
        let url = Url::parse(&routes.to_client(remote.as_str())?).map_err(|_| Error::Invalid)?;
        let login = login.clone();
        let pending = Arc::new(AtomicU8::default());
        let in_flight = pending.clone();
        let task = tokio::spawn(async move {
            let (client, _) = listener.accept().await.map_err(|_| Error::Offline)?;
            drop(listener);
            let mut client_reader = FramedRead::new(client, Wire);
            let first = frame(&mut client_reader).await?;
            let Frame::Control { ref line, .. } = first else {
                return Err(Error::Protocol);
            };
            let first_method = rtsp_method(line.split_whitespace().next())?;
            let mut connecting = Step::new(login.trace, "rtsp", first_method, "anonymous");
            let upstream = TcpStream::connect(addr).await.map_err(|e| {
                connecting.transport = Some(if e.kind() == std::io::ErrorKind::TimedOut {
                    "timeout"
                } else {
                    "closed"
                });
                connecting.error(Error::Offline);
                Error::Offline
            })?;
            let mut first_step = Some(connecting);
            let mut camera = FramedRead::new(upstream, Wire);
            let mut next = Some(first);
            let mut seq = 0u64;
            loop {
                let request = if let Some(f) = next.take() {
                    f
                } else {
                    tokio::select! {
                        f=frame(&mut client_reader)=>f?,
                        f=frame(&mut camera)=>{
                            match f? {
                                Frame::Data(b)=>client_reader.get_mut().write_all(&b).await.map_err(|_|Error::Offline)?,
                                _=>return Err(Error::Protocol),
                            }
                            continue;
                        }
                    }
                };
                let (line, mut headers, body) = match request {
                    Frame::Control {
                        line,
                        headers,
                        body,
                    } => (line, headers, body),
                    Frame::Data(bytes) if seq > 0 => {
                        camera
                            .get_mut()
                            .write_all(&bytes)
                            .await
                            .map_err(|_| Error::Offline)?;
                        continue;
                    }
                    _ => return Err(Error::Protocol),
                };
                let mut fields = line.split_whitespace();
                let method = rtsp_method(fields.next())?;
                let uri = fields.next().ok_or(Error::Protocol)?;
                let uri = if seq > 0 && method == "OPTIONS" && uri == "*" {
                    "*".to_owned()
                } else {
                    routes.to_camera(uri)?
                };
                let downstream_seq = get(&headers, "CSeq").ok_or(Error::Protocol)?.to_owned();
                headers.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("CSeq") && !k.eq_ignore_ascii_case("Authorization")
                });
                let mut auth = None;
                loop {
                    seq += 1;
                    let mut outbound = headers.clone();
                    outbound.push(("CSeq".into(), seq.to_string()));
                    if let Some((value, _)) = &auth {
                        outbound.push(("Authorization".into(), String::clone(value)));
                    }
                    let stage = if auth.is_none() {
                        Pending::None
                    } else if method == "TEARDOWN" {
                        Pending::Teardown
                    } else {
                        Pending::Login
                    };
                    in_flight.store(stage as u8, Ordering::Release);
                    let auth_name = auth
                        .as_ref()
                        .map_or("anonymous", |(_, offered)| scheme(offered));
                    let mut trace = first_step
                        .take()
                        .unwrap_or_else(|| Step::new(login.trace, "rtsp", method, auth_name));
                    // If the measurement deadline cancels this exchange, the pending
                    // authentication determines what finish() can report for it.
                    trace.outcome = match stage {
                        Pending::None => "offline",
                        Pending::Login => "login_unknown",
                        Pending::Teardown => "teardown_unconfirmed",
                    };
                    let result = async {
                        send(
                            camera.get_mut(),
                            &format!("{method} {uri} RTSP/1.0"),
                            &outbound,
                            &body,
                        )
                        .await?;
                        let (line, mut h, mut data) = loop {
                            match frame(&mut camera).await? {
                                Frame::Control {
                                    line,
                                    headers,
                                    body,
                                } => break (line, headers, body),
                                Frame::Data(b) => client_reader
                                    .get_mut()
                                    .write_all(&b)
                                    .await
                                    .map_err(|_| Error::Offline)?,
                            }
                        };
                        let status = line
                            .strip_prefix("RTSP/1.0 ")
                            .and_then(|s| s.split_whitespace().next())
                            .and_then(|s| s.parse::<u16>().ok())
                            .ok_or(Error::Protocol)?;
                        trace.status = Some(status);
                        if matches!(status, 401 | 403) {
                            trace.offers(
                                h.iter()
                                    .filter(|(name, _)| {
                                        name.eq_ignore_ascii_case("WWW-Authenticate")
                                    })
                                    .map(|(_, v)| v.as_str()),
                            );
                        }
                        if get(&h, "CSeq").and_then(|v| v.parse().ok()) != Some(seq) {
                            return Err(Error::Protocol);
                        }
                        in_flight.store(Pending::None as u8, Ordering::Release);
                        match status {
                            423 | 429 => return Err(Error::Locked),
                            403 => {
                                if get(&h, "WWW-Authenticate").is_some() {
                                    let offered = challenge(
                                        h.iter()
                                            .filter(|(k, _)| {
                                                k.eq_ignore_ascii_case("WWW-Authenticate")
                                            })
                                            .map(|(_, v)| v.as_str()),
                                        login.allow_basic || auth.is_some(),
                                    )?;
                                    return Err(auth
                                        .as_ref()
                                        .map_or(Error::Protocol, |(_, previous)| {
                                            refusal(previous, &offered)
                                        }));
                                }
                                return Err(if auth.is_some() {
                                    Error::Refused
                                } else {
                                    Error::Protocol
                                });
                            }
                            401 => {
                                let mut offered = challenge(
                                    h.iter()
                                        .filter(|(k, _)| k.eq_ignore_ascii_case("WWW-Authenticate"))
                                        .map(|(_, v)| v.as_str()),
                                    login.allow_basic || auth.is_some(),
                                )?;
                                if let Some((_, previous)) = &auth {
                                    return Err(refusal(previous, &offered));
                                }
                                let value = offered
                                    .respond(&PasswordParams {
                                        username: &login.username,
                                        password: &login.password,
                                        uri: &uri,
                                        method,
                                        body: Some(&body),
                                    })
                                    .map_err(|_| Error::Protocol)?;
                                trace.outcome =
                                    if matches!(offered, http_auth::PasswordClient::Digest(_)) {
                                        "try_digest"
                                    } else {
                                        "try_basic"
                                    };
                                auth = Some((value, offered));
                                return Ok(false);
                            }
                            300..=399 => return Err(Error::UnsupportedEndpoint(None)),
                            _ => {}
                        }
                        h.retain(|(k, _)| !k.eq_ignore_ascii_case("CSeq"));
                        h.push(("CSeq".into(), downstream_seq.clone()));
                        for (k, v) in &mut h {
                            *v = routes.header(k, v)?;
                        }
                        if method == "DESCRIBE" && status == 200 {
                            data = routes.sdp(&data)?;
                        }
                        send(client_reader.get_mut(), &line, &h, &data).await?;
                        if (200..=299).contains(&status)
                            && auth.is_some()
                            && let Some(proven) = &proven
                        {
                            proven.store(true, Ordering::Relaxed);
                        }
                        trace.outcome = match status {
                            200..=299 => "ok",
                            453 | 503 => "session_refused",
                            415 | 461 => "unsupported",
                            _ => "offline",
                        };
                        Ok(true)
                    }
                    .await;
                    match result {
                        Err(e) => {
                            trace.error(e);
                            if in_flight.load(Ordering::Acquire) != Pending::None as u8 {
                                if e == Error::Offline && method == "TEARDOWN" {
                                    trace.outcome = "teardown_unconfirmed";
                                } else {
                                    trace.error(Error::LoginUnknown);
                                }
                            }
                            return Err(e);
                        }
                        Ok(false) => continue,
                        Ok(true) if method == "TEARDOWN" => return Ok(()),
                        Ok(true) => {}
                    }
                    break;
                }
            }
        });
        Ok(Self { url, task, pending })
    }
    pub async fn finish<T>(&mut self, result: Result<T>) -> Result<T> {
        // Retina can finish teardown as soon as its connection closes. Collect the
        // relay's actual response (especially a refusal) before interpreting EOF.
        if let Ok(done) =
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut self.task).await
        {
            match done {
                Ok(Err(Error::Protocol))
                    if self.pending.load(Ordering::Acquire) != Pending::None as u8 =>
                {
                    return Err(Error::LoginUnknown);
                }
                Ok(Err(e)) if e != Error::Offline => return Err(e),
                Err(_) => return Err(Error::Protocol),
                _ => {}
            }
        } else {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
        let pending = self.pending.load(Ordering::Acquire);
        if pending == Pending::Login as u8
            || (pending == Pending::Teardown as u8 && result.is_err())
        {
            return Err(Error::LoginUnknown);
        }
        result
    }
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equivalent_origins_route_headers_tracks_and_requests() {
        for (selected, advertised) in [
            ("rtsp://Fixture", "RTSP://FIXTURE:554"),
            ("rtsp://fixture:554/", "rtsp://Fixture"),
        ] {
            let routes = Routes {
                camera: Url::parse(selected).unwrap(),
                local: Url::parse("rtsp://relay:8554/nonce").unwrap(),
            };
            let local = routes.local.as_str();
            for value in [advertised.to_owned(), format!("{advertised}/")] {
                for h in ["Content-Base", "Content-Location"] {
                    assert_eq!(routes.header(h, &value).unwrap(), format!("{local}/"));
                }
            }
            assert_eq!(
                routes
                    .header(
                        "RTP-Info",
                        &format!("url={advertised}/audio;seq=7, url={advertised}/video;seq=8")
                    )
                    .unwrap(),
                format!("url={local}/audio;seq=7, url={local}/video;seq=8")
            );
            let sdp = format!(
                "s={advertised}/label\r\na=control:{advertised}\r\na=control:/video\r\na=control:relative"
            );
            assert_eq!(routes.sdp(sdp.as_bytes()).unwrap(), format!("s={advertised}/label\r\na=control:{local}/\r\na=control:{local}/video\r\na=control:relative").as_bytes());
            let selected = &routes.camera[..url::Position::BeforePath];
            assert_eq!(
                routes
                    .to_camera("RTSP://RELAY:8554/nonce/video?q=1")
                    .unwrap(),
                format!("{selected}/video?q=1")
            );
            for uri in [
                "rtsp://relay:8554/nonce2/video",
                "rtsp://relay/nonce/video",
                "rtsp://other:8554/nonce/video",
            ] {
                assert_eq!(routes.to_camera(uri), Err(Error::UnsupportedEndpoint(None)));
            }
            for uri in [
                "rtsp://fixture:555/video",
                "rtsp://other/video",
                "//other/video",
                "rtsp://user@fixture/video",
            ] {
                assert_eq!(routes.to_client(uri), Err(Error::UnsupportedEndpoint(None)));
            }
        }
    }
}
