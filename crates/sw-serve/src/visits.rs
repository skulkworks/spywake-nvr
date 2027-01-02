//! Visits to a demo server: the way in without an account (`POST /v0/visits`), what a visit may ask for, and how much.
//!
//! All of it is here, in front of every route of the API ([`gate`]), so that no route has to remember it:
//!
//! - **What a visit may ask for is a list** ([`ALLOWED`]). A route that isn't on it is refused, so one added later is too
//!   until somebody has thought about it. `every_route_a_visit_may_ask_for_is_listed` goes through all of them.
//! - **How much is a number** ([`Limit`]): for one visit, for one address and for everybody, all in [`limits`].
//!
//! A server has none of this unless it was started with `--demo`: no route, no visits, and [`gate`] lets everything by.
//! Addresses are counted in memory for the time of the count and are never written down.
use crate::{
    Peer, Shared,
    http::{Proof, refusal},
};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, header},
    middleware::Next,
    response::Response,
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sw_api::{ApiError, Delivery, Id, IssuedToken, Item, PrincipalToken, StartVisit};
use sw_control::{
    Error, Result,
    visits::{Visit, Visits, is_visit},
};

/// Where a visit begins.
pub(crate) const PATH: &str = "/v0/visits";

/// How much of something one visit, one address and everybody together may have.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limit {
    visit: usize,
    address: usize,
    all: usize,
}

/// All the numbers. A small rented computer has to carry them, and its line: the small streams of the five demo cameras
/// together are 1.25 Mbit/s and the full ones 6.1 Mbit/s.
pub(crate) mod limits {
    use super::Limit;
    use std::time::Duration;

    /// Visits begun in an hour. A school, a mobile network and Apple's reviewers share an address; what all of them watch is
    /// limited below. With a day each, 4,800 are held at the most, which is about a megabyte of memory.
    pub(crate) const VISITS: Limit = Limit {
        visit: 1,
        address: 30,
        all: 200,
    };
    pub(crate) const VISITS_EVERY: Duration = Duration::from_secs(3600);

    /// Live streams open. A grid of five cameras has five, and one more is the camera somebody looks at closely: twenty
    /// people at once.
    pub(crate) const LIVE: Limit = Limit {
        visit: 12,
        address: 48,
        all: 120,
    };
    /// What the first screen needs. With less than this left, the demo is full for whoever comes next.
    pub(crate) const FIRST_SCREEN: usize = 6;
    /// When a full demo is worth asking again, in seconds.
    pub(crate) const FULL: u64 = 120;

    /// Recorded streams open. All five cameras at a past time have five. The server has 16 sockets for recordings, and one
    /// address can't take them all.
    pub(crate) const RECORDED: Limit = Limit {
        visit: 6,
        address: 12,
        all: 40,
    };

    /// Sockets open for live pictures, with streams on them or not. A window has up to three. The server has 64, and those
    /// that are left are for whoever looks after it, here as below.
    pub(crate) const LIVE_SOCKETS: Limit = Limit {
        visit: 6,
        address: 24,
        all: 56,
    };
    /// For recordings, of 16. A window has one.
    pub(crate) const RECORDED_SOCKETS: Limit = Limit {
        visit: 3,
        address: 6,
        all: 14,
    };
    /// For what changes, of 128. A window has one.
    pub(crate) const EVENT_SOCKETS: Limit = Limit {
        visit: 4,
        address: 40,
        all: 112,
    };

    /// These are counted by the minute.
    pub(crate) const EVERY: Duration = Duration::from_secs(60);
    /// Enhance: one is made at a time in the whole server, whoever asks.
    pub(crate) const ENHANCE: Limit = Limit {
        visit: 10,
        address: 20,
        all: 40,
    };
    /// Searches in words, for similar events and for an area. Drawing one area asks up to four times.
    pub(crate) const SEARCH: Limit = Limit {
        visit: 40,
        address: 80,
        all: 240,
    };
    /// Clips saved. The apps ask twice for each: how large it is, and for the clip.
    pub(crate) const EXPORT: Limit = Limit {
        visit: 6,
        address: 12,
        all: 24,
    };
    /// The longest clip, in microseconds: two minutes, 18 MB of a demo camera's full stream.
    pub(crate) const EXPORT_US: u64 = 120_000_000;
    /// Every request together, so that nobody keeps the database's four readers to themselves. Dragging along a timeline
    /// asks for some ten pictures a second.
    pub(crate) const REQUESTS: Limit = Limit {
        visit: 900,
        address: 1800,
        all: 9000,
    };
}

/// What is counted while it is open, and its limits.
const OPEN: [Limit; 5] = [
    limits::LIVE,
    limits::RECORDED,
    limits::LIVE_SOCKETS,
    limits::RECORDED_SOCKETS,
    limits::EVENT_SOCKETS,
];
/// The places in [`OPEN`].
const LIVE: usize = 0;
const RECORDED: usize = 1;
#[derive(Clone, Copy)]
pub(crate) enum Socket {
    Live = 2,
    Recorded = 3,
    Events = 4,
}

/// What a visit may ask for: a method and a path, where `{}` stands for one part of it. HEAD goes with GET. To write there
/// is only the end of the visit, or another visit in its place; Enhance takes a picture, and keeps nothing of it.
const ALLOWED: &[(&str, &str)] = &[
    ("POST", PATH),
    ("POST", "/v0/logout"),
    ("POST", "/v0/cameras/{}/enhanced"),
    ("GET", "/v0/info"),
    ("GET", "/v0/session"),
    ("GET", "/v0/snapshot"),
    ("GET", "/v0/events"),
    ("GET", "/v0/media"),
    ("GET", "/v0/catalog"),
    ("GET", "/v0/viewing"),
    ("GET", "/v0/camera-order"),
    ("GET", "/v0/zones"),
    ("GET", "/v0/zones/{}"),
    ("GET", "/v0/masks"),
    ("GET", "/v0/masks/{}"),
    ("GET", "/v0/coverage"),
    ("GET", "/v0/incidents"),
    ("GET", "/v0/incidents/search"),
    ("GET", "/v0/incidents/{}"),
    ("GET", "/v0/snapshots/{}"),
    ("GET", "/v0/tracks/{}"),
    ("GET", "/v0/movement"),
    ("GET", "/v0/activity"),
    ("GET", "/v0/activity/days"),
    ("GET", "/v0/cameras/{}/health"),
    ("GET", "/v0/cameras/{}/coverage"),
    ("GET", "/v0/cameras/{}/export"),
    ("GET", "/v0/cameras/{}/picture"),
    ("GET", "/v0/cameras/{}/pictures"),
    ("GET", "/v0/cameras/{}/stills"),
    ("GET", "/v0/cameras/{}/stills/nearest"),
    ("GET", "/v0/cameras/{}/stills/{}"),
    ("GET", "/v0/cameras/{}/frame"),
    ("GET", "/v0/cameras/{}/enhanced"),
    ("GET", "/v0/cameras/{}/tracks"),
];

/// What `/info` leaves out for a visit, because it can't be used: the clients then don't offer it.
pub(crate) const WITHHELD: &[&str] = &[
    sw_api::CONNECTION_V1,
    sw_api::CONNECTION_PEER_V1,
    sw_api::SERVER_PLUS_V1,
    sw_api::SERVER_OWN_NAME_V1,
    sw_api::SERVER_DOWN_WATCH_V1,
    sw_api::SERVER_CLIP_LINKS_V1,
    sw_api::SERVER_CLIP_LINKS_LIST_V1,
    sw_api::SIGN_IN_BROWSER_TICKET,
    sw_api::NOTIFICATIONS_APPLE,
    sw_api::NOTIFICATIONS_APPLE_PICTURES,
    sw_api::NOTIFICATIONS_MQTT,
    sw_api::CAMERA_TALK,
    sw_api::MODES_V1,
    sw_api::SERVER_SETTINGS,
    sw_api::REMOTE_ACCESS,
];

fn allowed(method: &Method, path: &str) -> bool {
    let method = if *method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    };
    ALLOWED.iter().any(|(m, pattern)| {
        *m == method && {
            let (mut parts, mut wanted) = (path.split('/'), pattern.split('/'));
            loop {
                match (parts.next(), wanted.next()) {
                    (None, None) => break true,
                    (Some(part), Some("{}")) if !part.is_empty() => {}
                    (Some(part), Some(want)) if part == want => {}
                    _ => break false,
                }
            }
        }
    })
}

/// Whom something is counted for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Who {
    Visit(Id),
    Address(String),
    All,
}

/// Something a visit asks for that the server counts by the minute.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Work {
    Visit,
    Request,
    Enhance,
    Search,
    Export,
}

impl Work {
    fn limit(self) -> (Limit, Duration) {
        match self {
            Self::Visit => (limits::VISITS, limits::VISITS_EVERY),
            Self::Request => (limits::REQUESTS, limits::EVERY),
            Self::Enhance => (limits::ENHANCE, limits::EVERY),
            Self::Search => (limits::SEARCH, limits::EVERY),
            Self::Export => (limits::EXPORT, limits::EVERY),
        }
    }

    /// What this request is, besides a request.
    fn of(path: &str, query: &str) -> Option<Self> {
        if path.ends_with("/enhanced") {
            Some(Self::Enhance)
        } else if path.ends_with("/export") {
            Some(Self::Export)
        } else if path == "/v0/incidents/search"
            || path == "/v0/movement"
            || serde_urlencoded::from_str::<Vec<(String, String)>>(query)
                .is_ok_and(|query| query.iter().any(|(name, _)| name == "area"))
        {
            Some(Self::Search)
        } else {
            None
        }
    }
}

/// Counts from the first of a stretch of time to its end, and then from nothing again.
struct Count {
    since: Instant,
    used: HashMap<Who, usize>,
}

/// What is counted: `limits` for whom, and the sum so far. The one that is full, if any.
fn full(used: &HashMap<Who, usize>, limit: Limit, whom: &[Who], more: usize) -> Option<usize> {
    whom.iter().position(|who| {
        let most = match who {
            Who::Visit(_) => limit.visit,
            Who::Address(_) => limit.address,
            Who::All => limit.all,
        };
        used.get(who).copied().unwrap_or(0) + more > most
    })
}

/// Why something is refused, for the person: the server's words are what the clients show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    /// No room for another person.
    Full,
    /// Many visits from this address.
    Visits,
    /// This visit, or its address, asked for much in a short time.
    Yours,
    /// Everybody together did.
    Everybodys,
}

impl Busy {
    fn response(self, seconds: u64) -> Response {
        let (reason, message) = match self {
            Self::Full => ("demo_full", "The demo is full right now."),
            Self::Visits => (
                "demo_visits",
                "The demo has had many visits from your network.",
            ),
            Self::Yours => ("demo_limit", "That’s a lot at once for the demo."),
            Self::Everybodys => ("demo_busy", "Many people are trying the demo right now."),
        };
        let body = ApiError {
            code: "rate_limited".into(),
            message: message.into(),
            field: None,
            current_version: None,
            reason: Some(reason.into()),
        };
        refusal(Error::Throttled(seconds), Some(body))
    }
}

/// Whoever is asking: a visit and the address it comes from.
#[derive(Clone)]
pub(crate) struct Visitor {
    visit: Visit,
    address: String,
}

impl Visitor {
    fn whom(&self) -> [Who; 3] {
        [
            Who::Visit(self.visit.id.clone()),
            Who::Address(self.address.clone()),
            Who::All,
        ]
    }
}

/// The address a visit is counted for: all of an IPv6 network's, since one home has as many as it likes.
fn address(peer: &Peer) -> String {
    match peer.ip().map(|ip| ip.to_canonical()) {
        Some(IpAddr::V6(ip)) => {
            let s = ip.segments();
            format!("{:x}:{:x}:{:x}:{:x}", s[0], s[1], s[2], s[3])
        }
        Some(ip) => ip.to_string(),
        None => peer.source(),
    }
}

/// What is open now of each kind in [`OPEN`], by whom.
type Open = [HashMap<Who, usize>; OPEN.len()];

/// The API's side of visits, there only on a demo server.
pub(crate) struct Demo {
    visits: Visits,
    counts: Mutex<HashMap<Work, Count>>,
    open: Mutex<Open>,
}

impl Demo {
    pub(crate) fn new(visits: Visits) -> Arc<Self> {
        visits.open();
        Arc::new(Self {
            visits,
            counts: Mutex::default(),
            open: Mutex::default(),
        })
    }

    /// Count one of `work`, or say who has had enough and for how many seconds.
    fn count(&self, work: Work, whom: &[Who], now: Instant) -> std::result::Result<(), Refused> {
        let (limit, every) = work.limit();
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let count = counts.entry(work).or_insert_with(|| Count {
            since: now,
            used: HashMap::new(),
        });
        let gone = now.saturating_duration_since(count.since);
        if gone >= every {
            *count = Count {
                since: now,
                used: HashMap::new(),
            };
        }
        if let Some(who) = full(&count.used, limit, whom, 1) {
            let left = every.saturating_sub(now.saturating_duration_since(count.since));
            return Err((whom[who].clone(), left.as_secs() + 1));
        }
        for who in whom {
            *count.used.entry(who.clone()).or_default() += 1;
        }
        Ok(())
    }

    /// Whether there is no room for another first screen.
    fn is_full(&self) -> bool {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        // Its streams, their socket and the one for what changes.
        let first = [
            (LIVE, limits::FIRST_SCREEN),
            (Socket::Live as usize, 1),
            (Socket::Events as usize, 1),
        ];
        first
            .into_iter()
            .any(|(kind, count)| full(&open[kind], OPEN[kind], &[Who::All], count).is_some())
    }

    /// The visit going on that these headers belong to.
    fn visit(&self, headers: &HeaderMap) -> Option<Visit> {
        tokens(headers).find_map(|(token, cookie)| self.visits.find(token, cookie))
    }

    /// Whether this is the token of a visit going on.
    pub(crate) fn knows(&self, token: &str, cookie: bool) -> bool {
        self.visits.find(token, cookie).is_some()
    }
}

type Refused = (Who, u64);

/// One socket and its streams, counted until it closes.
pub(crate) struct Watching {
    demo: Arc<Demo>,
    visitor: Visitor,
    /// Of each kind in [`OPEN`].
    open: [usize; OPEN.len()],
}

impl Watching {
    /// For a new socket of `visitor`, refused where there are enough; `None` for anybody who isn't on a visit.
    pub(crate) fn begin(
        shared: &Shared,
        visitor: Option<Visitor>,
        socket: Socket,
    ) -> Result<Option<Self>> {
        let (Some(demo), Some(visitor)) = (shared.demo.get(), visitor) else {
            return Ok(None);
        };
        let mut new = Self::none(demo, visitor);
        let mut open = [0; OPEN.len()];
        open[socket as usize] = 1;
        new.change(open, true)?;
        Ok(Some(new))
    }

    fn none(demo: &Arc<Demo>, visitor: Visitor) -> Self {
        Self {
            demo: demo.clone(),
            visitor,
            open: [0; OPEN.len()],
        }
    }

    /// Room for as many streams, before they are opened. Those it has keep their places until [`Watching::settle`] says what
    /// became of it.
    pub(crate) fn reserve(&mut self, live: usize, recorded: usize) -> Result<()> {
        let mut open = self.open;
        open[LIVE] = open[LIVE].max(live);
        open[RECORDED] = open[RECORDED].max(recorded);
        self.change(open, true)
    }

    /// The streams the socket has now, no more than it had places for.
    pub(crate) fn settle(&mut self, live: usize, recorded: usize) {
        let mut open = self.open;
        (open[LIVE], open[RECORDED]) = (live, recorded);
        // Without a limit nothing is refused.
        let _ = self.change(open, false);
    }

    fn change(&mut self, to: [usize; OPEN.len()], limited: bool) -> Result<()> {
        let whom = self.visitor.whom();
        let mut open = self.demo.open.lock().unwrap_or_else(|e| e.into_inner());
        for (kind, limit) in OPEN.into_iter().enumerate() {
            let more = to[kind].saturating_sub(self.open[kind]);
            if limited && more > 0 && full(&open[kind], limit, &whom, more).is_some() {
                return Err(Error::Throttled(10));
            }
        }
        for (kind, &count) in to.iter().enumerate() {
            count_as(&mut open[kind], &whom, self.open[kind], count);
        }
        self.open = to;
        Ok(())
    }
}

/// `whom` had `before` and has `after` now. What has none leaves nothing behind.
fn count_as(used: &mut HashMap<Who, usize>, whom: &[Who], before: usize, after: usize) {
    for who in whom {
        let sum = used.entry(who.clone()).or_default();
        *sum = (*sum + after).saturating_sub(before);
        if *sum == 0 {
            used.remove(who);
        }
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.change([0; OPEN.len()], false);
    }
}

/// The visits' tokens a request carries, and whether each came as a cookie. Read as `Proof::read` does, which goes on to
/// refuse a request with two of them.
fn tokens(headers: &HeaderMap) -> impl Iterator<Item = (&str, bool)> {
    let bearer = headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|v| v.to_str().ok()?.strip_prefix("Bearer "))
        .map(|token| (token, false));
    let cookies = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| crate::http::session_cookie(v).ok()?)
        .map(|token| (token, true));
    bearer.chain(cookies).filter(|(token, _)| is_visit(token))
}

/// In front of every route: a request on a visit goes on only if it is on the list and within the limits. One whose visit has
/// ended goes on as anybody's without a sign-in, so a browser that still has its cookie can begin again or sign in. A server
/// that is no demo doesn't look at any of it.
pub(crate) async fn gate(
    State(shared): State<Arc<Shared>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(demo) = shared.demo.get() else {
        return next.run(request).await;
    };
    let Some(visit) = demo.visit(request.headers()) else {
        return next.run(request).await;
    };
    if !allowed(request.method(), request.uri().path()) {
        let body = ApiError {
            code: "forbidden".into(),
            message: "This isn’t part of the demo.".into(),
            field: None,
            current_version: None,
            reason: Some("demo".into()),
        };
        return refusal(Error::Rule("forbidden"), Some(body));
    }
    let peer = request.extensions().get::<Peer>();
    let address = peer.map_or_else(String::new, address);
    let visitor = Visitor { visit, address };
    let (whom, now) = (visitor.whom(), Instant::now());
    let uri = request.uri();
    let work = Work::of(uri.path(), uri.query().unwrap_or(""));
    for work in [Some(Work::Request), work].into_iter().flatten() {
        if let Err((who, seconds)) = demo.count(work, &whom, now) {
            let busy = match who {
                Who::All => Busy::Everybodys,
                _ => Busy::Yours,
            };
            return busy.response(seconds);
        }
    }
    request.extensions_mut().insert(visitor);
    next.run(request).await
}

/// `POST /v0/visits`: a visit for whoever asks, while there is room. It takes the place of the one they are on.
pub(crate) async fn begin(
    shared: &Shared,
    peer: &Peer,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response> {
    let demo = shared.demo.get().ok_or(Error::Rule("not_found"))?;
    // A page of another origin is refused here, and one without an origin gets no cookie.
    Proof::read(peer.clone(), headers, &Method::POST, &shared.origin)?;
    if matches!(peer, Peer::Owner) {
        return Err(Error::Rule("forbidden"));
    }
    let bytes = tokio::time::timeout(Duration::from_secs(5), axum::body::to_bytes(body, 1024))
        .await
        .map_err(|_| Error::Rule("malformed"))?
        .map_err(|_| Error::Rule("too_large"))?;
    let StartVisit { delivery } =
        serde_json::from_slice(&bytes).map_err(|_| Error::Rule("malformed"))?;
    let cookie = matches!(delivery, Delivery::Cookie);
    if cookie && !headers.contains_key(header::ORIGIN) {
        return Err(Error::Rule("forbidden"));
    }
    if demo.is_full() {
        return Ok(Busy::Full.response(limits::FULL));
    }
    let whom = [Who::Address(address(peer)), Who::All];
    if let Err((who, seconds)) = demo.count(Work::Visit, &whom, Instant::now()) {
        let busy = match who {
            Who::All => Busy::Full,
            _ => Busy::Visits,
        };
        return Ok(busy.response(seconds));
    }
    let (visit, token) = demo.visits.begin(cookie)?;
    if let Some(before) = demo.visit(headers) {
        demo.visits.end(&before.id);
    }
    let user_id = visit.id.clone();
    let issued = IssuedToken {
        item: Item {
            id: visit.id,
            version: 1.try_into()?,
            value: PrincipalToken {
                user_id,
                name: "Demo visit".into(),
                created_us: visit.created_us.try_into()?,
                expires_us: Some(visit.expires_us.try_into()?),
                grants: None,
                parent_id: None,
            },
        },
        token: (!cookie).then(|| token.clone()),
    };
    crate::http::issued(
        issued,
        cookie.then_some((&token, sw_control::visits::VISIT_US / 1_000_000)),
    )
}

#[cfg(test)]
impl Demo {
    pub(crate) fn count_visits(&self) -> usize {
        self.visits.count()
    }
}

#[cfg(test)]
impl Shared {
    /// A new visit's token, uncounted.
    pub(crate) fn demo_token(&self) -> String {
        let (_, token) = self.demo.get().unwrap().visits.begin(false).unwrap();
        token.expose().to_owned()
    }
}

/// Says to a client without a sign-in that this is a demo, which a browser learns from its first question.
pub(crate) fn hint(demo: bool, error: Error) -> Response {
    if demo && matches!(error, Error::Rule("unauthenticated")) {
        let body = ApiError {
            code: "unauthenticated".into(),
            message: "unauthenticated".into(),
            field: None,
            current_version: None,
            reason: Some("demo".into()),
        };
        return refusal(error, Some(body));
    }
    crate::http::error(error)
}

const _: () = {
    // One person fits, and a demo that isn't full has room for the first screen of one more.
    assert!(limits::LIVE.visit > limits::FIRST_SCREEN);
    assert!(limits::LIVE.all > limits::LIVE.address);
};

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Arc<Demo> {
        Demo::new(Visits::default())
    }

    fn visitor(demo: &Demo, address: &str) -> Visitor {
        let (visit, _) = demo.visits.begin(false).unwrap();
        let address = address.to_owned();
        Visitor { visit, address }
    }

    fn watching(demo: &Arc<Demo>, visitor: &Visitor) -> Watching {
        Watching::none(demo, visitor.clone())
    }

    #[test]
    fn streams_are_limited_for_a_visit_an_address_and_everybody_and_come_back() {
        let demo = demo();
        let one = visitor(&demo, "a");
        let mut first = watching(&demo, &one);
        first.reserve(limits::LIVE.visit, 0).unwrap();
        // Another socket of the same visit gets nothing more, and the first keeps what it has when it asks for too much.
        assert!(watching(&demo, &one).reserve(1, 0).is_err());
        assert!(first.reserve(limits::LIVE.visit + 1, 0).is_err());
        // Recorded ones are counted for themselves, and a change of one kind may take place of its own.
        first
            .reserve(limits::LIVE.visit, limits::RECORDED.visit)
            .unwrap();
        first.settle(1, 0);
        watching(&demo, &one)
            .reserve(limits::LIVE.visit - 1, 0)
            .unwrap();

        // Everybody behind one address, and then everybody.
        let mut open = vec![];
        let mut fill = |address: &str, streams: usize| {
            for _ in 0..streams / 6 {
                let mut next = watching(&demo, &visitor(&demo, address));
                next.reserve(6, 0).unwrap();
                open.push(next);
            }
        };
        fill("b", limits::LIVE.address);
        assert!(watching(&demo, &visitor(&demo, "b")).reserve(1, 0).is_err());
        drop(first);
        fill("c", limits::LIVE.address);
        assert!(!demo.is_full());
        fill("d", limits::LIVE.all - 2 * limits::LIVE.address);
        assert!(demo.is_full());
        assert!(watching(&demo, &visitor(&demo, "e")).reserve(1, 0).is_err());
        // All gone: nothing is remembered of anybody.
        drop(open);
        assert!(!demo.is_full());
        assert!(demo.open.lock().unwrap().iter().all(HashMap::is_empty));
    }

    #[test]
    fn what_a_socket_asked_for_in_vain_changes_nothing() {
        let demo = demo();
        let one = visitor(&demo, "a");
        let mut socket = watching(&demo, &one);
        socket.reserve(limits::LIVE.visit, 0).unwrap();
        // It asks for a single stream instead. Until that is there, the others still are.
        socket.reserve(1, 0).unwrap();
        assert!(watching(&demo, &one).reserve(1, 0).is_err());
        socket.settle(limits::LIVE.visit, 0);
        assert!(watching(&demo, &one).reserve(1, 0).is_err());
        // One that closed by itself leaves its place to another.
        socket.settle(limits::LIVE.visit - 1, 0);
        watching(&demo, &one).reserve(1, 0).unwrap();
    }

    #[test]
    fn sockets_are_limited_with_nothing_on_them() {
        for (socket, limit) in [
            (Socket::Live, limits::LIVE_SOCKETS),
            (Socket::Recorded, limits::RECORDED_SOCKETS),
            (Socket::Events, limits::EVENT_SOCKETS),
        ] {
            let demo = demo();
            let mut held = vec![];
            let mut fill = |address: &str, own: Option<&Visitor>| {
                let mut count = 0;
                loop {
                    let mut next =
                        watching(&demo, &own.cloned().unwrap_or(visitor(&demo, address)));
                    let mut open = [0; OPEN.len()];
                    open[socket as usize] = 1;
                    if next.change(open, true).is_err() {
                        return count;
                    }
                    held.push(next);
                    count += 1;
                }
            };
            let one = visitor(&demo, "a");
            assert_eq!(fill("a", Some(&one)), limit.visit);
            assert_eq!(fill("a", None), limit.address - limit.visit);
            let others = ["b", "c", "d"].map(|address| fill(address, None));
            assert_eq!(
                limit.address + others.iter().sum::<usize>(),
                limit.all.min(4 * limit.address)
            );
            drop(held);
            assert!(demo.open.lock().unwrap().iter().all(HashMap::is_empty));
        }
    }

    #[test]
    fn work_is_counted_by_the_minute() {
        let demo = demo();
        let (one, two) = (visitor(&demo, "a").whom(), visitor(&demo, "b").whom());
        let start = Instant::now();
        for _ in 0..limits::ENHANCE.visit {
            demo.count(Work::Enhance, &one, start).unwrap();
        }
        let later = start + Duration::from_secs(20);
        let (who, seconds) = demo.count(Work::Enhance, &one, later).unwrap_err();
        assert!(matches!(who, Who::Visit(_)));
        assert_eq!(seconds, 41);
        // It is nobody else's and nothing else's limit.
        demo.count(Work::Enhance, &two, later).unwrap();
        demo.count(Work::Search, &one, later).unwrap();
        demo.count(Work::Enhance, &one, start + limits::EVERY)
            .unwrap();
        assert_eq!(demo.counts.lock().unwrap()[&Work::Enhance].used.len(), 3);
    }

    #[test]
    fn what_costs_much_is_told_from_the_rest() {
        let of = |path: &str, query: &str| Work::of(path, query);
        assert!(of("/v0/cameras/x/enhanced", "at_us=1") == Some(Work::Enhance));
        assert!(of("/v0/cameras/x/export", "") == Some(Work::Export));
        assert!(of("/v0/incidents/search", "q=van") == Some(Work::Search));
        assert!(of("/v0/movement", "") == Some(Work::Search));
        assert!(of("/v0/incidents", "cameras=x&area=0,0") == Some(Work::Search));
        assert!(of("/v0/activity", "cameras=x&%61rea=0,0") == Some(Work::Search));
        assert!(of("/v0/incidents", "limit=50&subarea=1").is_none());
    }

    #[test]
    fn an_ipv6_home_is_one_address() {
        let of = |ip: &str| address(&Peer::Tls(ip.parse().unwrap()));
        assert_eq!(of("2001:db8:1:2::7"), of("2001:db8:1:2:ffff::1"));
        assert_ne!(of("2001:db8:1:2::7"), of("2001:db8:1:3::7"));
        assert_eq!(of("::ffff:192.0.2.7"), "192.0.2.7");
    }
}
