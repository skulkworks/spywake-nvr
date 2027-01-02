//! Browser sessions opened from an app, over HTTP.
use super::*;

const MINT: &str = "/v0/sign-in/browser-ticket";
const REDEEM: &str = "/v0/sign-in/local-ticket";
const EMAIL: &str = "owner@example.test";

impl Harness {
    async fn mint(&self) -> Reply {
        self.send(Method::POST, MINT, Some(&self.admin_token), &[], None)
            .await
    }

    async fn redeem(&self, ticket: &Value, cookie: Option<&str>) -> Reply {
        let origin = self.server.shared().origin.clone();
        let mut headers = vec![("origin", origin.as_str())];
        headers.extend(cookie.map(|cookie| ("cookie", cookie)));
        let body = json!({"ticket": ticket, "name": "Fixture browser"});
        self.send(Method::POST, REDEEM, None, &headers, Some(&body))
            .await
    }

    /// The cookie of a session opened from the admin device's app.
    async fn opened(&self) -> String {
        let ticket = self.mint().await.body["ticket"].clone();
        cookie_of(&self.redeem(&ticket, None).await)
    }

    /// The cookie of the owner's session, signed in with their own ticket.
    async fn full(&self) -> String {
        let state = self.server.shared();
        let (ticket, ..) = state.database(Control::mint_local_ticket).await.unwrap();
        cookie_of(&self.redeem(&json!(ticket), None).await)
    }

    async fn as_browser(
        &self,
        method: Method,
        path: &str,
        cookie: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Reply {
        let origin = self.server.shared().origin.clone();
        let mut all = vec![("origin", origin.as_str()), ("cookie", cookie)];
        all.extend(headers);
        self.send(method, path, None, &all, body).await
    }

    async fn owner_id(&self) -> String {
        let session = self
            .send(
                Method::GET,
                "/v0/session",
                Some(&self.admin_token),
                &[],
                None,
            )
            .await;
        session.body["user_id"].as_str().unwrap().to_owned()
    }

    /// Give the owner an email address and the server a way to send to it. Returns the channel's ID.
    async fn account_email(&self) -> String {
        let owner = self.owner_id().await;
        let channel = fresh_id();
        for (path, condition, body) in [
            (
                format!("/v0/users/{owner}"),
                ("if-match", "\"1\""),
                json!({"name":"Owner","role":"admin","grants":[],"email":EMAIL}),
            ),
            (
                format!("/v0/notification-channels/{channel}"),
                ("if-none-match", "*"),
                json!({"name":"Account sender","type":"email","settings":{"email":{
                    "method":"resend","from":"sender@example.test","to":"receiver@example.test","api_key":"fixture"
                }}}),
            ),
            (
                "/v0/server-settings/account-email".to_owned(),
                ("x-unused", ""),
                json!({"channel_id":channel}),
            ),
        ] {
            let reply = self.admin_put(&path, &[condition], &body).await;
            assert!(reply.status < 300, "{path}: {}", reply.body);
        }
        channel
    }
}

fn cookie_of(reply: &Reply) -> String {
    assert_eq!(reply.status, 201, "{}", reply.body);
    let header = reply.header("set-cookie").unwrap();
    header.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn an_app_gets_a_ticket_and_the_browser_a_twelve_hour_session() {
    let h = Harness::new().await;
    let info = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert!(
        info.body["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("sign_in.browser_ticket.v1"))
    );
    let minted = h.mint().await;
    assert_eq!(minted.status, 201, "{}", minted.body);
    assert_eq!(minted.header("cache-control"), Some("no-store"));
    assert!(minted.body["expires_us"].is_i64());
    let signed = h.redeem(&minted.body["ticket"], None).await;
    let cookie = signed.header("set-cookie").unwrap().to_owned();
    for part in [
        "Path=/",
        "Secure",
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=43200",
    ] {
        assert!(cookie.split("; ").any(|have| have == part), "{cookie}");
    }
    let item = &signed.body["item"]["value"];
    assert_eq!(
        item["expires_us"].as_i64().unwrap() - item["created_us"].as_i64().unwrap(),
        12 * 3600 * SEC
    );
    let devices = h
        .send(Method::GET, "/v0/devices", Some(&h.admin_token), &[], None)
        .await;
    let devices = devices.body["items"].as_array().unwrap().clone();
    let named = |name: &str| {
        let found = devices.iter().find(|item| item["value"]["name"] == name);
        found.unwrap().clone()
    };
    let phone = named("admin-device");
    assert_eq!(named("Fixture browser")["value"]["parent_id"], phone["id"]);
    assert!(phone["value"].get("parent_id").is_none());
}

#[tokio::test]
async fn each_other_caller_is_refused_a_ticket() {
    let h = Harness::new().await;
    let (_, key) = h.issue_viewer(vec![]).await;
    let full = h.full().await;
    let refused = h.as_browser(Method::POST, MINT, &full, &[], None).await;
    assert_eq!(
        (refused.status, &refused.body["code"]),
        (403, &json!("forbidden"))
    );
    let refused = h.send(Method::POST, MINT, Some(&key), &[], None).await;
    assert_eq!(refused.status, 403);
    let refused = h
        .send_peer(Peer::Owner, Method::POST, MINT, None, &[], None)
        .await;
    assert_eq!(refused.status, 403);
    assert_eq!(
        h.send(Method::POST, MINT, None, &[], None).await.status,
        401
    );
    let body = json!({"path": "/settings"});
    let refused = h
        .send(Method::POST, MINT, Some(&h.admin_token), &[], Some(&body))
        .await;
    assert_eq!(refused.status, 400);
}

#[tokio::test]
async fn a_ticket_from_the_named_address_works_only_there() {
    let h = Harness::new().await;
    let named = Peer::Named {
        ip: Ipv4Addr::LOCALHOST.into(),
        origin: "https://named.example.test".into(),
        spki: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
            .to_owned()
            .try_into()
            .unwrap(),
    };
    for (at_name, status) in [(false, 401), (true, 201)] {
        let minted = h
            .send_peer(
                named.clone(),
                Method::POST,
                MINT,
                Some(&h.admin_token),
                &[],
                None,
            )
            .await;
        let ticket = &minted.body["ticket"];
        let reply = if at_name {
            let body = json!({"ticket": ticket, "name": "Fixture browser"});
            h.send_peer(
                named.clone(),
                Method::POST,
                REDEEM,
                None,
                &[("origin", "https://named.example.test")],
                Some(("application/json", serde_json::to_vec(&body).unwrap())),
            )
            .await
        } else {
            h.redeem(ticket, None).await
        };
        assert_eq!(reply.status, status, "{}", reply.body);
    }
}

#[tokio::test]
async fn a_browser_signed_in_as_someone_else_is_told_so_and_keeps_its_cookie() {
    let h = Harness::new().await;
    let state = h.server.shared();
    let other = id(&fresh_id());
    let user = other.clone();
    let phone = state
        .database(move |c| {
            let receipt = id(&fresh_id());
            let (code, _) = c.authorized(Credential::Owner, "unix", |a| {
                a.put_user(
                    &user,
                    Condition::Create,
                    PutUser {
                        email: None,
                        name: "Second admin".into(),
                        role: ApiRole::Admin,
                        grants: vec![],
                        can_switch_mode: None,
                        may_send_links: None,
                    },
                )?;
                a.pair(
                    &user,
                    Receipt {
                        key: &receipt,
                        method: "POST",
                        target: "/v0/pairings",
                        content_type: "",
                        body: b"",
                    },
                )
            })?;
            let issued = c.redeem(
                Redeem {
                    code,
                    name: "second-phone".into(),
                    delivery: Delivery::Bearer,
                },
                Receipt {
                    key: &receipt,
                    method: "POST",
                    target: "/v0/pairings/redeem",
                    content_type: "",
                    body: b"",
                },
                "127.0.0.1",
            )?;
            Ok(issued.response.token.unwrap().expose().to_owned())
        })
        .await
        .unwrap();
    let full = h.full().await;
    let ticket = h
        .send(Method::POST, MINT, Some(&phone), &[], None)
        .await
        .body["ticket"]
        .clone();
    let refused = h.redeem(&ticket, Some(&full)).await;
    assert_eq!(refused.status, 409);
    assert_eq!(refused.body["reason"], "signed_in_as_another");
    assert!(refused.header("set-cookie").is_none());
    assert_eq!(h.redeem(&ticket, None).await.status, 401, "it was used up");
    let session = h
        .send(Method::GET, "/v0/session", None, &[("cookie", &full)], None)
        .await;
    assert_eq!(session.body["user_id"], json!(h.owner_id().await));

    let mine = h.mint().await.body["ticket"].clone();
    let kept = h.redeem(&mine, Some(&full)).await;
    assert_eq!(kept.status, 204);
    assert!(kept.header("set-cookie").is_none());
}

#[tokio::test]
async fn an_opened_session_must_sign_in_fully_for_what_would_outlast_it() {
    let h = Harness::new().await;
    let channel = h.account_email().await;
    h.server
        .set_account_sign_in(Arc::new(|_, _| Box::pin(async { Ok(()) })), |_| false);
    let owner = h.owner_id().await;
    let person = fresh_id();
    let person_path = format!("/v0/users/{person}");
    let password_path = format!("{person_path}/password");
    let viewer =
        json!({"name":"Fixture person","role":"viewer","grants":[],"email":"viewer@example.test"});
    let password = json!({"password": "a fixture password"});
    let (first, second) = (("if-match", "\"1\""), ("if-match", "\"2\""));
    let actions = [fresh_id(), fresh_id()];
    let [pairing, key] = actions
        .each_ref()
        .map(|id| ("idempotency-key", id.as_str()));
    let none = ("x-unused", "");
    let webhook = json!({"name": "Fixture hook", "type": "webhook",
        "settings": {"url": "https://hook.example.test/"}});
    let remote_off = json!({"enabled": false});
    let requests = [
        (
            Method::POST,
            "/v0/pairings".to_owned(),
            pairing,
            Some(json!({"user_id": owner})),
        ),
        (
            Method::POST,
            "/v0/keys".to_owned(),
            key,
            Some(json!({"user_id": owner, "name": "Fixture key", "grants": []})),
        ),
        (
            Method::PUT,
            person_path.clone(),
            ("if-none-match", "*"),
            Some(viewer.clone()),
        ),
        (Method::PUT, person_path.clone(), first, Some(viewer)),
        (Method::PUT, password_path.clone(), none, Some(password)),
        (Method::POST, format!("{password_path}/setup"), none, None),
        (Method::DELETE, person_path, second, None),
        (
            Method::PUT,
            "/v0/server-settings/account-email".to_owned(),
            none,
            Some(json!({ "channel_id": channel })),
        ),
        (
            Method::PUT,
            format!("/v0/notification-channels/{}", fresh_id()),
            ("if-none-match", "*"),
            Some(webhook),
        ),
        (
            Method::PUT,
            format!("/v0/notification-channels/{channel}"),
            first,
            Some(json!({"name": "Renamed", "type": "email"})),
        ),
        (
            Method::PUT,
            "/v0/remote-access".to_owned(),
            first,
            Some(remote_off),
        ),
        (
            Method::POST,
            "/v0/remote-access/recovery-code".to_owned(),
            first,
            Some(json!({"replace": false})),
        ),
        (
            Method::POST,
            "/v0/remote-access/rebind".to_owned(),
            first,
            Some(json!({"code": "fixture"})),
        ),
        (
            Method::PUT,
            "/v0/remote-access/peer".to_owned(),
            first,
            Some(json!({"enabled": false})),
        ),
        (
            Method::POST,
            "/v0/remote-access/peer/reset".to_owned(),
            first,
            None,
        ),
    ];
    let (opened, full) = (h.opened().await, h.full().await);
    for (method, path, header, body) in requests {
        let ask = |cookie| {
            h.as_browser(
                method.clone(),
                &path,
                cookie,
                std::slice::from_ref(&header),
                body.as_ref(),
            )
        };
        let refused = ask(&opened).await;
        assert_eq!(refused.status, 403, "{method} {path}: {}", refused.body);
        assert_eq!(refused.body["code"], "forbidden");
        assert_eq!(refused.body["reason"], "full_sign_in_required", "{path}");
        let allowed = ask(&full).await;
        assert_ne!(allowed.status, 403, "{method} {path}: {}", allowed.body);
        if !path.starts_with("/v0/remote-access") {
            assert!(allowed.status < 300, "{method} {path}: {}", allowed.body);
        }
    }
    for path in ["/v0/remote-access", "/v0/users", "/v0/keys"] {
        let read = h.as_browser(Method::GET, path, &opened, &[], None).await;
        assert_eq!(read.status, 200, "{path}");
    }
}

#[tokio::test]
async fn a_password_change_or_reset_wakes_open_sockets() {
    let h = Harness::new().await;
    h.account_email().await;
    let (send, mut mails) = tokio::sync::mpsc::unbounded_channel();
    h.server.set_account_sign_in(
        Arc::new(move |_, email| {
            let send = send.clone();
            Box::pin(async move { send.send(email).map_err(|_| Error::Unavailable) })
        }),
        |_| false,
    );
    let state = h.server.shared();
    let owner = h.owner_id().await;
    let origin = ("origin", state.origin.as_str());

    let opened = h.opened().await;
    let mut access = state.recorder.access();
    access.borrow_and_update();
    let set = h
        .admin_put(
            &format!("/v0/users/{owner}/password"),
            &[],
            &json!({"password": "a fixture password"}),
        )
        .await;
    assert_eq!(set.status, 204, "{}", set.body);
    assert!(access.has_changed().unwrap(), "password set");
    let gone = |cookie: String| {
        let h = &h;
        async move {
            h.send(
                Method::GET,
                "/v0/session",
                None,
                &[("cookie", &cookie)],
                None,
            )
            .await
            .status
                == 401
        }
    };
    assert!(gone(opened).await);

    let opened = h.opened().await;
    let forgot = json!({ "email": EMAIL });
    h.send(
        Method::POST,
        "/v0/password/forgot",
        None,
        &[origin],
        Some(&forgot),
    )
    .await;
    let link = loop {
        let mail = tokio::time::timeout(Duration::from_secs(2), mails.recv())
            .await
            .unwrap()
            .unwrap();
        if let AccountEmail::ResetPassword { link } = mail {
            break link.split_once("/password/reset#").unwrap().1.to_owned();
        }
    };
    access.borrow_and_update();
    let body = json!({"token": link, "password": "another password", "name": "Reset browser"});
    let done = h
        .send(
            Method::POST,
            "/v0/password/complete",
            None,
            &[origin],
            Some(&body),
        )
        .await;
    assert_eq!(done.status, 201, "{}", done.body);
    assert!(
        done.header("set-cookie")
            .unwrap()
            .contains("Max-Age=2592000")
    );
    assert!(access.has_changed().unwrap(), "password reset");
    assert!(gone(opened).await);
}

#[tokio::test]
async fn the_usual_email_goes_out_for_a_session_opened_from_an_app() {
    let h = Harness::new().await;
    h.account_email().await;
    let (send, mut mails) = tokio::sync::mpsc::unbounded_channel();
    h.server.set_account_sign_in(
        Arc::new(move |to, email| {
            let send = send.clone();
            Box::pin(async move { send.send((to.email, email)).map_err(|_| Error::Unavailable) })
        }),
        |_| false,
    );
    let cookie = h.opened().await;
    let sent = tokio::time::timeout(Duration::from_secs(2), mails.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sent.0, EMAIL);
    assert!(matches!(sent.1, AccountEmail::SignedIn { .. }));
    let again = h.mint().await.body["ticket"].clone();
    assert_eq!(h.redeem(&again, Some(&cookie)).await.status, 204);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), mails.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_ticket_is_asked_for_only_at_the_address_the_connection_names() {
    let h = Harness::new().await;
    let origin = h.server.shared().origin.clone();
    let ours = origin.strip_prefix("https://").unwrap();
    for (hosts, status) in [
        (vec![ours], 201),
        (vec!["other.example.test"], 403),
        (vec!["named.example.test", ours], 403),
        (vec![ours, "other.example.test"], 403),
    ] {
        let headers: Vec<_> = hosts.iter().map(|host| ("host", *host)).collect();
        let asked = h
            .send(Method::POST, MINT, Some(&h.admin_token), &headers, None)
            .await;
        assert_eq!(asked.status, status, "{hosts:?}: {}", asked.body);
        if status == 403 {
            assert_eq!(asked.body["code"], "forbidden");
        }
    }
}

#[tokio::test]
async fn a_setup_email_checks_the_sign_in_before_whether_email_is_set_up() {
    let h = Harness::new().await;
    let path = format!("/v0/users/{}/password/setup", h.owner_id().await);
    let (opened, full) = (h.opened().await, h.full().await);
    let refused = h.as_browser(Method::POST, &path, &opened, &[], None).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert_eq!(refused.body["reason"], "full_sign_in_required");
    let unavailable = h.as_browser(Method::POST, &path, &full, &[], None).await;
    assert_eq!(unavailable.body["code"], "account_email_unavailable");
}

/// Open an event socket and give the bytes the server sends on it.
async fn event_socket(h: &Harness, cookie: &str) -> tokio::io::DuplexStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let state = h.server.shared();
    let snapshot = h
        .as_browser(Method::GET, "/v0/snapshot", cookie, &[], None)
        .await
        .body;
    let request = format!(
        "GET /v0/events?generation={}&after={} HTTP/1.1\r\nHost: fixture\r\nOrigin: {}\r\nCookie: {cookie}\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: sw.events.v0\r\n\r\n",
        snapshot["generation"].as_str().unwrap(),
        snapshot["revision"],
        state.origin,
    );
    let peer = Peer::Tls(Ipv4Addr::LOCALHOST.into());
    let app = crate::transport::public_router(state).layer(Extension(peer));
    let (mut client, server) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(server), TowerToHyperService::new(app))
            .with_upgrades()
            .await;
    });
    client.write_all(request.as_bytes()).await.unwrap();
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        head.push(client.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    client
}

/// Whether the server ends the socket soon.
async fn ends(mut socket: tokio::io::DuplexStream) -> bool {
    let mut sent = vec![];
    let read = tokio::io::AsyncReadExt::read_to_end(&mut socket, &mut sent);
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .is_ok()
}

#[tokio::test]
async fn a_password_request_that_goes_away_still_ends_open_sockets() {
    let h = Harness::new().await;
    h.account_email().await;
    let state = h.server.shared();
    let owner = h.owner_id().await;
    let link = state
        .database(|c| c.reset_password(EMAIL, "192.0.2.1"))
        .await
        .unwrap()
        .unwrap();
    let set = (
        Method::PUT,
        format!("/v0/users/{owner}/password"),
        json!({"password": "a fixture password"}),
    );
    let complete = (
        Method::POST,
        "/v0/password/complete".to_owned(),
        json!({"token": link.token, "password": "another password", "name": "Reset browser"}),
    );
    // Completing comes first: setting a password ends the link.
    for (method, path, body) in [complete, set] {
        let opened = h.opened().await;
        let socket = event_socket(&h, &opened).await;
        let mut request = Request::builder()
            .method(method)
            .uri(&path)
            .header(header::ORIGIN, &state.origin)
            .header(header::CONTENT_TYPE, "application/json");
        if path.starts_with("/v0/users") {
            request = request.header(header::AUTHORIZATION, format!("Bearer {}", h.admin_token));
        }
        let request = request
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        // Another connection has the write lock, so the write has begun and can't finish.
        let lock = rusqlite::Connection::open(h._dir.path().join("config.db")).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let answer = super::super::process(
            state.clone(),
            Peer::Tls(Ipv4Addr::LOCALHOST.into()),
            request,
        );
        let begun = async {
            while state.control.try_lock().is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = answer => panic!("{path}: answered while the write was held"),
            _ = begun => {}
        }
        // The request's future is gone. Let the write go.
        lock.execute_batch("ROLLBACK").unwrap();
        assert!(ends(socket).await, "{path}: the socket stayed open");
        let cookie = [("cookie", opened.as_str())];
        let session = h
            .send(Method::GET, "/v0/session", None, &cookie, None)
            .await;
        assert_eq!(session.status, 401, "{path}");
    }
}
