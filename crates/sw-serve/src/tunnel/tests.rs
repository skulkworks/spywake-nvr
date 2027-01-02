//! A whole server with the switch on: its listener, a stand-in for the names service, a relay on this computer, and
//! devices that come through it.
use super::*;
use crate::Server;
use axum::{
    Json, Router,
    body::Bytes,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::VecDeque, os::unix::fs::PermissionsExt};
use sw_control::Credential;
use sw_tunnel::{Setup, testing::TestRelay};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

const SOON: Duration = Duration::from_secs(8);
pub(crate) const ID: &str = "abcdefgh23";
const PEER: &str = "/v0/remote-access/peer";
const KEYS: &str = "/v0/connection/peer";

/// What the names service was asked, and how it answers.
#[derive(Default)]
pub(crate) struct Names {
    pub(crate) asked: Vec<(String, Value)>,
    /// Seconds until the next passes run out and until they are to be renewed; then 14 and 7 days.
    lives: VecDeque<(i64, i64)>,
    relays: Value,
    pub(crate) down: bool,
    /// Whether alerts and passes need Spywake+, once there is such a thing, and what is said about a key.
    pub(crate) plus: Option<bool>,
    pub(crate) key: Option<(u16, Value)>,
    /// Whether there are emails when a server is down, and the addresses this one has them sent to.
    pub(crate) mails: bool,
    pub(crate) watched: Option<Vec<Value>>,
    /// The passes were stopped, by a copy of this server that has taken over: 409 until the owner turns it on again.
    stopped: bool,
    /// How long each answer takes.
    pub(crate) slow: Duration,
    /// How often a server looked whether there is a relay, and whether the answer is no.
    looked: usize,
    none_yet: bool,
    /// Clips sent with a link.
    pub(crate) clips: crate::clip_links::tests::Clips,
}

pub(crate) type Service = Arc<Mutex<Names>>;

async fn answer(names: Service, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if parts.uri.path().starts_with("/up/") {
        let piece = axum::body::to_bytes(body, 32 << 20).await.unwrap();
        let mut names = names.lock().unwrap();
        return match names.down {
            true => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            false => names.clips.piece(&parts, &piece),
        };
    }
    let bytes: Bytes = axum::body::to_bytes(body, 4096).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let slow = names.lock().unwrap().slow;
    tokio::time::sleep(slow).await;
    let mut names = names.lock().unwrap();
    let path = parts.uri.path();
    if path == "/v1/relays" {
        assert!(!parts.headers.contains_key("x-sw-signature"));
        names.looked += 1;
        return match names.none_yet {
            _ if names.down => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            true => StatusCode::NOT_FOUND.into_response(),
            false => Json(json!({ "relays": names.relays })).into_response(),
        };
    }
    if path == "/v1/plus" {
        assert!(!parts.headers.contains_key("x-sw-signature"));
        return match names.plus {
            _ if names.down => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
            Some(required) => Json(json!({ "required": required })).into_response(),
        };
    }
    if path == "/v1/watch" {
        assert!(!parts.headers.contains_key("x-sw-signature"));
        return match names.mails {
            _ if names.down => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            true => Json(json!({})).into_response(),
            false => StatusCode::NOT_FOUND.into_response(),
        };
    }
    names
        .asked
        .push((format!("{} {path}", parts.method), body.clone()));
    if names.down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if path == "/v1/register" {
        return Json(json!({ "id": ID })).into_response();
    }
    let covered = matches!(&names.key, Some((200, answer)) if answer["works_until"] != 0);
    if path == format!("/v1/names/{ID}/plus") {
        if parts.method == Method::DELETE {
            names.key = None;
            return StatusCode::NO_CONTENT.into_response();
        }
        let (status, answer) = names.key.clone().unwrap_or((422, Value::Null));
        return (StatusCode::from_u16(status).unwrap(), Json(answer)).into_response();
    }
    if path == format!("/v1/names/{ID}/watch") || path == format!("/v1/names/{ID}/alive") {
        return watch(&mut names, covered, &parts.method, path, &body);
    }
    if let Some(rest) = path.strip_prefix(&format!("/v1/names/{ID}/clips")) {
        return names.clips.answer(covered, &parts.method, rest, &body);
    }
    assert_eq!(path, format!("/v1/names/{ID}/relay-passes"));
    if parts.method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if names.plus == Some(true) && !covered {
        return StatusCode::PAYMENT_REQUIRED.into_response();
    }
    names.stopped &= body["start"] != true;
    if names.stopped {
        return StatusCode::CONFLICT.into_response();
    }
    let (expires, renew) = names.lives.pop_front().unwrap_or((14 * DAY, 7 * DAY));
    let turn = names.asked.len();
    let pass = |key: &Value| {
        (
            key.as_str().unwrap().to_owned(),
            json!(format!("pass {turn}")),
        )
    };
    let devices: serde_json::Map<_, _> = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(pass)
        .collect();
    Json(json!({
        "server": format!("server pass {turn}"), "devices": devices, "relays": names.relays,
        "expires_at": now() + expires, "renew_at": now() + renew,
    }))
    .into_response()
}

fn watch(names: &mut Names, covered: bool, method: &Method, path: &str, body: &Value) -> Response {
    if *method == Method::DELETE {
        names.watched = None;
        return StatusCode::NO_CONTENT.into_response();
    }
    if !names.mails {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !covered {
        return StatusCode::PAYMENT_REQUIRED.into_response();
    }
    if *method == Method::PUT {
        let waiting = |address| json!({ "address": address, "confirmed": false, "waiting": true });
        names.watched = Some(
            body["addresses"]
                .as_array()
                .unwrap()
                .iter()
                .map(waiting)
                .collect(),
        );
    }
    match &names.watched {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(_) if path.ends_with("/alive") => StatusCode::NO_CONTENT.into_response(),
        Some(addresses) => Json(json!({ "addresses": addresses })).into_response(),
    }
}

pub(crate) struct Home {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) server: Arc<Server>,
    pub(crate) job: tokio::task::JoinHandle<()>,
    pub(crate) names: Service,
    relay: TestRelay,
    /// The owner's own app, which is at home.
    pub(crate) owner: String,
}

impl Drop for Home {
    fn drop(&mut self) {
        self.job.abort();
    }
}

pub(crate) async fn start(dir: &std::path::Path) -> (Arc<Server>, tokio::task::JoinHandle<()>) {
    let socket = dir.join("spywake.sock");
    let listen = "127.0.0.1:0".parse().unwrap();
    let server = Arc::new(Server::bind(dir, &socket, listen, None).await.unwrap());
    let job = tokio::spawn(server.clone().run(Router::new()));
    (server, job)
}

impl Home {
    pub(crate) async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let relay = TestRelay::start().await;
        let names = Service::default();
        names.lock().unwrap().relays =
            json!([{ "url": relay.relay.url, "discovery_port": relay.relay.discovery_port }]);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let service = format!("http://{}/", listener.local_addr().unwrap());
        let shared = names.clone();
        let app = Router::new().fallback(move |request| answer(shared.clone(), request));
        tokio::spawn(async move { axum::serve(listener, app).await });
        std::fs::write(
            dir.path().join("fixture-relay-root.der"),
            relay.certificate(),
        )
        .unwrap();
        private_save(
            &dir.path().join("remote-access.json"),
            &json!({ "name_service_url": service }),
        )
        .unwrap();
        let (server, job) = start(dir.path()).await;
        let mut home = Self {
            dir,
            server,
            job,
            names,
            relay,
            owner: String::new(),
        };
        home.owner = home.pair("Owner", None).await.0;
        home
    }

    /// Another app of the owner, or of the person given: its bearer and its device ID.
    pub(crate) async fn pair(&self, name: &str, user: Option<Id>) -> (String, Id) {
        let name = name.to_owned();
        let first = self.owner.is_empty();
        let issue = move |c: &mut sw_control::Control| {
            let user = match user {
                _ if first => None,
                None => Some(c.read(Credential::Owner, "unix", |a| {
                    let people = a.list(sw_control::Collection::Users, 10, None)?;
                    Ok(serde_json::from_value(people.items[0]["id"].clone())?)
                })?),
                user => user,
            };
            let key = |n: u8| -> Id {
                format!("11111111-0000-4000-8000-0000000000{n:02x}")
                    .try_into()
                    .unwrap()
            };
            let id = key(name.bytes().fold(name.len() as u8, u8::wrapping_add));
            let receipt = |target| sw_control::Receipt {
                key: &id,
                method: "POST",
                target,
                content_type: "application/json",
                body: name.as_bytes(),
            };
            let (code, _) = c.authorized(Credential::Owner, "unix", |a| match &user {
                None => a.bootstrap(),
                Some(user) => a.pair(user, receipt("/v0/pairings")),
            })?;
            let redeem = sw_api::Redeem {
                code,
                name: name.clone(),
                delivery: sw_api::Delivery::Bearer,
            };
            let issued = c.redeem(redeem, receipt("/v0/pairings/redeem"), "192.0.2.1")?;
            Ok((
                issued.response.token.unwrap().expose().to_owned(),
                issued.response.item.id,
            ))
        };
        self.server.shared().database(issue).await.unwrap()
    }

    /// A request from an app at home.
    pub(crate) async fn at_home(
        &self,
        method: &str,
        path: &str,
        token: &str,
        extra: &str,
        body: Value,
    ) -> Reply {
        let address = self.server.shared().listen;
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        ask(self.tls(stream).await, method, path, token, extra, body).await
    }

    async fn tls<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        &self,
        stream: T,
    ) -> TlsStream<T> {
        let spki = self.server.shared().identity.read().unwrap().spki.clone();
        TlsConnector::from(Arc::new(probe::client(spki).unwrap()))
            .connect("localhost".try_into().unwrap(), stream)
            .await
            .unwrap()
    }

    pub(crate) async fn switch(&self, on: bool) -> Value {
        let version = self.status().await["version"].to_string();
        let extra = format!("If-Match: \"{version}\"\r\n");
        let reply = self
            .at_home("PUT", PEER, &self.owner, &extra, json!({ "enabled": on }))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.body
    }

    pub(crate) async fn status(&self) -> Value {
        self.at_home("GET", PEER, &self.owner, "", Value::Null)
            .await
            .body
    }

    pub(crate) async fn until(&self, state: &str) {
        let wait = async {
            while self.status().await["state"] != state {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        if timeout(SOON, wait).await.is_err() {
            panic!("not {state}: {}", self.status().await);
        }
    }

    /// An app that sends its key from home and then leaves.
    async fn phone(&self, token: &str) -> Phone {
        let secret = sw_tunnel::generate();
        let key = text(&sw_tunnel::public(&secret));
        let sent = self
            .at_home("PUT", KEYS, token, "", json!({ "app": key }))
            .await;
        assert_eq!(sent.status, 200, "{}", sent.body);
        assert_eq!(sent.body["app"]["key"], key);
        let pass = sent.body["app"]["pass"]
            .as_str()
            .expect("a pass")
            .to_owned();
        Phone {
            end: self.end(&secret, &pass, true).await,
            server: read_key(sent.body["server_key"].as_str().unwrap()).unwrap(),
        }
    }

    async fn end(&self, secret: &[u8; 32], pass: &str, relay_only: bool) -> sw_tunnel::Tunnel {
        let setup = Setup {
            secret,
            relays: std::slice::from_ref(&self.relay.relay),
            pass,
            trust: self.relay.trust(),
            relay_only,
        };
        sw_tunnel::Tunnel::open(setup).await.unwrap()
    }

    pub(crate) fn asked(&self) -> Vec<(String, Value)> {
        self.names.lock().unwrap().asked.clone()
    }

    fn tunnel(&self) -> Arc<Tunnel> {
        self.server.shared().tunnel.clone()
    }
}

struct Phone {
    end: sw_tunnel::Tunnel,
    server: Key,
}

impl Phone {
    async fn connect(&self) -> Link {
        timeout(SOON, self.end.connect(&self.server))
            .await
            .expect("an answer")
            .expect("a connection")
    }
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: Value,
    /// All of it as it came, and where the body begins.
    pub(crate) raw: Vec<u8>,
    pub(crate) head: usize,
}

impl Reply {
    pub(crate) fn header(&self, name: &str) -> Option<String> {
        let head = String::from_utf8_lossy(&self.raw[..self.head]);
        let mut fields = head.lines().filter_map(|line| line.split_once(": "));
        let found = fields.find(|(field, _)| field.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.to_owned())
    }
}

async fn ask<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut tls: T,
    method: &str,
    path: &str,
    token: &str,
    extra: &str,
    body: Value,
) -> Reply {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let bearer = match token {
        "" => String::new(),
        token => format!("Authorization: Bearer {token}\r\n"),
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{bearer}\
         Content-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n{body}",
        body.len()
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    let _ = tls.read_to_end(&mut reply).await;
    let head = reply.windows(4).position(|w| w == b"\r\n\r\n");
    let head = head.map_or(reply.len(), |at| at + 4);
    let status = std::str::from_utf8(reply.get(9..12).unwrap_or_default());
    Reply {
        status: status.ok().and_then(|s| s.parse().ok()).unwrap_or(0),
        body: serde_json::from_slice(&reply[head..]).unwrap_or(Value::Null),
        raw: reply,
        head,
    }
}

/// The switch is offered once the names service lists a relay. It is asked when an administrator looks, once an hour.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_offered_once_there_is_a_relay() {
    let home = Home::new().await;
    let forget = || home.tunnel().state().offered.1 = None;
    let looked = || home.names.lock().unwrap().looked;
    home.names.lock().unwrap().none_yet = true;
    assert_eq!(looked(), 0);
    assert_eq!(home.status().await["offered"], false);
    assert_eq!(home.status().await["offered"], false);
    assert_eq!(looked(), 1);

    home.names.lock().unwrap().none_yet = false;
    forget();
    assert_eq!(home.status().await["offered"], true);
    // Without an answer the last one stands.
    home.names.lock().unwrap().down = true;
    forget();
    assert_eq!(home.status().await["offered"], true);
    assert!(home.asked().is_empty());
}

/// Off is how a server starts, and it is silent. On and off again leaves nothing behind but the notice to stop.
#[tokio::test(flavor = "multi_thread")]
async fn off_means_off() {
    let home = Home::new().await;
    assert_eq!(home.status().await["state"], "off");
    let connection = home
        .at_home("GET", "/v0/connection", &home.owner, "", Value::Null)
        .await;
    assert!(connection.body.get("peer").is_none());
    let key = json!({ "app": text(&sw_tunnel::public(&sw_tunnel::generate())) });
    let sent = home.at_home("PUT", KEYS, &home.owner, "", key).await;
    assert_eq!((sent.status, &sent.body["code"]), (409, &json!("peer_off")));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(home.asked().is_empty());
    assert!(!*home.tunnel().open.borrow());

    home.switch(true).await;
    home.until("ready").await;
    // Registered without a name, a recovery code or an address.
    let asked = home.asked();
    assert_eq!(asked[0].0, "POST /v1/register");
    assert_eq!(asked[0].1.as_object().unwrap().len(), 1);
    assert_eq!(
        (&asked[1].1["start"], &asked[1].1["devices"]),
        (&json!(true), &json!([]))
    );
    let name = home
        .at_home("GET", "/v0/remote-access", &home.owner, "", Value::Null)
        .await
        .body;
    assert_eq!(
        (&name["enabled"], &name["url"]),
        (&json!(false), &Value::Null)
    );

    let phone = home.phone(&home.owner).await;
    let link = phone.connect().await;
    assert_eq!(home.switch(false).await["state"], "off");
    let closed = timeout(SOON, link.closed()).await.unwrap();
    assert_eq!(closed, Some(Closed::Off as u64));
    // Nobody is there any more, so nothing answers.
    let again = timeout(Duration::from_secs(2), phone.end.connect(&phone.server)).await;
    assert!(!matches!(again, Ok(Ok(_))));
    assert!(!*home.tunnel().open.borrow());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let asked = home.asked();
    assert_eq!(
        asked.last().unwrap().0,
        format!("DELETE /v1/names/{ID}/relay-passes")
    );
    let stops = asked.iter().filter(|(what, _)| what.starts_with("DELETE"));
    assert_eq!(stops.count(), 1);

    // And after a restart.
    home.job.abort();
    let before = home.asked().len();
    let (again, job) = start(home.dir.path()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!again.shared().tunnel.enabled());
    assert!(!*again.shared().tunnel.open.borrow());
    assert_eq!(home.asked().len(), before);
    job.abort();
}

/// Only a known device gets as far as the server's web code, and only as long as it is one.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_refused_and_a_removed_device_is_cut_off() {
    let home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let (token, device) = home.pair("Kitchen", None).await;
    let phone = home.phone(&token).await;
    let devices = home.status().await["devices"].clone();
    let set_up = |name| {
        let mut all = devices.as_array().unwrap().iter();
        all.find(|d| d["name"] == name).unwrap()["set_up"].clone()
    };
    assert_eq!(
        (set_up("Kitchen"), set_up("Owner")),
        (json!(true), json!(false))
    );

    let link = phone.connect().await;
    let stream = home.tls(link.open().await.unwrap()).await;
    let session = ask(stream, "GET", "/v0/session", &token, "", Value::Null).await;
    assert_eq!(
        (session.status, &session.body["principal_id"]),
        (200, &json!(device))
    );
    // The key alone opens nothing.
    let stream = home.tls(link.open().await.unwrap()).await;
    assert_eq!(
        ask(stream, "GET", "/v0/session", "", "", Value::Null)
            .await
            .status,
        401
    );

    let stranger = home.end(&sw_tunnel::generate(), "", true).await;
    let refused = timeout(SOON, stranger.connect(&phone.server))
        .await
        .unwrap();
    assert!(refused.is_err());

    // An upgraded connection that is still open is cut with the rest.
    let mut open = home.tls(link.open().await.unwrap()).await;
    let path = format!("/v0/devices/{}", device.as_str());
    let removed = home
        .at_home("DELETE", &path, &home.owner, "", Value::Null)
        .await;
    assert_eq!(removed.status, 200);
    let closed = timeout(Duration::from_secs(1), link.closed()).await;
    assert_eq!(closed.expect("cut at once"), Some(Closed::Unknown as u64));
    assert!(matches!(open.read(&mut [0; 8]).await, Err(_) | Ok(0)));
    let again = timeout(SOON, phone.end.connect(&phone.server))
        .await
        .unwrap();
    assert!(again.is_err());
}

/// Through the tunnel is away from home, whatever address the listener would see.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_through_the_tunnel_needs_the_emailed_code() {
    let home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let mails = Arc::new(Mutex::new(Vec::new()));
    let post = mails.clone();
    home.server.set_account_sign_in(
        Arc::new(move |_, email| {
            post.lock().unwrap().push(email);
            Box::pin(async { Ok(()) })
        }),
        |_| true,
    );
    let (password, email) = ("correct horse battery staple", "owner@example.com");
    let people = home
        .at_home("GET", "/v0/users", &home.owner, "", Value::Null)
        .await;
    let user = people.body["items"][0]["id"].as_str().unwrap().to_owned();
    let channel = "33333333-0000-4000-8000-000000000001";
    for (path, extra, body) in [
        (
            format!("/v0/users/{user}"),
            "If-Match: \"1\"\r\n",
            json!({ "name": "Owner", "role": "admin", "grants": [], "email": email }),
        ),
        (
            format!("/v0/notification-channels/{channel}"),
            "If-None-Match: *\r\n",
            json!({ "name": "Mail", "type": "email", "settings": { "email": {
                "method": "resend", "from": "a@example.com", "to": "b@example.com", "api_key": "x",
            } } }),
        ),
        (
            "/v0/server-settings/account-email".to_owned(),
            "",
            json!({ "channel_id": channel }),
        ),
        (
            format!("/v0/users/{user}/password"),
            "",
            json!({ "password": password }),
        ),
    ] {
        let set = home.at_home("PUT", &path, &home.owner, extra, body).await;
        assert!(set.status < 300, "{path}: {}", set.body);
    }
    let phone = home.phone(&home.owner).await;
    let link = phone.connect().await;
    let request =
        json!({ "email": email, "password": password, "name": "Phone", "delivery": "bearer" });
    let stream = home.tls(link.open().await.unwrap()).await;
    let answer = ask(stream, "POST", "/v0/sign-in", "", "", request).await;
    assert_eq!(answer.status, 202, "{}", answer.body);
    let sent = mails.lock().unwrap().pop();
    let Some(sw_notify::AccountEmail::SignInCode { code, .. }) = sent else {
        panic!("not a sign-in code");
    };
    let verify = json!({ "challenge": answer.body["challenge"], "code": code });
    let stream = home.tls(link.open().await.unwrap()).await;
    let signed_in = ask(stream, "POST", "/v0/sign-in/verify", "", "", verify).await;
    assert_eq!(signed_in.status, 201, "{}", signed_in.body);
}

/// Everything through the tunnel would share one address, so refusals, streams and connections count per device.
#[tokio::test(flavor = "multi_thread")]
async fn limits_count_for_each_device() {
    let home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let first = home.phone(&home.owner).await;
    let (token, _) = home.pair("Tablet", None).await;
    let second = home.phone(&token).await;
    let link = first.connect().await;
    let mut last = 0;
    for _ in 0..11 {
        let stream = home.tls(link.open().await.unwrap()).await;
        last = ask(stream, "GET", "/v0/session", "wrong.token", "", Value::Null)
            .await
            .status;
    }
    assert_eq!(last, 429);
    let other = second.connect().await;
    let stream = home.tls(other.open().await.unwrap()).await;
    assert_eq!(
        ask(stream, "GET", "/v0/session", &token, "", Value::Null)
            .await
            .status,
        200
    );

    // Sixty-four streams on two connections, and one more.
    let more = first.connect().await;
    let mut open = Vec::new();
    for i in 0..64 {
        let link = if i % 2 == 0 { &link } else { &more };
        open.push(home.tls(link.open().await.unwrap()).await);
    }
    let mut stream = link.open().await.unwrap();
    stream.write_all(b"\x16\x03\x01").await.unwrap();
    let dropped = timeout(SOON, stream.read(&mut [0; 8])).await;
    assert!(matches!(dropped, Ok(Err(_) | Ok(0))), "{dropped:?}");
    let stream = home.tls(other.open().await.unwrap()).await;
    assert_eq!(
        ask(stream, "GET", "/v0/session", &token, "", Value::Null)
            .await
            .status,
        200
    );

    // The fifth connection of one device closes its first.
    let _rest = (
        first.connect().await,
        first.connect().await,
        first.connect().await,
    );
    let closed = timeout(SOON, link.closed()).await.unwrap();
    assert_eq!(closed, Some(Closed::TooMany as u64));
}

/// A media socket's texts, as the server sends them.
struct Socket(TlsStream<sw_tunnel::Stream>);

impl Socket {
    async fn open(home: &Home, link: &Link, lanes: Value) -> Self {
        let set = json!({ "request": 1, "lanes": lanes }).to_string();
        let initial: String = url::form_urlencoded::byte_serialize(set.as_bytes()).collect();
        let mut tls = home.tls(link.open().await.unwrap()).await;
        let request = format!(
            "GET /v0/media?instance=11111111-0000-4000-8000-000000000099&purpose=live&initial={initial} HTTP/1.1\r\n\
             Host: localhost\r\nAuthorization: Bearer {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Protocol: sw.media.v0\r\n\r\n",
            home.owner
        );
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(tls.read_u8().await.unwrap());
        }
        assert!(
            head.starts_with(b"HTTP/1.1 101"),
            "{}",
            String::from_utf8_lossy(&head)
        );
        Self(tls)
    }

    /// The next text, or `None` when nothing comes for a while.
    async fn next(&mut self) -> Option<Value> {
        let read = async {
            let kind = self.0.read_u8().await.unwrap();
            let length = match self.0.read_u8().await.unwrap() {
                126 => usize::from(self.0.read_u16().await.unwrap()),
                n => usize::from(n),
            };
            let mut text = vec![0; length];
            self.0.read_exact(&mut text).await.unwrap();
            assert_eq!(kind, 0x81);
            serde_json::from_slice(&text).unwrap()
        };
        timeout(Duration::from_millis(1500), read).await.ok()
    }

    async fn subscribe(&mut self, request: u8, lanes: Value) {
        let text = json!({ "type": "subscribe", "request": request, "lanes": lanes }).to_string();
        let mut frame = vec![0x81, 0x80 | 126];
        frame.extend((text.len() as u16).to_be_bytes());
        frame.extend([0; 4]); // the mask
        frame.extend(text.as_bytes());
        self.0.write_all(&frame).await.unwrap();
    }
}

/// On the relay a main stream closes at once unless its viewer asked for it, one camera at a time. On a direct path
/// nothing changes.
#[tokio::test(flavor = "multi_thread")]
async fn the_main_stream_waits_to_be_asked_for_on_a_relay() {
    let home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let camera = |n: u8| format!("22222222-0000-4000-8000-00000000000{n}");
    for n in 1..=2 {
        let id: Id = camera(n).try_into().unwrap();
        let add = move |c: &mut sw_control::Control| {
            let put = json!({
                "name": "Gate", "enabled": true, "settings": { "main": [], "sub": [] },
                "endpoints": { "main": "rtsp://127.0.0.1:554/main", "sub": "rtsp://127.0.0.1:554/sub" },
            });
            c.authorized(Credential::Owner, "unix", |a| {
                a.put_resource(
                    sw_control::ResourceKind::Camera,
                    &id,
                    Condition::Create,
                    put,
                )?;
                Ok(())
            })
        };
        home.server.shared().database(add).await.unwrap();
    }
    let lane = |lane: u8, n: u8, stream: &str, full: bool| {
        let mut lane = json!({
            "lane": lane, "camera_id": camera(n), "stream": stream, "source": { "kind": "live" },
            "codecs": ["avc"], "tracks": false,
        });
        if full {
            lane["full_quality"] = json!(true);
        }
        lane
    };
    let accepted = |request: u8| Some(json!({ "type": "accepted", "request": request }));
    let relayed = |lane: u8| Some(json!({ "type": "closed", "lane": lane, "reason": "relayed" }));

    let phone = home.phone(&home.owner).await;
    let link = phone.connect().await;
    let lanes = json!([lane(1, 1, "main", false), lane(2, 1, "sub", false)]);
    let mut socket = Socket::open(&home, &link, lanes).await;
    assert_eq!(socket.next().await, accepted(1));
    assert_eq!(socket.next().await, relayed(1));
    assert_eq!(socket.next().await, None);
    // Asked for: it stays, and a second camera's doesn't.
    let lanes = json!([lane(3, 1, "main", true), lane(4, 2, "sub", false)]);
    socket.subscribe(2, lanes).await;
    assert_eq!(socket.next().await, accepted(2));
    assert_eq!(socket.next().await, None);
    let lanes = json!([lane(3, 1, "main", true), lane(1, 2, "main", true)]);
    socket.subscribe(3, lanes).await;
    assert_eq!(socket.next().await, accepted(3));
    assert_eq!(socket.next().await, relayed(1));
    assert_eq!(socket.next().await, None);

    // Straight to the server.
    let secret = sw_tunnel::generate();
    let key = json!({ "app": text(&sw_tunnel::public(&secret)) });
    let sent = home.at_home("PUT", KEYS, &home.owner, "", key).await;
    assert_eq!(sent.status, 200);
    let direct = Phone {
        end: home.end(&secret, "", false).await,
        server: phone.server,
    };
    let link = direct.connect().await;
    // The server's own view of the path, which is the one that counts.
    let arrived = || {
        let tunnel = home.tunnel();
        let state = tunnel.state();
        let mine = |(l, _): &&(Link, Arc<()>)| *l.key() == sw_tunnel::public(&secret);
        state.links.iter().find(mine).map(|(l, _)| l.relayed())
    };
    let mut path = loop {
        match arrived() {
            Some(path) => break path,
            None => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    timeout(SOON, path.wait_for(|relayed| !*relayed))
        .await
        .unwrap()
        .unwrap();
    let mut socket = Socket::open(&home, &link, json!([lane(1, 1, "main", false)])).await;
    assert_eq!(socket.next().await, accepted(1));
    assert_eq!(socket.next().await, None);
}

/// iroh goes on with the pass it was started with, so the endpoint is opened anew: when nobody is connected.
#[tokio::test(flavor = "multi_thread")]
async fn a_renewed_pass_is_put_to_use_when_nobody_is_connected() {
    let home = Home::new().await;
    // Good for five days and due for renewal at once.
    home.names.lock().unwrap().lives = [(5 * DAY, 7 * DAY), (5 * DAY, 0)].into();
    home.switch(true).await;
    home.until("ready").await;
    let server = {
        let tunnel = home.tunnel();
        let secret = tunnel.state().settings.secret().unwrap();
        sw_tunnel::public(&secret)
    };
    let phone = home.phone(&home.owner).await;
    let link = phone.connect().await;
    // The renewal comes, and the connection keeps the old endpoint.
    let held = || home.tunnel().state().settings.held.clone().unwrap().passes;
    let renewed = async {
        while held().expires_at - now() < 13 * DAY {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(SOON, renewed).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(home.relay.shown_by(&server).len(), 1);
    assert!(
        timeout(Duration::from_millis(200), link.closed())
            .await
            .is_err()
    );

    link.close(Closed::Restarting);
    let taken_up = async {
        while home.relay.shown_by(&server).last() != Some(&held().server) {
            home.tunnel().changed.send_replace(());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(SOON, taken_up).await.unwrap();
    home.until("ready").await;
    phone.connect().await;
}

/// A copy of this server serves the devices now. This one turns itself off, says why, and doesn't stop the other's passes.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_whose_place_was_taken_turns_itself_off() {
    let home = Home::new().await;
    home.names.lock().unwrap().lives = [(5 * DAY, 2)].into();
    home.switch(true).await;
    home.until("ready").await;
    home.names.lock().unwrap().stopped = true;
    home.until("off").await;
    let status = home.status().await;
    assert_eq!(status["enabled"], false);
    assert_eq!(status["problem"], "another_server");
    assert!(
        home.asked()
            .iter()
            .all(|(what, _)| !what.contains("DELETE"))
    );

    // The owner decides that it is this one after all.
    home.switch(true).await;
    home.until("ready").await;
    assert_eq!(home.status().await["problem"], Value::Null);
}

/// The relay turns a pass away that was fetched just now, as after a change of the signing key. One new pass is asked for,
/// and it is used at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_pass_is_replaced_at_once() {
    let home = Home::new().await;
    let passes = || {
        let asked = home.asked();
        asked.iter().filter(|(w, _)| w.contains("passes")).count()
    };
    home.relay.refuse("server pass 2");
    home.switch(true).await;
    home.until("ready").await;
    tokio::time::sleep(SPACING + Duration::from_secs(1)).await;
    assert_eq!(home.status().await["state"], "ready");
    assert_eq!(passes(), 2);
}

/// The name, and this server's number with it, went to another computer. No new number is asked for in its place until
/// the owner turns it on here.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_moved_away_turns_it_off() {
    let mut home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    home.server.stop_outside_access().await;
    home.job.abort();
    let path = home.dir.path().join("remote-access.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    (settings["id"], settings["moved"]) = (json!(ID), json!(true));
    private_save(&path, &settings).unwrap();
    let asked = home.asked().len();
    (home.server, home.job) = start(home.dir.path()).await;
    home.until("off").await;
    assert_eq!(home.status().await["problem"], "another_server");
    assert_eq!(home.asked().len(), asked);
}

/// Turned off or walked away from while it runs, the test ends: its key goes, and it meets the relay no more.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_ends_with_the_switch_and_with_its_request() {
    let home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let guests = || {
        let tunnel = home.tunnel();
        let state = tunnel.state();
        state.allowed.values().filter(|d| d.is_none()).count()
    };
    let test = || {
        let shared = home.server.shared().clone();
        tokio::spawn(async move { shared.tunnel.test(&shared).await })
    };

    // Its request goes away while it is under way.
    let running = test();
    let wait = async {
        while guests() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(SOON, wait).await.unwrap();
    running.abort();
    let _ = running.await;
    assert_eq!(guests(), 0);

    // Off while the names service is still thinking about the pass.
    home.names.lock().unwrap().slow = Duration::from_millis(500);
    let shown = home.relay.shown();
    let running = test();
    tokio::time::sleep(Duration::from_millis(200)).await;
    home.switch(false).await;
    let ended = timeout(SOON, running).await.unwrap().unwrap();
    assert!(matches!(
        ended,
        Err(sw_control::Error::Detail {
            code: "peer_off",
            ..
        })
    ));
    assert_eq!((guests(), home.relay.shown()), (0, shown));
}

/// The names service and the relay can both be gone: the server starts, serves the home network and says what's wrong.
#[tokio::test(flavor = "multi_thread")]
async fn with_everything_of_ours_down_the_home_network_goes_on() {
    let mut home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let test = home
        .at_home(
            "POST",
            "/v0/remote-access/peer/test",
            &home.owner,
            "",
            Value::Null,
        )
        .await;
    assert_eq!(test.body, json!({ "result": "ok" }));
    let phone = home.phone(&home.owner).await;

    // Passes in hand are enough to come back without the names service.
    home.names.lock().unwrap().down = true;
    let asked = home.asked().len();
    home.server.stop_outside_access().await;
    home.job.abort();
    (home.server, home.job) = start(home.dir.path()).await;
    home.until("ready").await;
    phone.connect().await;
    assert_eq!(home.asked().len(), asked);

    // And without the relay too, a start and a stop take no longer.
    let other = TestRelay::start().await;
    std::mem::replace(&mut home.relay, other).stop().await;
    home.until("unreachable").await;
    assert_eq!(home.status().await["problem"], "relay");
    let stopping = Instant::now();
    home.server.stop_outside_access().await;
    home.job.abort();
    assert!(
        stopping.elapsed() < Duration::from_millis(1500),
        "{:?}",
        stopping.elapsed()
    );
    let starting = Instant::now();
    (home.server, home.job) = start(home.dir.path()).await;
    assert_eq!(home.status().await["enabled"], true);
    assert!(
        starting.elapsed() < Duration::from_secs(1),
        "{:?}",
        starting.elapsed()
    );
}

/// "Reset watching from away": a new key, and every device has to come by a known way first.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_shuts_every_device_out_until_it_comes_home() {
    let home = Home::new().await;
    home.switch(true).await;
    home.until("ready").await;
    let phone = home.phone(&home.owner).await;
    let link = phone.connect().await;
    let version = home.status().await["version"].to_string();
    let extra = format!("If-Match: \"{version}\"\r\n");
    let path = "/v0/remote-access/peer/reset";
    let reset = home
        .at_home("POST", path, &home.owner, &extra, Value::Null)
        .await;
    assert_eq!(reset.status, 200, "{}", reset.body);
    assert_eq!(reset.body["devices"][0]["set_up"], false);
    assert_eq!(
        timeout(SOON, link.closed()).await.unwrap(),
        Some(Closed::Unknown as u64)
    );
    home.until("ready").await;
    let connection = home
        .at_home("GET", "/v0/connection", &home.owner, "", Value::Null)
        .await;
    let peer = &connection.body["peer"];
    assert_ne!(
        read_key(peer["server_key"].as_str().unwrap()),
        Some(phone.server)
    );
    assert_eq!(peer["app"], Value::Null);
    home.phone(&home.owner).await.connect().await;
}
