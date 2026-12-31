//! A chosen name beside the automatic one.
use super::*;
use crate::remote::own::Issuing;
use sw_api::{OwnNameState, RemoteCertificate};

const DAY: i64 = 86_400;

/// A server whose automatic name works, with the names service and certificate authority it got that from.
struct Named {
    dir: tempfile::TempDir,
    remote: Arc<Remote>,
    service: Arc<Fake>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    issuing: Issuing,
    changed: watch::Receiver<()>,
}

impl Drop for Named {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|task| task.abort());
    }
}

impl Named {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let key_path = dir.path().join("names-cert-key.json");
        private_save(&key_path, &leaf_key.serialize_pem()).unwrap();
        let (origin, _, service, task) = fake_service(leaf_key).await;
        let settings = Settings {
            enabled: true,
            name_service_url: Some(Url::parse(&origin).unwrap()),
            acme_test_directory_url: Some(Url::parse(&format!("{origin}/directory")).unwrap()),
            ..Settings::default()
        };
        private_save(&dir.path().join("remote-access.json"), &settings).unwrap();
        let remote = load_handoff(dir.path());
        let running = remote.clone();
        let run = tokio::spawn(async move {
            tokio::join!(running.run(), running.run_outside());
        });
        until(|| remote.published_connection().is_some()).await;
        Self {
            dir,
            changed: remote.own_changed(),
            remote,
            service,
            tasks: vec![task, run],
            issuing: Issuing::default(),
        }
    }

    fn calls(&self) -> MutexGuard<'_, Calls> {
        self.service.inner.lock().unwrap()
    }

    fn version(&self) -> Condition {
        Condition::Match(self.remote.own_status().unwrap().version.into())
    }

    /// Choose a name, and what the task beside the listener does next.
    async fn choose(&mut self, name: &str) {
        let version = self.version();
        self.remote.choose_own(name, version).await.unwrap();
        self.certificate().await;
    }

    /// True when the service is to be asked again what became of the name.
    async fn certificate(&mut self) -> bool {
        self.remote
            .own_certificate(&mut self.issuing, &mut self.changed)
            .await
    }

    fn state(&self) -> Option<OwnNameState> {
        self.remote.own_status().unwrap().state
    }

    /// The names in the certificate that a caller of the automatic name gets.
    fn served(&self) -> Vec<String> {
        let key = self.remote.certificate_for(&domain(ID)).unwrap();
        let (_, leaf) = X509Certificate::from_der(&key.cert[0]).unwrap();
        let names = leaf.subject_alternative_name().unwrap().unwrap();
        let text = |name: &GeneralName| match name {
            GeneralName::DNSName(name) => (*name).to_owned(),
            other => panic!("{other}"),
        };
        names.value.general_names.iter().map(text).collect()
    }

    /// The automatic name works, whatever became of the other.
    fn automatic_works(&self) {
        assert!(self.remote.origin_for(&domain(ID)).is_some());
        let status = self.remote.status().unwrap();
        assert_eq!(status.certificate, RemoteCertificate::Ready);
        assert_eq!(status.name_health, Some(NameHealth::Working));
        // What the apps remember never changes.
        assert_eq!(self.remote.published_connection().unwrap().host, domain(ID));
    }
}

#[tokio::test]
async fn a_chosen_name_works_beside_the_automatic_one_and_an_old_one_is_refused_at_once() {
    let mut home = Named::new().await;
    let remote = home.remote.clone();
    let configured = "https://lan.example:8443";
    let automatic = format!("https://{}:8443", domain(ID));
    let pin = remote.published_connection().unwrap().spki_sha256;
    // Somebody else's, as far as this server knows.
    assert!(
        remote.refuses("birchwood.spywake.me")
            && remote.origin_for("birchwood.spywake.me").is_none()
    );
    assert_eq!(remote.password_origin(configured), automatic);

    home.choose("birchwood").await;
    assert_eq!(home.state(), Some(OwnNameState::Ready));
    let status = remote.own_status().unwrap();
    let birchwood = "https://birchwood.spywake.me:8443";
    assert_eq!(status.url, Some(format!("{birchwood}/")));
    assert_eq!(home.served(), [&domain(ID), "birchwood.spywake.me"]);
    assert_eq!(
        remote.origin_for("Birchwood.spywake.me.").unwrap().0,
        birchwood
    );
    assert!(!remote.refuses("birchwood.spywake.me"));
    home.automatic_works();
    // The same key, so the apps' pins stay good.
    assert_eq!(remote.published_connection().unwrap().spki_sha256, pin);
    // People see the chosen name, apps get the lasting one.
    assert_eq!(remote.password_origin(configured), birchwood);
    assert_eq!(remote.own_origin().as_deref(), Some(birchwood));
    assert_eq!(remote.shown_origin(&automatic), birchwood);
    assert_eq!(remote.shown_origin(configured), configured);
    assert_eq!(remote.lasting_origin(birchwood), automatic);
    assert_eq!(remote.lasting_origin(configured), configured);

    // The old one is refused before the new one has its certificate, and the automatic one never notices.
    let version = home.version();
    remote.choose_own("oakfield", version).await.unwrap();
    assert_eq!(home.state(), Some(OwnNameState::Certificate));
    assert!(
        remote.refuses("birchwood.spywake.me")
            && remote.origin_for("birchwood.spywake.me").is_none()
    );
    assert!(
        remote.refuses("oakfield.spywake.me")
            && remote.certificate_for("oakfield.spywake.me").is_none()
    );
    assert_eq!(remote.password_origin(configured), automatic);
    assert_eq!(home.served(), [domain(ID)]);
    home.automatic_works();
    home.certificate().await;
    assert_eq!(home.state(), Some(OwnNameState::Ready));
    assert_eq!(home.served(), [&domain(ID), "oakfield.spywake.me"]);

    // Giving it up needs no certificate: the automatic name still has its own.
    let version = home.version();
    remote.give_up_own(version).await.unwrap();
    home.certificate().await;
    assert!(remote.refuses("oakfield.spywake.me"));
    assert_eq!(home.served(), [domain(ID)]);
    home.automatic_works();
    assert_eq!(remote.own_status().unwrap().kept[0].name, "oakfield");
    let orders = home.calls().orders_for.clone();
    let of = |name: &str| vec![domain(ID), domain(name)];
    assert_eq!(orders, [vec![domain(ID)], of("birchwood"), of("oakfield")]);
    // Nothing stays behind in the DNS.
    assert!(home.calls().txt.is_empty() && home.calls().own_txt.is_empty());
}

#[tokio::test]
async fn a_certificate_that_is_refused_costs_the_automatic_name_nothing_and_is_not_asked_for_in_a_loop()
 {
    for (kind, state) in [
        ("rateLimited", OwnNameState::CertificateLimit),
        ("unauthorized", OwnNameState::CertificateFailed),
    ] {
        let mut home = Named::new().await;
        home.calls().refuse_own = Some(kind);
        home.choose("birchwood").await;
        assert_eq!(home.state(), Some(state));
        for _ in 0..5 {
            home.certificate().await;
        }
        assert_eq!(home.calls().orders, 2, "{kind}");
        assert!(home.remote.refuses("birchwood.spywake.me"));
        assert!(home.remote.own_status().unwrap().url.is_none());
        home.automatic_works();
        // Another name has its own first try.
        home.calls().refuse_own = None;
        home.choose("oakfield").await;
        assert_eq!(home.state(), Some(OwnNameState::Ready));
    }
}

#[tokio::test]
async fn a_certificate_that_is_short_from_the_start_is_not_asked_for_again_at_once() {
    let mut home = Named::new().await;
    home.calls().short = true;
    home.choose("birchwood").await;
    assert_eq!(home.state(), Some(OwnNameState::Ready));
    for _ in 0..5 {
        assert!(!home.certificate().await);
    }
    assert_eq!(home.calls().orders, 2);
}

#[tokio::test]
async fn a_name_that_went_elsewhere_unnoticed_is_asked_about_and_costs_one_order() {
    let mut home = Named::new().await;
    home.choose("birchwood").await;
    (home.remote.state().own.certificate_for_test()).expires = now() + DAY;
    home.calls().own = json!({ "name": null, "kept": [] });
    assert!(home.certificate().await);
    assert_eq!(home.state(), Some(OwnNameState::Ready));
    assert!(!home.remote.ask_own(true).await.unwrap());
    assert!(!home.certificate().await);
    assert_eq!((home.state(), home.calls().orders), (None, 3));
    home.automatic_works();
}

#[tokio::test]
async fn the_automatic_name_has_a_certificate_of_its_own_whenever_the_one_for_both_does_not_do() {
    let mut home = Named::new().await;
    home.choose("birchwood").await;
    let old = || now() - DAY;
    // Months later its own has run out, since it had no need of it.
    home.remote.state().certificate.as_mut().unwrap().expires = old();
    assert!(home.remote.state().covered(now()));
    home.automatic_works();
    // The renewal of the one for both fails for ten days.
    home.calls().refuse_own = Some("unauthorized");
    let runs_out = now() + 19 * DAY;
    let both = |home: &Named, expires| {
        home.remote.state().own.certificate_for_test().expires = expires;
    };
    both(&home, runs_out);
    assert!(!home.remote.state().covered(now()));
    home.remote.tell_settings_changed();
    until(|| home.calls().orders_for.last() == Some(&vec![domain(ID)])).await;
    until(|| home.remote.state().certificate.as_ref().unwrap().expires > now()).await;
    // Until it is gone, the chosen name works on.
    assert!(!home.remote.refuses("birchwood.spywake.me"));
    both(&home, old());
    assert!(home.remote.refuses("birchwood.spywake.me"));
    assert_eq!(home.served(), [domain(ID)]);
    home.automatic_works();
}

#[tokio::test]
async fn the_name_is_there_after_a_restart_without_our_service_and_stops_on_its_date() {
    let mut home = Named::new().await;
    home.choose("birchwood").await;
    home.tasks.drain(..).for_each(|task| task.abort());
    let remote = load_handoff(home.dir.path());
    assert!(!remote.refuses("birchwood.spywake.me"));
    assert!(remote.ask_own(true).await.is_err());
    let status = remote.own_status().unwrap();
    assert!(status.unreachable && status.state == Some(OwnNameState::Ready));

    // Nobody has to say it on the day.
    remote.state().own.chosen_for_test().stops_at = Some(now() + 2);
    assert!(!remote.refuses("birchwood.spywake.me"));
    remote.state().own.chosen_for_test().stops_at = Some(now());
    assert!(remote.refuses("birchwood.spywake.me"));
    let status = remote.own_status().unwrap();
    assert_eq!(
        (status.state, status.url),
        (Some(OwnNameState::Stopped), None)
    );
    // Without the key it is gone from here.
    remote.ask_own(false).await.unwrap();
    assert_eq!(remote.own_status().unwrap().name, None);
}

#[tokio::test]
async fn the_end_is_told_once_when_it_comes_and_once_a_week_before() {
    let home = Named::new().await;
    let remote = home.remote.clone();
    let say = async |state: &str, stops: Option<i64>| {
        let mut own = json!({ "name": "birchwood", "state": state, "kept": [] });
        if let Some(stops) = stops {
            own["stops_at"] = stops.into();
            own["kept_until"] = (stops + 90 * DAY).into();
        }
        home.calls().own = own;
        remote.ask_own(true).await.unwrap();
        remote.own_ending()
    };
    assert_eq!(say("ready", None).await, None);
    let stops = now() + 29 * DAY;
    let ended = say("ready", Some(stops)).await.unwrap();
    assert_eq!(
        (ended.stops, ended.kept_until),
        (Some(stops), Some(stops + 90 * DAY))
    );
    // Until it was sent.
    assert!(remote.own_ending().is_some());
    remote.own_told(&ended);
    assert_eq!(say("ready", Some(stops)).await, None);
    let soon = say("ready", Some(now() + 7 * DAY - 1)).await.unwrap();
    remote.own_told(&soon);
    assert_eq!(say("ready", Some(now() + 6 * DAY)).await, None);
    assert_eq!(say("stopped", None).await, None);
    // Renewed, and ended at once some time after that.
    assert_eq!(say("ready", None).await, None);
    let gone = say("stopped", None).await.unwrap();
    assert_eq!(gone.stops, None);
    remote.own_told(&gone);
    assert_eq!(say("stopped", None).await, None);
}

/// Over the wire: a host that isn't this server's, the browser's cookie, and the emails.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_moves_to_the_chosen_name_and_is_turned_away_at_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let key_path = dir.path().join("names-cert-key.json");
    private_save(&key_path, &leaf_key.serialize_pem()).unwrap();
    let (fake_origin, ca_pem, service, fake_task) = fake_service(leaf_key).await;
    let settings = Settings {
        enabled: true,
        name_service_url: Some(Url::parse(&fake_origin).unwrap()),
        acme_test_directory_url: Some(Url::parse(&format!("{fake_origin}/directory")).unwrap()),
        ..Settings::default()
    };
    private_save(&dir.path().join("remote-access.json"), &settings).unwrap();
    let key = json!({ "key": "SW-2345", "offered": true });
    private_save(&dir.path().join("spywake-plus.json"), &key).unwrap();
    let ready = json!({ "name": "birchwood", "state": "ready", "kept": [] });
    service.inner.lock().unwrap().own = ready.clone();
    let socket = dir.path().join("control.sock");
    let listen = "0.0.0.0:0".parse().unwrap();
    let server = Server::bind(
        dir.path(),
        &socket,
        listen,
        Some("https://fixture-mac.local"),
    )
    .await;
    let server = Arc::new(server.unwrap());
    let remote = server.remote_for_test();
    *remote.test_addresses.lock().unwrap() = Some(vec![LAN_IP.parse().unwrap()]);
    let task = tokio::spawn(server.clone().run(Router::new()));
    let local = |method, path| local_request(dir.path(), &socket, method, path, vec![]);
    until(|| remote.own_origin().is_some()).await;

    let port = remote.listen.port();
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let at = |host: &str| format!("https://{host}:{port}");
    let (own, automatic) = (at("birchwood.spywake.me"), at(&domain(ID)));
    let client = reqwest::Client::builder()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap())
        .resolve("birchwood.spywake.me", address)
        .resolve("oakfield.spywake.me", address)
        .resolve(&domain(ID), address)
        .build()
        .unwrap();
    let invited: Value =
        serde_json::from_slice(&local(Method::POST, "/local/bootstrap").await.unwrap()).unwrap();
    // A person opens the chosen address; the code for apps has the lasting one, here the configured one.
    assert_eq!(invited["invitation"]["address"], own);
    assert_ne!(invited["invitation"]["payload"]["origin"], own);
    let code = &invited["invitation"]["payload"]["code"];
    let signed = redeem(&client, &own, code, "cookie").await;
    assert!(signed.status().is_success());
    let cookies: Vec<_> = signed
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .collect();
    let cookie = cookies[0].to_str().unwrap();
    // Only this host can set it, and a browser gives it to no other.
    assert!(cookie.starts_with("__Host-sw_session="));
    assert!(
        cookie.contains("; Path=/;") && cookie.contains("; Secure;") && !cookie.contains("Domain")
    );
    assert!(cookies[1].to_str().unwrap().starts_with("sw_session=;"));
    let session = cookie.split(';').next().unwrap().to_owned();
    let look = async |origin: &str, cookie: &str, host: Option<&str>| {
        let mut request = client
            .get(format!("{origin}/v0/session"))
            .header(header::COOKIE, cookie);
        if let Some(host) = host {
            request = request.header(header::HOST, host);
        }
        request.send().await.map(|answer| answer.status())
    };
    assert_eq!(look(&own, &session, None).await.unwrap(), StatusCode::OK);
    // A cookie that another home's server set for the whole domain is no session, and takes none away.
    let (_, token) = session.split_once('=').unwrap();
    let foreign = format!("sw_session={token}");
    assert_eq!(
        look(&own, &foreign, None).await.unwrap(),
        StatusCode::UNAUTHORIZED
    );
    let beside = format!("sw_session=theirs; {session}; sw_session=more");
    assert_eq!(look(&own, &beside, None).await.unwrap(), StatusCode::OK);
    // An invitation made at the chosen address still has the lasting one for the apps.
    let people: Value = serde_json::from_slice(
        &client
            .get(format!("{own}/v0/users"))
            .header(header::COOKIE, &session)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    let invite = client
        .post(format!("{own}/v0/pairings"))
        .header(header::COOKIE, &session)
        .header(header::ORIGIN, &own)
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", "11111111-0000-4000-8000-000000000001")
        .body(json!({ "user_id": people["items"][0]["id"] }).to_string())
        .send()
        .await
        .unwrap();
    let invite: Value = serde_json::from_slice(&invite.bytes().await.unwrap()).unwrap();
    assert_eq!(invite["payload"]["origin"], automatic);
    assert_eq!(invite["address"], own);

    // Another name: the old one gets no new connection, and is refused as a host on any other.
    service.inner.lock().unwrap().own = json!({ "name": "oakfield", "state": "ready", "kept": [] });
    remote.ask_own(true).await.unwrap();
    // The connection from before is still open.
    let before = look(&own, &session, None).await.unwrap();
    assert_eq!(before, StatusCode::FORBIDDEN);
    until(|| remote.own_origin() == Some(at("oakfield.spywake.me"))).await;
    assert_eq!(
        look(&at("oakfield.spywake.me"), &session, None)
            .await
            .unwrap(),
        StatusCode::OK
    );
    let old_host = format!("birchwood.spywake.me:{port}");
    for origin in [&automatic, &at("oakfield.spywake.me")] {
        let answer = look(origin, &session, Some(&old_host)).await.unwrap();
        assert_eq!(answer, StatusCode::FORBIDDEN);
    }
    let fresh = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .resolve("birchwood.spywake.me", address)
        .build()
        .unwrap();
    assert!(fresh.get(format!("{own}/v0/session")).send().await.is_err());
    let direct = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    for (host, status) in [
        (old_host.as_str(), StatusCode::FORBIDDEN),
        ("fixture-mac.local", StatusCode::UNAUTHORIZED),
    ] {
        let request = direct.get(format!("https://{address}/v0/session"));
        let answer = request.header(header::HOST, host).send().await.unwrap();
        assert_eq!(answer.status(), status, "{host}");
    }

    // The subscription ends: every administrator with an address hears of it, once, with a button that leads to the page.
    let (mail_tx, mut mail) = tokio::sync::mpsc::unbounded_channel();
    server.set_account_sign_in(
        Arc::new(move |to: sw_control::accounts::Recipient, email| {
            mail_tx.send((to.email, email)).unwrap();
            Box::pin(async { Ok(()) })
        }),
        |_| false,
    );
    let oakfield = at("oakfield.spywake.me");
    let put = async |path: String, condition: (header::HeaderName, String), body: Value| {
        let request = client
            .put(format!("{oakfield}{path}"))
            .header(header::COOKIE, &session)
            .header(header::ORIGIN, &oakfield)
            .header(condition.0, condition.1)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        let answer = request.send().await.unwrap();
        assert!(answer.status().is_success(), "{path}: {}", answer.status());
    };
    let owner = &people["items"][0];
    let version = format!("\"{}\"", owner["version"]);
    let person =
        json!({ "name": "Owner", "role": "admin", "grants": [], "email": "owner@example.test" });
    let id = owner["id"].as_str().unwrap();
    put(
        format!("/v0/users/{id}"),
        (header::IF_MATCH, version),
        person,
    )
    .await;
    let fresh = || (header::IF_NONE_MATCH, "*".to_owned());
    let viewer =
        json!({ "name": "Guest", "role": "viewer", "grants": [], "email": "guest@example.test" });
    put(
        format!("/v0/users/{}", uuid::Uuid::new_v4()),
        fresh(),
        viewer,
    )
    .await;
    let channel = uuid::Uuid::new_v4();
    let resend = json!({ "method": "resend", "from": "a@example.test", "to": "b@example.test", "api_key": "fixture" });
    let sender = json!({ "name": "Mail", "type": "email", "settings": { "email": resend } });
    put(
        format!("/v0/notification-channels/{channel}"),
        fresh(),
        sender,
    )
    .await;
    let chosen = json!({ "channel_id": channel });
    put("/v0/server-settings/account-email".into(), fresh(), chosen).await;
    let stops = now() + 29 * DAY;
    service.inner.lock().unwrap().own = json!({ "name": "oakfield", "state": "ready", "stops_at": stops, "kept_until": stops + 90 * DAY, "kept": [] });
    remote.ask_own(true).await.unwrap();
    remote.tell_settings_changed();
    let (to, email) = timeout(Duration::from_secs(3), mail.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(to, "owner@example.test");
    let AccountEmail::NameEnds {
        name,
        stops_us,
        page,
        ..
    } = email
    else {
        panic!("not about the name");
    };
    assert_eq!(
        (name.as_str(), stops_us),
        ("oakfield.spywake.me", Some(stops * 1_000_000))
    );
    assert_eq!(page, Some(format!("{oakfield}/settings/plus")));
    remote.tell_settings_changed();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(mail.try_recv().is_err());
    task.abort();
    fake_task.abort();
}
