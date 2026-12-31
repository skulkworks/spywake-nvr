//! Speaking through a camera: the ONVIF back channel (Streaming Specification, section 5.3).
//!
//! A connection of its own is asked for the camera's description with a header that says we would speak, and a camera that
//! can take it lists one more sound track, marked `a=sendonly`. That track alone is set up, so nothing comes back but
//! reports. **The header never goes on a connection that records:** a camera without a speaker may answer it with 404.
//!
//! `retina` can send too, but only in the first format a camera lists, and it holds back small packets. What was missing
//! for a client of our own was little: the frames and the login are `rtsp.rs`'s and `transport.rs`'s.
use crate::{
    Error, Login, Result,
    rtsp::{Frame, Headers, Wire, frame, get, send},
    transport::{Http, challenge, refusal},
};
use futures_util::FutureExt;
use http_auth::{PasswordClient, PasswordParams};
use std::{fmt, time::Duration};
use tokio::{io::AsyncWriteExt, net::TcpStream, time::timeout};
use tokio_util::codec::FramedRead;
use url::Url;

const BACK_CHANNEL: &str = "www.onvif.org/ver20/backchannel";
/// How long a camera may take over one answer, and over the connection itself.
const ANSWER: Duration = Duration::from_secs(5);
/// How long it may take to accept a block. One that doesn't is as good as gone.
const BLOCK: Duration = Duration::from_secs(1);

/// One format a camera takes on its talk track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    /// Its name in capitals, as in RFC 3551 or its own RFC: `PCMA`, `PCMU`, `MPEG4-GENERIC`, `L16`.
    pub encoding: String,
    /// Samples a second.
    pub rate: u32,
    /// Channels.
    pub channels: u8,
    /// For `MPEG4-GENERIC`: whether its blocks are taken as RFC 3640 AAC-hbr has them. A camera that says nothing about it
    /// takes them so.
    pub hbr: bool,
    payload: u8,
}

impl Format {
    /// A format as a camera would list it, under its number `payload`.
    pub fn new(encoding: &str, rate: u32, channels: u8, hbr: bool, payload: u8) -> Self {
        Self {
            encoding: encoding.to_ascii_uppercase(),
            rate,
            channels,
            hbr,
            payload,
        }
    }
}

/// The question whether a camera can be spoken through failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unanswered {
    /// Why.
    pub error: Error,
    /// Whether the login had been sent and this may have been a refusal of it. Not where the camera had accepted it on the
    /// same connection, unless it then refused it in so many words.
    pub login_sent: bool,
}

/// A connection to a camera that has said what it takes.
pub struct BackChannel {
    line: Line,
    /// Every format of its talk track in the camera's order; none when it offers no way to talk.
    pub formats: Vec<Format>,
    track: String,
}
impl fmt::Debug for BackChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BackChannel({:?})", self.formats)
    }
}

/// A camera's speaker, open.
pub struct Speaker {
    line: Line,
    /// Where the camera listens. It has the last word on it, whatever it was asked for: a Dahua takes twice the track's
    /// number, and what comes on another channel goes nowhere, without an error.
    channel: u8,
    payload: u8,
    aac: bool,
    sequence: u16,
    source: [u8; 4],
}

impl BackChannel {
    /// Connects to a camera and asks whether and how it can be spoken through. Nothing is started, and nothing sounds.
    pub async fn ask(url: &Url, login: Option<Login>) -> std::result::Result<Self, Unanswered> {
        let mut line = Line::connect(url, login)
            .await
            .map_err(|error| Unanswered {
                error,
                login_sent: false,
            })?;
        let accept = [("Accept", "application/sdp"), ("Require", BACK_CHANNEL)];
        let asked = line.ask("DESCRIBE", url.as_str(), &accept).await;
        let answer = asked.map_err(|error| line.unanswered(error))?;
        let base = ["Content-Base", "Content-Location"]
            .iter()
            .find_map(|name| get(&answer.headers, name))
            .unwrap_or(url.as_str());
        let track = match answer.status {
            200..=299 => talk_track(&answer.body, base),
            _ => None,
        };
        let (track, formats) = track.unwrap_or_default();
        Ok(Self {
            line,
            formats,
            track,
        })
    }

    /// Whether the camera asked for the login and took it.
    pub fn login_accepted(&self) -> bool {
        self.line.accepted
    }

    /// Opens the camera's speaker for one of its formats. A camera may ask for the login only here.
    pub async fn open(self, format: &Format) -> std::result::Result<Speaker, Unanswered> {
        let mut line = self.line;
        let channel = match line.begin(&self.track).await {
            Ok(channel) => channel,
            Err(error) => return Err(line.unanswered(error)),
        };
        let random = uuid::Uuid::new_v4().into_bytes();
        Ok(Speaker {
            line,
            channel,
            payload: format.payload,
            aac: format.encoding == "MPEG4-GENERIC",
            sequence: u16::from_be_bytes([random[0], random[1]]),
            source: [random[2], random[3], random[4], random[5]],
        })
    }

    /// Ends a connection that isn't wanted after all.
    pub async fn close(self) {
        self.line.end().await;
    }
}

impl Speaker {
    /// Whether the camera asked for the login and took it.
    pub fn login_accepted(&self) -> bool {
        self.line.accepted
    }

    /// Sends one block that begins at `tick` of the format's own clock. `first` marks the first after a silence.
    pub async fn send(&mut self, block: &[u8], tick: u32, first: bool) -> Result<()> {
        let before: &[u8] = if self.aac {
            // RFC 3640: 16 bits of headers, which are 13 bits of the block's size and 3 of its number.
            let size = u16::try_from(block.len())
                .ok()
                .filter(|n| *n < 1 << 13)
                .ok_or(Error::Invalid)?;
            let size = (size << 3).to_be_bytes();
            &[0, 16, size[0], size[1]]
        } else {
            &[]
        };
        let long = u16::try_from(12 + before.len() + block.len()).map_err(|_| Error::Invalid)?;
        let mut out = Vec::with_capacity(4 + usize::from(long));
        out.extend([b'$', self.channel]);
        out.extend(long.to_be_bytes());
        // A whole block of AAC ends in its packet, which the same mark says.
        let mark = u8::from(first || self.aac) << 7;
        out.extend([0x80, self.payload | mark]);
        out.extend(self.sequence.to_be_bytes());
        out.extend(tick.to_be_bytes());
        out.extend(self.source);
        out.extend(before);
        out.extend(block);
        self.sequence = self.sequence.wrapping_add(1);
        let written = timeout(BLOCK, self.line.stream.get_mut().write_all(&out)).await;
        match written {
            Ok(Ok(())) => Ok(()),
            _ => Err(Error::Offline),
        }
    }

    /// Reads what the camera says meanwhile and comes back when it has hung up. May be dropped and called again.
    pub async fn gone(&mut self) {
        while frame(&mut self.line.stream).await.is_ok() {}
    }

    /// Tells the camera that it is over and hangs up.
    pub async fn close(self) {
        self.line.end().await;
    }
}

/// How many sound outputs a Dahua-made camera says it has, by its own interface; None where it doesn't know the question.
///
/// It is asked only for more certainty, of a login the camera's video goes by. So nothing but a plain refusal is held
/// against that login: not a port that doesn't answer, nor the 400 of a camera that has no such question.
pub async fn outputs(
    management: &Url,
    login: Option<Login>,
) -> std::result::Result<Option<u32>, Unanswered> {
    ask_outputs(management, login)
        .await
        .map_err(|error| Unanswered {
            error,
            login_sent: matches!(error, Error::Refused | Error::Locked),
        })
}

async fn ask_outputs(management: &Url, login: Option<Login>) -> Result<Option<u32>> {
    let host = management.host_str().ok_or(Error::Invalid)?;
    let port = management.port_or_known_default().ok_or(Error::Invalid)?;
    let address = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await
        .map_err(|_| Error::Offline)?
        .next()
        .ok_or(Error::Offline)?;
    let http = match login {
        Some(login) => Http::new(address, login, management.clone())?,
        None => Http::new_anonymous(address, management.clone())?,
    };
    let path = "/cgi-bin/devAudioOutput.cgi";
    match http
        .get("devAudioOutput", path, &[("action", "getCollect")])
        .await
    {
        Ok(text) => Ok(text
            .lines()
            .find_map(|l| l.trim().strip_prefix("result=")?.trim().parse().ok())),
        Err(Error::Unsupported) => Ok(None),
        Err(e) => Err(e),
    }
}

struct Answer {
    status: u16,
    headers: Headers,
    body: Vec<u8>,
}
impl Answer {
    fn done(self) -> Result<Self> {
        match self.status {
            200..=299 => Ok(self),
            _ => Err(Error::SessionRefused),
        }
    }
}

/// One RTSP connection over TCP, one question at a time.
struct Line {
    stream: FramedRead<TcpStream, Wire>,
    url: String,
    login: Option<Login>,
    /// What the camera asked for, once it has.
    asked: Option<PasswordClient>,
    login_sent: bool,
    /// The camera has taken the login on this connection.
    accepted: bool,
    session: Option<String>,
    sequence: u32,
}
impl Line {
    async fn connect(url: &Url, login: Option<Login>) -> Result<Self> {
        let host = url
            .host_str()
            .ok_or(Error::Invalid)?
            .trim_matches(['[', ']']);
        let stream = timeout(
            ANSWER,
            TcpStream::connect((host, url.port().unwrap_or(554))),
        )
        .await
        .map_err(|_| Error::Offline)?
        .map_err(|_| Error::Offline)?;
        // A block of voice is small, and must not wait for the next.
        stream.set_nodelay(true).map_err(|_| Error::Offline)?;
        Ok(Self {
            stream: FramedRead::new(stream, Wire),
            url: url.as_str().to_owned(),
            login,
            asked: None,
            login_sent: false,
            accepted: false,
            session: None,
            sequence: 0,
        })
    }

    fn unanswered(&self, error: Error) -> Unanswered {
        let refused = matches!(error, Error::Refused | Error::Locked);
        Unanswered {
            error,
            login_sent: self.login_sent && (refused || !self.accepted),
        }
    }

    /// Sets up the talk track and starts it: the channel the camera listens on.
    async fn begin(&mut self, track: &str) -> Result<u8> {
        let transport = "RTP/AVP/TCP;unicast;interleaved=0-1";
        let setup = [("Transport", transport), ("Require", BACK_CHANNEL)];
        let answer = self.ask("SETUP", track, &setup).await?.done()?;
        // Without its word for it the sound would go nowhere, and nobody would know.
        let channel = get(&answer.headers, "Transport")
            .and_then(channel)
            .ok_or(Error::Protocol)?;
        let url = self.url.clone();
        let play = [("Range", "npt=0.000-"), ("Require", BACK_CHANNEL)];
        self.ask("PLAY", &url, &play).await?.done()?;
        Ok(channel)
    }

    async fn ask(&mut self, method: &str, url: &str, headers: &[(&str, &str)]) -> Result<Answer> {
        // The camera asks for the login once, and perhaps for a new one-time number later. One that took the login may ask
        // for that without saying that the old one is stale, so then it is a refusal only the second time.
        let mut renew = self.accepted;
        for _ in 0..3 {
            let answer = timeout(ANSWER, self.exchange(method, url, headers))
                .await
                .map_err(|_| Error::Offline)??;
            match answer.status {
                401 => {
                    let login = self.login.as_ref().ok_or(Error::NoCredential)?;
                    let offers = answer.headers.iter();
                    let offers = offers
                        .filter(|(k, _)| k.eq_ignore_ascii_case("WWW-Authenticate"))
                        .map(|(_, v)| v.as_str());
                    let offered = challenge(offers, login.allow_basic)?;
                    if let Some(before) = self.asked.replace(offered)
                        && let Some(now) = &self.asked
                        && !crate::transport::is_stale_digest(&before, now)
                        && !std::mem::take(&mut renew)
                    {
                        return Err(refusal(&before, now));
                    }
                }
                423 | 429 => return Err(Error::Locked),
                // Not the login's fault: the recorder uses the same one.
                403 | 453 | 500..=550 => return Err(Error::SessionRefused),
                300..=399 => return Err(Error::UnsupportedEndpoint(None)),
                _ => {
                    self.accepted |= self.login_sent;
                    if let Some(session) = get(&answer.headers, "Session") {
                        let id = session.split(';').next().unwrap_or_default().trim();
                        self.session = Some(id.to_owned());
                    }
                    return Ok(answer);
                }
            }
        }
        Err(Error::LoginUnknown)
    }

    async fn exchange(
        &mut self,
        method: &str,
        url: &str,
        extra: &[(&str, &str)],
    ) -> Result<Answer> {
        self.sequence += 1;
        let mut headers: Headers = vec![
            ("CSeq".into(), self.sequence.to_string()),
            ("User-Agent".into(), "rtsp-client".into()),
        ];
        if let (Some(asked), Some(login)) = (self.asked.as_mut(), &self.login) {
            let proof = asked
                .respond(&PasswordParams {
                    username: &login.username,
                    password: &login.password,
                    uri: url,
                    method,
                    body: Some(&[]),
                })
                .map_err(|_| Error::Protocol)?;
            headers.push(("Authorization".into(), proof));
            self.login_sent = true;
        }
        if let Some(session) = &self.session {
            headers.push(("Session".into(), session.clone()));
        }
        headers.extend(extra.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        let line = format!("{method} {url} RTSP/1.0");
        send(self.stream.get_mut(), &line, &headers, &[]).await?;
        loop {
            // The camera may send reports in between.
            if let Frame::Control {
                line,
                headers,
                body,
            } = frame(&mut self.stream).await?
            {
                let status = line
                    .strip_prefix("RTSP/1.0 ")
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse().ok())
                    .ok_or(Error::Protocol)?;
                return Ok(Answer {
                    status,
                    headers,
                    body,
                });
            }
        }
    }

    /// Says goodbye where a session was opened, without waiting long for the answer, and hangs up.
    async fn end(mut self) {
        if self.session.is_some() {
            let url = self.url.clone();
            let bye = self.ask("TEARDOWN", &url, &[]).map(drop);
            let _ = timeout(Duration::from_secs(1), bye).await;
        }
        let _ = self.stream.get_mut().shutdown().await;
    }
}

/// The first of the channels a camera's Transport header names.
fn channel(transport: &str) -> Option<u8> {
    let given = transport.split(';').find_map(|part| {
        let (name, channels) = part.split_once('=')?;
        let named = name.trim().eq_ignore_ascii_case("interleaved");
        named.then_some(channels)
    })?;
    given.split('-').next()?.trim().parse().ok()
}

/// The track a camera listens on, as an address to set up, with its formats.
fn talk_track(sdp: &[u8], base: &str) -> Option<(String, Vec<Format>)> {
    let sdp = String::from_utf8_lossy(sdp);
    let mut parts: Vec<Vec<&str>> = vec![vec![]];
    for line in sdp.lines().map(str::trim_end) {
        if line.starts_with("m=") {
            parts.push(vec![]);
        }
        parts.last_mut()?.push(line);
    }
    let part = parts
        .into_iter()
        .skip(1)
        .find(|p| p[0].starts_with("m=audio") && p.contains(&"a=sendonly"))?;
    let said = |name: &str, payload: &str| {
        part.iter().find_map(|l| {
            let (number, rest) = l.strip_prefix(name)?.split_once(' ')?;
            (number == payload).then(|| rest.trim())
        })
    };
    let formats = part[0].split_whitespace().skip(3).filter_map(|number| {
        let payload: u8 = number.parse().ok().filter(|p| *p < 128)?;
        // RFC 3551 has numbers for these two that need no line of their own.
        let map = said("a=rtpmap:", number).or(match payload {
            0 => Some("PCMU/8000"),
            8 => Some("PCMA/8000"),
            _ => None,
        })?;
        let mut words = map.split('/');
        let encoding = words.next()?.to_ascii_uppercase();
        let hbr = said("a=fmtp:", number).is_none_or(|about| {
            let has = |want: &str| {
                about
                    .split(';')
                    .any(|p| p.trim().eq_ignore_ascii_case(want))
            };
            has("mode=AAC-hbr") && has("sizelength=13") && has("indexlength=3")
        });
        Some(Format {
            hbr: hbr && encoding == "MPEG4-GENERIC",
            encoding,
            rate: words.next()?.trim().parse().ok()?,
            channels: words.next().map_or(Some(1), |n| n.trim().parse().ok())?,
            payload,
        })
    });
    let formats: Vec<_> = formats.collect();
    let control = part
        .iter()
        .find_map(|l| l.strip_prefix("a=control:"))
        .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_graphic()))?;
    let track = if control.contains("://") {
        control.to_owned()
    } else if control.starts_with('/') {
        let base = Url::parse(base).ok()?;
        format!("{}{control}", &base[..url::Position::BeforePath])
    } else {
        format!("{}/{control}", base.trim_end_matches('/'))
    };
    Some((track, formats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_talk_track_is_told_from_the_microphones_and_its_formats_are_read() {
        // From a real camera: AAC alone, and nothing about how its blocks are packed.
        let sdp = "v=0\r\na=control:*\r\nm=video 0 RTP/AVP 98\r\na=control:trackID=0\r\na=rtpmap:98 H265/90000\r\na=recvonly\r\n\
            m=audio 0 RTP/AVP 97\r\na=control:trackID=1\r\na=rtpmap:97 MPEG4-GENERIC/16000\r\na=recvonly\r\n\
            m=audio 0 RTP/AVP 104\r\na=control:trackID=5\r\na=rtpmap:104 MPEG4-GENERIC/16000\r\na=sendonly\r\n";
        let (track, formats) = talk_track(sdp.as_bytes(), "rtsp://camera/live?x=1/").unwrap();
        assert_eq!(track, "rtsp://camera/live?x=1/trackID=5");
        let aac = Format {
            encoding: "MPEG4-GENERIC".into(),
            rate: 16_000,
            channels: 1,
            hbr: true,
            payload: 104,
        };
        assert_eq!(formats, [aac]);
        // Without the way to talk there is only the microphone.
        let heard = sdp.split("m=audio 0 RTP/AVP 104").next().unwrap();
        assert_eq!(talk_track(heard.as_bytes(), "rtsp://camera/"), None);

        // A path from the camera's root.
        let rooted = sdp.replace("a=control:trackID=5", "a=control:/talk/5");
        let (track, _) = talk_track(rooted.as_bytes(), "rtsp://camera:554/live?x=1/").unwrap();
        assert_eq!(track, "rtsp://camera:554/talk/5");

        // Many formats, one with a well-known number and no line, one that packs its blocks another way.
        let many = "m=audio 0 RTP/AVP 97 8 0 104\r\na=control:rtsp://camera/talk\r\na=rtpmap:97 L16/16000/2\r\n\
            a=rtpmap:0 PCMU/8000\r\na=rtpmap:104 mpeg4-generic/16000/1\r\na=fmtp:104 mode=AAC-lbr; sizelength=6;indexlength=2\r\na=sendonly\r\n";
        let (track, formats) = talk_track(many.as_bytes(), "rtsp://camera/").unwrap();
        assert_eq!(track, "rtsp://camera/talk");
        let told: Vec<_> = formats
            .iter()
            .map(|f| (f.encoding.as_str(), f.rate, f.channels, f.hbr, f.payload))
            .collect();
        assert_eq!(
            told,
            [
                ("L16", 16_000, 2, false, 97),
                ("PCMA", 8_000, 1, false, 8),
                ("PCMU", 8_000, 1, false, 0),
                ("MPEG4-GENERIC", 16_000, 1, false, 104)
            ]
        );
    }
}
