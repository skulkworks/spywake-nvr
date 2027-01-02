mod own;

use super::*;
use crate::{Server, local_request};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, PublicKeyData};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, os::unix::fs::PermissionsExt};
use sw_notify::AccountEmail;
use tokio::{net::TcpListener, time::timeout};
use tokio_rustls::rustls::SignatureScheme;
use x509_parser::certification_request::X509CertificationRequest;

const ID: &str = "abcdefgh23";
const LAN: &str = "lan.example";
const LAN_IP: &str = "10.0.0.2";
const TOKEN: &str = "fake-token-name";

struct Fake {
    origin: String,
    issuer: Issuer<'static, KeyPair>,
    leaf_key: KeyPair,
    inner: Mutex<Calls>,
}

#[derive(Default)]
struct Calls {
    public_key: Vec<u8>,
    recovery_hash: String,
    registrations: usize,
    address_updates: usize,
    public_updates: usize,
    public_enabled: bool,
    dns_sequence: u64,
    addresses: Vec<IpAddr>,
    lose_clear_reply: bool,
    clears: usize,
    txt: BTreeSet<String>,
    /// The chosen name: what the service says of it, the answers given for its certificate, and what it was asked.
    own: Value,
    own_txt: BTreeSet<String>,
    own_asked: Vec<(Method, Value)>,
    /// The names of the order in hand, those that are proven, and all orders so far.
    ordered: Vec<String>,
    checked: BTreeSet<usize>,
    orders_for: Vec<Vec<String>>,
    /// What the certificate authority says to an order with a chosen name in it.
    refuse_own: Option<&'static str>,
    account_thumbprint: String,
    chain: Option<String>,
    orders: usize,
    fail_orders: bool,
    /// Its certificates are good for days and not for months.
    short: bool,
}

fn decode(jws: &Value, field: &str) -> Value {
    serde_json::from_slice(&B64.decode(jws[field].as_str().unwrap()).unwrap()).unwrap()
}

async fn fake(State(fake): State<Arc<Fake>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, 32768).await.unwrap();
    let path = parts.uri.path();
    let mut calls = fake.inner.lock().unwrap();
    let url = |suffix: &str| format!("{}{suffix}", fake.origin);

    if path == "/v1/register" {
        assert_eq!(parts.method, Method::POST);
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        calls.public_key = B64.decode(body["public_key"].as_str().unwrap()).unwrap();
        assert_eq!(calls.public_key.len(), 32);
        calls.recovery_hash = body["recovery_hash"].as_str().unwrap().to_owned();
        calls.registrations += 1;
        return Json(json!({ "id": ID, "recovery_set": true })).into_response();
    }

    if path == "/v1/watch" {
        return StatusCode::NOT_FOUND.into_response();
    }
    if path.starts_with("/v1/names/") {
        let operation = path.strip_prefix(&format!("/v1/names/{ID}")).unwrap();
        if operation == "/rebind" {
            assert_eq!(parts.method, Method::POST);
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let key = B64.decode(body["public_key"].as_str().unwrap()).unwrap();
            let secret = B64
                .decode(body["recovery_secret"].as_str().unwrap())
                .unwrap();
            assert_eq!(secret.len(), 16);
            if !verify_name_request(&parts, &bytes, &key)
                || B64.encode(Sha256::digest(&secret)) != calls.recovery_hash
            {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            assert_ne!(key, calls.public_key);
            calls.dns_sequence = 0;
            calls.public_key = key;
            calls.recovery_hash = body["recovery_hash"].as_str().unwrap().to_owned();
            return StatusCode::NO_CONTENT.into_response();
        }
        if !verify_name_request(&parts, &bytes, &calls.public_key) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if operation == "/own-name/acme" {
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if calls.own["name"] != body["name"] {
                return StatusCode::CONFLICT.into_response();
            }
            calls.own_txt = serde_json::from_value(body["values"].clone()).unwrap();
            return StatusCode::NO_CONTENT.into_response();
        }
        if operation == "/plus" {
            let year = json!({ "status": "active", "until": now() + 300 * 86_400, "works_until": now() + 30 * 86_400 });
            return Json(year).into_response();
        }
        if operation == "/own-name" {
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            calls.own_asked.push((parts.method.clone(), body.clone()));
            match parts.method {
                Method::PUT => {
                    let from = now() + 30 * 86_400;
                    calls.own = json!({ "name": body["name"], "state": "ready", "change_from": from, "kept": [] });
                }
                Method::DELETE => {
                    let kept = json!([{ "name": body["name"], "until": now() + 90 * 86_400 }]);
                    calls.own = json!({ "name": null, "kept": kept });
                }
                _ => {}
            }
            if calls.own.is_null() {
                return StatusCode::NOT_FOUND.into_response();
            }
            return Json(calls.own.clone()).into_response();
        }
        match operation {
            "/recovery" => {
                assert_eq!(parts.method, Method::PUT);
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                calls.recovery_hash = body["recovery_hash"].as_str().unwrap().to_owned();
            }
            "/dns" => {
                assert_eq!(parts.method, Method::PUT);
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let sequence = body["sequence"].as_u64().unwrap();
                assert!(sequence > calls.dns_sequence);
                calls.dns_sequence = sequence;
                calls.address_updates += 1;
                calls.public_enabled = body["mode"] == "public";
                match body["mode"].as_str().unwrap() {
                    "public" => {
                        calls.public_updates += 1;
                        assert!(body.get("port").is_none());
                        calls.addresses = vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)];
                        return Json(json!({ "address": "127.0.0.1" })).into_response();
                    }
                    "lan" => {
                        calls.addresses = serde_json::from_value(body["addresses"].clone()).unwrap()
                    }
                    "none" => {
                        calls.addresses.clear();
                        calls.clears += 1;
                        if std::mem::take(&mut calls.lose_clear_reply) {
                            drop(calls);
                            panic!("simulated lost response after clearing the address set");
                        }
                    }
                    mode => panic!("unexpected fixture DNS mode {mode}"),
                }
            }
            "/owner" => assert_eq!(parts.method, Method::GET),
            "/acme" => {
                assert_eq!(parts.method, Method::PUT);
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                calls.txt = serde_json::from_value(body["values"].clone()).unwrap();
            }
            other => panic!("Unexpected names request {other}"),
        }
        return StatusCode::NO_CONTENT.into_response();
    }

    if path == format!("/resolve/{}", domain(ID)) {
        return Json(calls.addresses.clone()).into_response();
    }
    let ordered = calls.ordered.clone();
    let auths: Vec<String> = (0..ordered.len())
        .map(|i| url(&format!("/auth/{i}")))
        .collect();
    let order = |status: &str, authorizations: &[String]| {
        Json(json!({
            "status": status,
            "authorizations": authorizations,
            "finalize": url("/finalize"),
            "certificate": (status == "valid").then(|| url("/certificate")),
        }))
    };
    let numbered =
        |path: &str, kind: &str| -> Option<usize> { path.strip_prefix(kind)?.parse().ok() };
    let challenge = |i: usize, ready: bool| {
        json!({
            "type": "dns-01", "url": url(&format!("/challenge/{i}")), "token": TOKEN,
            "status": if ready { "valid" } else { "pending" }
        })
    };
    let mut response = match path {
        "/directory" => Json(json!({
            "newNonce": url("/nonce"), "newAccount": url("/account"), "newOrder": url("/new-order")
        }))
        .into_response(),
        "/nonce" => StatusCode::OK.into_response(),
        "/account" => {
            let jws: Value = serde_json::from_slice(&bytes).unwrap();
            let protected = decode(&jws, "protected");
            let jwk = &protected["jwk"];
            let thumbprint =
                json!({"crv": jwk["crv"], "kty": jwk["kty"], "x": jwk["x"], "y": jwk["y"]});
            calls.account_thumbprint = B64.encode(Sha256::digest(thumbprint.to_string()));
            assert_eq!(decode(&jws, "payload")["termsOfServiceAgreed"], true);
            (
                StatusCode::CREATED,
                [(header::LOCATION, url("/account/id"))],
                Json(json!({"status":"valid"})),
            )
                .into_response()
        }
        "/new-order" => {
            calls.orders += 1;
            if calls.fail_orders {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"detail":"fixture refusal"})),
                )
                    .into_response();
            }
            calls.checked.clear();
            calls.chain = None;
            let jws: Value = serde_json::from_slice(&bytes).unwrap();
            let identifiers = decode(&jws, "payload")["identifiers"].clone();
            let names: Vec<String> = (identifiers.as_array().unwrap().iter())
                .map(|one| one["value"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(names[0], domain(ID));
            calls.orders_for.push(names.clone());
            calls.ordered = names;
            if let Some(kind) = calls.refuse_own.filter(|_| calls.ordered.len() > 1) {
                let problem = format!("urn:ietf:params:acme:error:{kind}");
                let body = json!({ "type": problem, "detail": "fixture refusal" });
                let mut refused = (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
                (refused.headers_mut()).insert("replay-nonce", "bG9jYWwtbm9uY2U".parse().unwrap());
                return refused;
            }
            let auths: Vec<String> = (0..calls.ordered.len())
                .map(|i| url(&format!("/auth/{i}")))
                .collect();
            (
                StatusCode::CREATED,
                [(header::LOCATION, url("/order"))],
                order("pending", &auths),
            )
                .into_response()
        }
        path if numbered(path, "/auth/").is_some() => {
            let i = numbered(path, "/auth/").unwrap();
            let checked = calls.checked.contains(&i);
            Json(json!({
                "identifier": {"type": "dns", "value": ordered[i]},
                "status": if checked { "valid" } else { "pending" },
                "challenges": [challenge(i, checked)],
            }))
            .into_response()
        }
        path if numbered(path, "/challenge/").is_some() => {
            let i = numbered(path, "/challenge/").unwrap();
            let expected = B64.encode(Sha256::digest(format!(
                "{}.{}",
                TOKEN, calls.account_thumbprint
            )));
            let answers = if i == 0 { &calls.txt } else { &calls.own_txt };
            assert_eq!(*answers, BTreeSet::from([expected]));
            calls.checked.insert(i);
            Json(challenge(i, true)).into_response()
        }
        "/order" => {
            assert_eq!(calls.checked.len(), ordered.len());
            let status = match calls.chain {
                Some(_) => "valid",
                None => "ready",
            };
            order(status, &auths).into_response()
        }
        "/finalize" => {
            assert_eq!(calls.checked.len(), ordered.len());
            let jws: Value = serde_json::from_slice(&bytes).unwrap();
            let decoded = decode(&jws, "payload");
            let der = B64.decode(decoded["csr"].as_str().unwrap()).unwrap();
            let (rest, csr) = X509CertificationRequest::from_der(&der).unwrap();
            assert!(rest.is_empty());
            assert_eq!(
                csr.certification_request_info.subject_pki.raw,
                fake.leaf_key.subject_public_key_info()
            );
            let now = OffsetDateTime::now_utc();
            let mut params = CertificateParams::new(ordered.clone()).unwrap();
            let sans = csr
                .requested_extensions()
                .unwrap()
                .find_map(|extension| match extension {
                    x509_parser::extensions::ParsedExtension::SubjectAlternativeName(names) => {
                        Some(&names.general_names)
                    }
                    _ => None,
                })
                .unwrap();
            let wanted: Vec<_> = ordered.iter().map(|n| GeneralName::DNSName(n)).collect();
            assert_eq!(sans.as_slice(), wanted);
            params.not_before = now - time::Duration::minutes(5);
            let days = if calls.short { 10 } else { 90 };
            params.not_after = now + time::Duration::days(days);
            params.serial_number = Some((calls.orders as u64).into());
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            let chain = params
                .signed_by(&fake.leaf_key, &fake.issuer)
                .unwrap()
                .pem();
            calls.chain = Some(chain);
            order("valid", &auths).into_response()
        }
        "/certificate" => Response::new(Body::from(calls.chain.clone().unwrap())),
        other => panic!("Unexpected local CA request {other}"),
    };
    response
        .headers_mut()
        .insert("replay-nonce", "bG9jYWwtbm9uY2U".parse().unwrap());
    response
}

pub(super) fn verify_name_request(
    parts: &axum::http::request::Parts,
    body: &Bytes,
    key: &[u8],
) -> bool {
    let timestamp = parts.headers["x-sw-timestamp"].to_str().unwrap();
    assert!((now() - timestamp.parse::<i64>().unwrap()).abs() < 5);
    let hash = B64.encode(Sha256::digest(body));
    let message = format!(
        "{}\n{}\n{timestamp}\n{hash}",
        parts.method,
        parts.uri.path()
    );
    let signature = B64
        .decode(parts.headers["x-sw-signature"].as_bytes())
        .unwrap();
    let provider = crate::tls::provider();
    let mapping = provider
        .signature_verification_algorithms
        .mapping
        .iter()
        .find(|(scheme, _)| *scheme == SignatureScheme::ED25519)
        .unwrap();
    mapping.1[0]
        .verify_signature(key, message.as_bytes(), &signature)
        .is_ok()
}

async fn until(mut condition: impl FnMut() -> bool) {
    timeout(Duration::from_secs(6), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct MappingRequest {
    internal: u16,
    external: u16,
    lifetime: u32,
}

/// Answers a NAT-PMP public address request (opcode 0) as a router that speaks NAT-PMP does; false for anything else.
async fn answer_address_request(
    udp: &tokio::net::UdpSocket,
    request: &[u8],
    source: SocketAddr,
) -> bool {
    if request != [0, 0] {
        return false;
    }
    let reply = [0, 128, 0, 0, 0, 0, 0, 1, 203, 0, 113, 7];
    udp.send_to(&reply, source).await.unwrap();
    true
}

async fn fake_pmp(
    assigned: u16,
    refuse: bool,
) -> (
    std::net::SocketAddrV4,
    Arc<Mutex<Vec<MappingRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    fake_pmp_with_removal(assigned, refuse, None).await
}

async fn fake_pmp_with_removal(
    assigned: u16,
    refuse: bool,
    acknowledge_removal: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> (
    std::net::SocketAddrV4,
    Arc<Mutex<Vec<MappingRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(address) = udp.local_addr().unwrap() else {
        unreachable!()
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let task = tokio::spawn(async move {
        loop {
            let mut request = [0; 12];
            let (length, source) = udp.recv_from(&mut request).await.unwrap();
            if answer_address_request(&udp, &request[..length], source).await {
                continue;
            }
            assert_eq!(length, request.len());
            assert_eq!(request[..4], [0, 2, 0, 0]);
            let internal = u16::from_be_bytes([request[4], request[5]]);
            let external = u16::from_be_bytes([request[6], request[7]]);
            assert_ne!(internal, 8765);
            assert_ne!(external, 8765);
            let lifetime = u32::from_be_bytes(request[8..].try_into().unwrap());
            let grant: u32 = {
                let mut log = log.lock().unwrap();
                let grant = if lifetime == 0 {
                    0
                } else if log.is_empty() {
                    120
                } else {
                    10_000
                };
                log.push(MappingRequest {
                    internal,
                    external,
                    lifetime,
                });
                grant
            };
            if lifetime == 0
                && acknowledge_removal
                    .as_ref()
                    .is_some_and(|ack| !ack.load(std::sync::atomic::Ordering::SeqCst))
            {
                continue;
            }
            let result = if refuse { 4 } else { 0 };
            let mut reply = [0, 130, 0, result, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
            reply[8..10].copy_from_slice(&internal.to_be_bytes());
            reply[10..12].copy_from_slice(&assigned.to_be_bytes());
            reply[12..].copy_from_slice(&grant.to_be_bytes());
            udp.send_to(&reply, source).await.unwrap();
        }
    });
    (address, calls, task)
}

async fn fake_service(
    leaf_key: KeyPair,
) -> (String, String, Arc<Fake>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_origin = format!("http://{}", listener.local_addr().unwrap());
    let issuer_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_pem = ca.self_signed(&issuer_key).unwrap().pem();
    let service = Arc::new(Fake {
        origin: fake_origin.clone(),
        issuer: Issuer::new(ca, issuer_key),
        leaf_key,
        inner: Mutex::new(Calls::default()),
    });
    let app = Router::new().fallback(fake).with_state(service.clone());
    let fake_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fake_origin, ca_pem, service, fake_task)
}

#[tokio::test]
async fn startup_republishes_the_name_and_replaces_a_certificate_for_the_previous_domain() {
    assert_eq!(
        Settings::default().endpoints().unwrap().0.as_str(),
        "https://names.spywake.com/",
    );
    let dir = tempfile::tempdir().unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let previous_host = format!("{ID}.previous.example");
    let mut params = CertificateParams::new(vec![previous_host.clone()]).unwrap();
    params.not_before = OffsetDateTime::now_utc() - time::Duration::minutes(5);
    params.not_after = OffsetDateTime::now_utc() + time::Duration::days(90);
    let previous = params.self_signed(&leaf_key).unwrap();
    private_save(
        &dir.path().join("names-cert-key.json"),
        &leaf_key.serialize_pem(),
    )
    .unwrap();

    let (origin, _, service, service_task) = fake_service(leaf_key).await;
    let base = Url::parse(&origin).unwrap();
    let directory = base.join("/directory").unwrap();
    let client = name_client().unwrap();
    let names = names::Names::open(&client, &base, dir.path(), false).unwrap();
    let id = names
        .register(&names::Code::generate().unwrap())
        .await
        .unwrap();
    let sequence = 5;
    names.public(&id, sequence).await.unwrap();

    let port = 8443;
    let settings = Settings {
        enabled: true,
        outside_enabled: true,
        external_port: port,
        dns_sequence: sequence,
        id: Some(id.clone()),
        name_service_url: Some(base),
        acme_test_directory_url: Some(directory.clone()),
        ..Settings::default()
    };
    private_save(&dir.path().join("remote-access.json"), &settings).unwrap();
    let chain_path = dir.path().join("names-cert-chain.json");
    private_save(
        &chain_path,
        &Chain {
            id: id.clone(),
            directory,
            pem: previous.pem(),
            own: None,
        },
    )
    .unwrap();

    let remote = load_handoff(dir.path());
    let (gateway, _, router_task) = fake_pmp(port, false).await;
    *remote.test_network.lock().unwrap() = Some(router::Network {
        lan: Ipv4Addr::LOCALHOST,
        natpmp: Some(gateway),
        ssdp: None,
        gateway: Some(Ipv4Addr::LOCALHOST),
    });
    let host = domain(&id);
    let url = format!("https://{host}:{port}/");
    let status = remote.status().unwrap();
    assert_eq!(status.url.as_deref(), Some(url.as_str()));
    assert_eq!(status.certificate, RemoteCertificate::Pending);
    assert_eq!(status.name_health, Some(NameHealth::SettingUp));
    assert_eq!(status.expires_us, None);
    assert!(status.outside.unwrap().url.is_none());
    assert!(remote.certificate_for(&host).is_none());
    assert!(remote.certificate_for(&previous_host).is_none());
    assert!(remote.published_connection().is_none());

    let running = remote.clone();
    let task = tokio::spawn(async move { tokio::join!(running.run(), running.run_outside()) });
    until(|| remote.status().unwrap().name_health == Some(NameHealth::Working)).await;
    let status = remote.status().unwrap();
    assert_eq!(status.certificate, RemoteCertificate::Ready);
    assert!(status.expires_us.is_some());
    assert_eq!(status.outside.unwrap().url.as_deref(), Some(url.as_str()));
    assert_eq!(remote.published_connection().unwrap().host, host);
    let certificate = remote.certificate_for(&host).unwrap();
    assert_ne!(&certificate.cert[0], previous.der());
    assert!(remote.certificate_for(&previous_host).is_none());
    let stored: Chain = private_load(&chain_path).unwrap();
    assert_ne!(stored.pem, previous.pem());
    {
        let calls = service.inner.lock().unwrap();
        assert_eq!(calls.orders, 1);
        assert_eq!(calls.registrations, 1);
        assert!(calls.public_updates >= 2);
        assert!(calls.dns_sequence > sequence);
    }

    task.abort();
    router_task.abort();
    service_task.abort();
    let _ = tokio::join!(task, router_task, service_task);
}

#[tokio::test]
async fn remote_name_is_opt_in_and_serves_a_dns01_certificate_at_the_browser_origin() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    private_save(
        &dir.path().join("names-cert-key.json"),
        &leaf_key.serialize_pem(),
    )
    .unwrap();
    let (fake_origin, ca_pem, service, fake_task) = fake_service(leaf_key).await;
    let settings = Settings {
        name_service_url: Some(Url::parse(&fake_origin).unwrap()),
        acme_test_directory_url: Some(Url::parse(&format!("{fake_origin}/directory")).unwrap()),
        ..Settings::default()
    };
    private_save(&dir.path().join("remote-access.json"), &settings).unwrap();
    let primary_key = KeyPair::generate().unwrap();
    let local_pem = CertificateParams::new(vec![LAN.to_owned(), "127.0.0.1".to_owned()])
        .unwrap()
        .self_signed(&primary_key)
        .unwrap()
        .pem();
    fs::write(dir.path().join("tls-chain.pem"), &local_pem).unwrap();
    let key_path = dir.path().join("tls-key.pem");
    fs::write(&key_path, primary_key.serialize_pem()).unwrap();
    fs::set_permissions(key_path, fs::Permissions::from_mode(0o600)).unwrap();
    let socket = dir.path().join("control.sock");
    let server = Arc::new(
        Server::bind(
            dir.path(),
            &socket,
            "0.0.0.0:0".parse().unwrap(),
            Some(&format!("https://{LAN}")),
        )
        .await
        .unwrap(),
    );
    let remote = server.remote_for_test();
    let address = SocketAddr::from(([127, 0, 0, 1], remote.listen.port()));
    let listen = remote.listen;
    assert_ne!(address.port(), 8765);
    let name = domain(ID);
    let former_home = format!("home.{name}");
    let given = format!("https://{LAN}:{}", address.port());
    // Our configured origin includes an explicit port, like a LAN installation.
    drop(server);
    let server = Arc::new(
        Server::bind(dir.path(), &socket, listen, Some(&given))
            .await
            .unwrap(),
    );
    let remote = server.remote_for_test();
    *remote.test_addresses.lock().unwrap() = Some(vec![LAN_IP.parse().unwrap()]);
    *remote.test_public_root.lock().unwrap() =
        Some(reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap());
    let forward = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let assigned = forward.local_addr().unwrap().port();
    assert_ne!(assigned, 8765);
    let (gateway, mappings, router) = fake_pmp(assigned, false).await;
    let relay = tokio::spawn(async move {
        while let Ok((mut inbound, _)) = forward.accept().await {
            tokio::spawn(async move {
                let mut upstream = tokio::net::TcpStream::connect(address).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut upstream).await;
            });
        }
    });
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let network = router::Network {
        lan: std::net::Ipv4Addr::LOCALHOST,
        natpmp: Some(gateway),
        ssdp: Some(udp.local_addr().unwrap().to_string().parse().unwrap()),
        gateway: Some(std::net::Ipv4Addr::LOCALHOST),
    };
    *remote.test_network.lock().unwrap() = Some(network);
    let task = tokio::spawn(server.clone().run(Router::new()));

    let local = |method, path| local_request(dir.path(), &socket, method, path, vec![]);
    let disabled: RemoteAccess =
        serde_json::from_slice(&local(Method::GET, "/v0/remote-access").await.unwrap()).unwrap();
    assert!(!disabled.enabled);
    assert!(!disabled.outside.unwrap().enabled);
    assert!(mappings.lock().unwrap().is_empty());
    assert_eq!(service.inner.lock().unwrap().registrations, 0);

    let client = reqwest::Client::builder()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap())
        .add_root_certificate(reqwest::Certificate::from_pem(local_pem.as_bytes()).unwrap())
        .resolve(LAN, address)
        .resolve(&former_home, address)
        .resolve(&name, address)
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let bootstrap: Value =
        serde_json::from_slice(&local(Method::POST, "/local/bootstrap").await.unwrap()).unwrap();
    let admin = redeem(
        &client,
        &given,
        &bootstrap["invitation"]["payload"]["code"],
        "bearer",
    )
    .await;
    let admin: Value = serde_json::from_slice(&admin.bytes().await.unwrap()).unwrap();
    let owner = admin["item"]["value"]["user_id"].clone();
    let admin = admin["token"].as_str().unwrap();
    let test_outside = || {
        client
            .post(format!("{given}/v0/remote-access/test"))
            .timeout(Duration::from_secs(8))
            .bearer_auth(admin)
            .header(header::ORIGIN, &given)
            .send()
    };
    assert_eq!(test_outside().await.unwrap().status(), StatusCode::CONFLICT);
    let update = |origin: &str, enabled: bool, version: u64| {
        client
            .put(format!("{origin}/v0/remote-access"))
            .bearer_auth(admin)
            .header(header::ORIGIN, origin)
            .header(header::IF_MATCH, format!("\"{version}\""))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "enabled": enabled }).to_string())
            .send()
    };
    let enabled = update(&given, true, 1).await.unwrap();
    assert_eq!(enabled.status(), StatusCode::OK);
    assert_eq!(enabled.headers()["x-resource-version"], "2");
    assert_eq!(
        update(&given, false, 1).await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );
    until(|| remote.status().unwrap().name_health == Some(sw_api::NameHealth::Working)).await;

    let recovery = |replace: bool| {
        client
            .post(format!("{given}/v0/remote-access/recovery-code"))
            .bearer_auth(admin)
            .header(header::ORIGIN, &given)
            .header(header::IF_MATCH, "\"2\"")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "replace": replace }).to_string())
            .send()
    };
    let code = recovery(false).await.unwrap();
    assert_eq!(code.status(), StatusCode::OK);
    assert_eq!(code.headers()[header::CACHE_CONTROL], "no-store");
    let original: Value = serde_json::from_slice(&code.bytes().await.unwrap()).unwrap();
    assert_eq!(
        recovery(false).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let code = recovery(true).await.unwrap();
    assert_eq!(code.status(), StatusCode::OK);
    assert_eq!(code.headers()["x-resource-version"], "3");
    let replacement: Value = serde_json::from_slice(&code.bytes().await.unwrap()).unwrap();
    assert_ne!(original["code"], replacement["code"]);
    let code = replacement["code"].as_str().unwrap();
    let response = client
        .get(format!("{given}/v0/remote-access"))
        .bearer_auth(admin)
        .send()
        .await
        .unwrap();
    let status = response.text().await.unwrap();
    assert!(!status.contains(code));
    assert!(!status.contains(original["code"].as_str().unwrap()));

    let named = format!("https://{name}:{}", address.port());
    assert_eq!(remote.status().unwrap().url, Some(format!("{named}/")));
    assert_eq!(remote.status().unwrap().lan_addresses_reported, Some(true));
    let resolve = || client.get(format!("{fake_origin}/resolve/{name}")).send();
    let answers: Vec<IpAddr> =
        serde_json::from_slice(&resolve().await.unwrap().bytes().await.unwrap()).unwrap();
    assert_eq!(answers, vec![LAN_IP.parse::<IpAddr>().unwrap()]);
    assert!(service.inner.lock().unwrap().address_updates >= 1);
    assert!(service.inner.lock().unwrap().txt.is_empty());
    // The email follows the server's current name even when requested at the configured origin.
    let (mail_tx, mut mail) = tokio::sync::mpsc::unbounded_channel();
    server.set_account_sign_in(
        Arc::new(move |_, email| {
            let mail_tx = mail_tx.clone();
            Box::pin(async move {
                mail_tx
                    .send(email)
                    .map_err(|_| sw_control::Error::Unavailable)
            })
        }),
        |_| false,
    );
    let person = uuid::Uuid::new_v4();
    let channel = uuid::Uuid::new_v4();
    let put = |path: String, body: Value| {
        client
            .put(format!("{given}{path}"))
            .bearer_auth(admin)
            .header(header::ORIGIN, &given)
            .header(header::IF_NONE_MATCH, "*")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
    };
    assert_eq!(put(format!("/v0/users/{person}"), json!({
        "name": "Household member", "role": "viewer", "grants": [], "email": "person@example.test",
    })).await.unwrap().status(), StatusCode::CREATED);
    assert_eq!(put(format!("/v0/notification-channels/{channel}"), json!({
        "name": "Account mail", "type": "email", "settings": {
            "email": { "method": "resend", "from": "sender@example.test", "to": "unused@example.test", "api_key": "fixture" }
        }
    })).await.unwrap().status(), StatusCode::CREATED);
    assert_eq!(
        put(
            "/v0/server-settings/account-email".into(),
            json!({
                "channel_id": channel,
            })
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NO_CONTENT
    );
    let setup = client
        .post(format!("{given}/v0/users/{person}/password/setup"))
        .bearer_auth(admin)
        .header(header::ORIGIN, &given)
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), StatusCode::NO_CONTENT);
    let setup = timeout(Duration::from_secs(3), mail.recv())
        .await
        .unwrap()
        .unwrap();
    let AccountEmail::SetUpPassword { link } = setup else {
        panic!("not a setup link");
    };
    let token = link
        .strip_prefix(&format!("{named}/password/setup#"))
        .expect("setup uses the named origin");
    let password = "a fixture password";
    let complete = client
        .post(format!("{named}/v0/password/complete"))
        .header(header::ORIGIN, &named)
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({ "token": token, "password": password, "name": "New browser" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(complete.status(), StatusCode::CREATED);
    let viewer_cookie = complete.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let viewer_test = client
        .post(format!("{given}/v0/remote-access/test"))
        .header(header::COOKIE, viewer_cookie)
        .header(header::ORIGIN, &given)
        .send()
        .await
        .unwrap();
    assert_eq!(viewer_test.status(), StatusCode::FORBIDDEN);
    assert!(
        complete.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("HttpOnly")
    );
    let notice = timeout(Duration::from_secs(3), mail.recv())
        .await
        .unwrap()
        .unwrap();
    let AccountEmail::SignedIn { page, .. } = notice else {
        panic!("not a sign-in notice");
    };
    // The button goes by the server's name, not by the number it was signed in to at home.
    assert_eq!(page, Some(format!("{named}/settings/account")));
    let named_key = remote.certificate_for(&name).unwrap();
    assert!(remote.certificate_for(&former_home).is_none());
    assert!(remote.origin_for(&former_home).is_none());
    assert!(
        client
            .get(format!(
                "https://{former_home}:{}/v0/session",
                address.port()
            ))
            .send()
            .await
            .is_err()
    );
    assert!(remote.certificate_for(&format!("nested.{name}")).is_none());
    assert!(remote.certificate_for("127.0.0.1").is_none());

    let invitation: Value =
        serde_json::from_slice(&local(Method::POST, "/local/invite").await.unwrap()).unwrap();
    let reply = redeem(
        &client,
        &named,
        &invitation["invitation"]["payload"]["code"],
        "cookie",
    )
    .await;
    for (path, body) in [
        (
            "/v0/password/forgot",
            json!({ "email": "nobody@example.invalid" }),
        ),
        (
            "/v0/sign-in",
            json!({ "email": "nobody@example.invalid", "password": "not the password", "name": "Named", "delivery": "cookie" }),
        ),
    ] {
        let answer = client
            .post(format!("{named}{path}"))
            .header(header::ORIGIN, &named)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_ne!(
            answer.status(),
            StatusCode::FORBIDDEN,
            "{path} on the named origin"
        );
    }
    let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("; Secure; HttpOnly; SameSite=Strict;"));
    assert!(!cookie.contains("Domain="));
    let cookie = cookie.split(';').next().unwrap();
    let session = |host: &str| {
        client
            .get(format!("{named}/v0/session"))
            .header(header::HOST, host)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, &named)
            .send()
    };
    assert_eq!(
        session(&format!("{name}:{}", address.port()))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        session(&former_home).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{given}/v0/session"))
            .bearer_auth(admin)
            .header(header::ORIGIN, &named)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{given}/v0/session"))
            .bearer_auth(admin)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .get(format!("https://{address}/v0/session"))
            .bearer_auth(admin)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let pairing = client
        .post(format!("{named}/v0/pairings"))
        .header(header::ORIGIN, &named)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", uuid::Uuid::new_v4().to_string())
        .body(json!({ "user_id": owner }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(pairing.status(), StatusCode::CREATED);
    let pairing: Value = serde_json::from_slice(&pairing.bytes().await.unwrap()).unwrap();
    let pin = crate::tls::spki(&named_key).unwrap();
    for origin in [&given, &named] {
        let descriptor: sw_api::ConnectionDescriptor = serde_json::from_slice(
            &client
                .get(format!("{origin}/v0/connection"))
                .bearer_auth(admin)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .bytes()
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(descriptor.direct_origin, given);
        assert_eq!(
            json!(descriptor.direct_spki_sha256),
            json!([bootstrap["invitation"]["payload"]["spki_sha256"]])
        );
        let route = descriptor.named.unwrap();
        assert_eq!(
            (route.host, route.port, route.spki_sha256),
            (name.clone(), address.port(), pin.clone())
        );
    }
    assert_eq!(pairing["payload"]["origin"], named);
    assert_eq!(pairing["payload"]["spki_sha256"], json!(pin));
    assert_ne!(
        bootstrap["invitation"]["payload"]["spki_sha256"],
        json!(pin)
    );

    // Turn on outside access and use the apex with the name's trusted certificate.
    let public = client
        .put(format!("{given}/v0/remote-access"))
        .bearer_auth(admin)
        .header(header::ORIGIN, &given)
        .header(header::IF_MATCH, "\"3\"")
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({ "outside_enabled": true, "external_port": address.port() }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(public.status(), StatusCode::OK);
    until(|| {
        remote
            .status()
            .unwrap()
            .outside
            .unwrap()
            .public_address
            .is_some()
    })
    .await;
    let last_test =
        || serde_json::to_value(remote.status().unwrap()).unwrap()["outside"]["last_test"].clone();
    until(|| last_test()["result"] == "ok").await;
    assert_eq!(
        serde_json::to_value(remote.status().unwrap()).unwrap()["name_health"],
        "working"
    );
    let published = remote.state().outside.published.take();
    let pending = test_outside().await.unwrap();
    assert_eq!(pending.status(), StatusCode::CONFLICT);
    assert!(
        pending
            .text()
            .await
            .unwrap()
            .contains("Publishing the public address…")
    );
    assert!(remote.status().unwrap().outside.unwrap().url.is_none());
    remote.state().outside.published = published;
    let outside = remote.status().unwrap().outside.unwrap();
    assert_eq!(outside.mapping, sw_api::OutsideMapping::NatPmp);
    assert_eq!(outside.public_address.as_deref(), Some("127.0.×.×"));
    assert_eq!(outside.mapped_port, Some(assigned));
    assert!(service.inner.lock().unwrap().public_enabled);
    assert_eq!(
        *mappings.lock().unwrap(),
        [MappingRequest {
            internal: address.port(),
            external: address.port(),
            lifetime: 7200,
        }]
    );
    let apex = format!("https://{}:{assigned}", domain(ID));
    assert_eq!(outside.url, Some(format!("{apex}/")));
    let tested = test_outside().await.unwrap();
    assert_eq!(tested.status(), StatusCode::OK);
    let result: Value = serde_json::from_str(&tested.text().await.unwrap()).unwrap();
    assert_eq!(result["result"], "ok");
    let tested_at = last_test()["at_us"].as_i64().unwrap();
    let echo_path = "/v0/remote-access/echo/0123456789abcdef0123456789abcdef";
    let configured_echo = client
        .get(format!("{given}{echo_path}"))
        .send()
        .await
        .unwrap();
    assert_eq!(configured_echo.status(), StatusCode::NOT_FOUND);
    let echo = client
        .get(format!("{apex}{echo_path}"))
        .send()
        .await
        .unwrap();
    assert_eq!(echo.status(), StatusCode::OK);
    assert_eq!(echo.headers()[header::CACHE_CONTROL], "no-store");
    let reply = client
        .get(format!("{apex}/v0/remote-access"))
        .bearer_auth(admin)
        .header(header::ORIGIN, &apex)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let login = client.post(format!("{apex}/v0/sign-in"))
        .header(header::ORIGIN, &apex).header(header::CONTENT_TYPE, "application/json").body(json!({
            "email": "person@example.test", "password": password, "name": "Phone", "delivery": "cookie",
        }).to_string()).send().await.unwrap();
    assert_eq!(login.status(), StatusCode::ACCEPTED);
    assert!(!login.headers().contains_key(header::SET_COOKIE));
    let emailed = timeout(Duration::from_secs(3), mail.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(emailed, AccountEmail::SignInCode { .. }));
    let setup = client
        .post(format!("{given}/v0/users/{person}/password/setup"))
        .bearer_auth(admin)
        .header(header::ORIGIN, &given)
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), StatusCode::NO_CONTENT);
    let setup = timeout(Duration::from_secs(3), mail.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        setup,
        AccountEmail::SetUpPassword { link } if link.starts_with(&format!("{apex}/password/setup#"))
    ));

    let forgot = client
        .post(format!("{apex}/v0/password/forgot"))
        .header(header::ORIGIN, &apex)
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({ "email": "person@example.test" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(forgot.status(), StatusCode::ACCEPTED);
    let reset = timeout(Duration::from_secs(3), mail.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        reset,
        AccountEmail::ResetPassword { link } if link.starts_with(&format!("{apex}/password/reset#"))
    ));

    let wrong_origin = client
        .get(format!("{apex}/v0/remote-access"))
        .bearer_auth(admin)
        .header(header::ORIGIN, &named)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    until(|| service.inner.lock().unwrap().public_updates == 2).await;
    assert_eq!(
        mappings.lock().unwrap()[1],
        MappingRequest {
            internal: address.port(),
            external: assigned,
            lifetime: 7200,
        }
    );
    let check = client
        .post(format!("{given}/v0/remote-access/check"))
        .bearer_auth(admin)
        .header(header::ORIGIN, &given)
        .header(header::IF_MATCH, "\"4\"")
        .send()
        .await
        .unwrap();
    assert_eq!(check.status(), StatusCode::NOT_FOUND);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3601)).await;
    tokio::time::resume();
    until(|| service.inner.lock().unwrap().public_updates == 3).await;
    assert_eq!(mappings.lock().unwrap().len(), 2);
    assert_eq!(service.inner.lock().unwrap().public_updates, 3);

    let ack = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (new_gateway, new_mappings, new_router) =
        fake_pmp_with_removal(assigned, false, Some(ack.clone())).await;
    *remote.test_network.lock().unwrap() = Some(router::Network {
        natpmp: Some(new_gateway),
        ..network
    });
    remote.outside_wake.notify_one();
    until(|| service.inner.lock().unwrap().public_updates == 4).await;
    assert_eq!(mappings.lock().unwrap().last().unwrap().lifetime, 0);
    assert_eq!(new_mappings.lock().unwrap()[0].external, address.port());

    until(|| {
        last_test()["at_us"]
            .as_i64()
            .is_some_and(|at| at > tested_at)
    })
    .await;
    assert_eq!(last_test()["result"], "ok");
    // Send the test to a closed loopback port, then a different server with a trusted certificate.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    assert_ne!(closed_port, 8765);
    remote.state().outside.port = Some(closed_port);
    drop(closed);
    let check_result = |expected: &'static str| async move {
        let response = test_outside().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let result: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(result["result"], expected);
    };
    check_result("refused").await;

    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_port = silent.local_addr().unwrap().port();
    assert_ne!(silent_port, 8765);
    remote.state().outside.port = Some(silent_port);
    check_result("timed_out").await;
    drop(silent);

    let wrong = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wrong_port = wrong.local_addr().unwrap().port();
    assert_ne!(wrong_port, 8765);
    remote.state().outside.port = Some(wrong_port);
    let wrong_key = KeyPair::generate().unwrap();
    let wrong_cert = CertificateParams::new(vec![domain(ID)])
        .unwrap()
        .signed_by(&wrong_key, &service.issuer)
        .unwrap();
    let config =
        tokio_rustls::rustls::ServerConfig::builder_with_provider(Arc::new(crate::tls::provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![wrong_cert.der().clone()],
                PrivatePkcs8KeyDer::from(wrong_key.serialize_der()).into(),
            )
            .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let limited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limit_reply = limited.clone();
    let wrong_task = tokio::spawn(async move {
        while let Ok((stream, _)) = wrong.accept().await {
            if let Ok(stream) = acceptor.accept(stream).await {
                let limited = limit_reply.load(std::sync::atomic::Ordering::SeqCst);
                let app = Router::new().fallback(move || async move {
                    if limited {
                        StatusCode::TOO_MANY_REQUESTS.into_response()
                    } else {
                        Json(json!({ "proof": B64.encode([0;32]) })).into_response()
                    }
                });
                let service = hyper_util::service::TowerToHyperService::new(app);
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await;
            }
        }
    });
    check_result("other_server").await;
    let before_limit = last_test();
    limited.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        test_outside().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(last_test(), before_limit);
    limited.store(false, std::sync::atomic::Ordering::SeqCst);
    let trusted = remote.test_public_root.lock().unwrap().take();
    check_result("certificate").await;
    *remote.test_public_root.lock().unwrap() = trusted;
    wrong_task.abort();
    remote.state().outside.port = Some(assigned);
    // Admission and refusal must both answer while the control writer is held.
    let writer = server.shared().control.clone().lock_owned().await;
    let echo = || async {
        timeout(
            Duration::from_millis(500),
            client.get(format!("{apex}{echo_path}")).send(),
        )
        .await
        .expect("echo waited for the control writer")
        .unwrap()
        .status()
    };
    // Start with a fresh window after the other probe cases.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    for _ in 0..10 {
        assert_eq!(echo().await, StatusCode::OK);
    }
    assert_eq!(echo().await, StatusCode::TOO_MANY_REQUESTS);
    drop(writer);

    remote.state().certificate.as_mut().unwrap().expires = now() + RENEW_BEFORE - 1;
    remote.changed.send_replace(());
    until(|| {
        remote
            .certificate_for(&name)
            .is_some_and(|key| key.cert != named_key.cert)
    })
    .await;
    let named_key = remote.certificate_for(&name).unwrap();
    assert_eq!(crate::tls::spki(&named_key).unwrap(), pin);

    // Force the renewal window and a CA failure. The in-use key remains available until expiry.
    service.inner.lock().unwrap().fail_orders = true;
    let expires = remote.state().certificate.as_ref().unwrap().expires;
    remote.state().certificate.as_mut().unwrap().expires = now() + RENEW_BEFORE - 1;
    remote.changed.send_replace(());
    until(|| remote.status().unwrap().certificate == RemoteCertificate::RenewalFailed).await;
    assert!(Arc::ptr_eq(
        &named_key,
        &remote.certificate_for(&name).unwrap()
    ));
    {
        let mut state = remote.state();
        state.certificate.as_mut().unwrap().expires = now() - 1;
        state.dns_publish_failed = true;
    }
    assert_eq!(
        remote.status().unwrap().name_health,
        Some(sw_api::NameHealth::CertificateExpired)
    );
    assert_eq!(
        remote.status().unwrap().certificate,
        RemoteCertificate::Expired
    );
    assert!(remote.certificate_for(&name).is_none());
    {
        let mut state = remote.state();
        state.certificate.as_mut().unwrap().expires = expires;
        state.dns_publish_failed = false;
    }

    service.inner.lock().unwrap().lose_clear_reply = true;
    assert_eq!(
        update(&given, false, 4).await.unwrap().status(),
        StatusCode::OK
    );
    until(|| service.inner.lock().unwrap().clears == 1).await;
    let warning = || {
        serde_json::to_value(remote.status().unwrap().outside.unwrap()).unwrap()["cleanup_warning"]
            .clone()
    };
    until(|| !warning().is_null()).await;
    assert_eq!(
        warning(),
        "Couldn't remove the router port; your router drops it within 2 hours"
    );
    let attempts = new_mappings.lock().unwrap().len();
    ack.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(new_mappings.lock().unwrap().last().unwrap().lifetime, 0);
    assert!(!service.inner.lock().unwrap().public_enabled);
    drop(remote.outside_upkeep.lock().await);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    until(|| service.inner.lock().unwrap().clears >= 2).await;
    drop(remote.outside_upkeep.lock().await);
    tokio::time::pause();
    tokio::time::advance(POLL + Duration::from_secs(1)).await;
    tokio::time::resume();
    until(|| !remote.status().unwrap().cleanup_pending).await;
    assert!(new_mappings.lock().unwrap().len() > attempts);
    assert!(warning().is_null());
    let after_clear = service.inner.lock().unwrap().address_updates;
    assert!(remote.certificate_for(&name).is_none());
    assert_eq!(remote.state().settings.id.as_deref(), Some(ID));
    assert_eq!(
        update(&given, true, 5).await.unwrap().status(),
        StatusCode::OK
    );
    until(|| service.inner.lock().unwrap().address_updates > after_clear).await;
    assert_eq!(
        remote.status().unwrap().certificate,
        RemoteCertificate::Ready
    );
    assert_eq!(service.inner.lock().unwrap().registrations, 1);
    assert_eq!(service.inner.lock().unwrap().orders, 3);
    assert_eq!(service.inner.lock().unwrap().addresses, answers);
    // The hourly refresh restores a missing record.
    service.inner.lock().unwrap().addresses.clear();
    let addresses = service.inner.lock().unwrap().address_updates;
    tokio::time::sleep(Duration::from_millis(30)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3601)).await;
    tokio::time::resume();
    until(|| service.inner.lock().unwrap().address_updates > addresses).await;
    assert_eq!(service.inner.lock().unwrap().addresses, answers);
    let (refused, refusals, refusing_router) = fake_pmp(0, true).await;
    *remote.test_network.lock().unwrap() = Some(router::Network {
        natpmp: Some(refused),
        ..network
    });
    let manual = remote
        .configure(
            PutRemoteAccess {
                outside_enabled: Some(true),
                ..Default::default()
            },
            Condition::Match(6),
        )
        .unwrap();
    assert!(manual.outside.unwrap().enabled);
    until(|| {
        remote
            .status()
            .unwrap()
            .outside
            .unwrap()
            .public_address
            .is_some()
    })
    .await;
    let manual = remote.status().unwrap().outside.unwrap();
    assert_eq!(manual.mapping, sw_api::OutsideMapping::Manual);
    assert_eq!(manual.mapped_port, None);
    assert_eq!(remote.password_origin(&given), given);
    assert_eq!(manual.forward_to, Some(address.to_string()));
    assert!(service.inner.lock().unwrap().public_enabled);
    assert_eq!(refusals.lock().unwrap().len(), 1);
    until(|| last_test()["result"] == "ok").await;
    let manual_at = last_test()["at_us"].as_i64().unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(901)).await;
    tokio::time::resume();
    until(|| {
        last_test()["at_us"]
            .as_i64()
            .is_some_and(|at| at > manual_at)
    })
    .await;
    assert_eq!(last_test()["result"], "ok");

    *remote.test_network.lock().unwrap() = None;
    remote.changed.send_replace(());
    until(|| service.inner.lock().unwrap().addresses.is_empty()).await;
    assert!(
        remote
            .status()
            .unwrap()
            .outside
            .unwrap()
            .public_address
            .is_none()
    );
    *remote.test_network.lock().unwrap() = Some(router::Network {
        natpmp: Some(refused),
        ..network
    });
    remote.changed.send_replace(());
    until(|| service.inner.lock().unwrap().public_enabled).await;

    let off = remote
        .configure(
            PutRemoteAccess {
                outside_enabled: Some(false),
                ..Default::default()
            },
            Condition::Match(7),
        )
        .unwrap();
    assert_eq!(
        serde_json::to_value(off.outside.unwrap()).unwrap()["cleanup_warning"],
        "Remove the manual port forward on your router."
    );

    until(|| remote.status().unwrap().lan_addresses_reported == Some(true)).await;
    assert_eq!(service.inner.lock().unwrap().addresses, answers);
    assert!(!service.inner.lock().unwrap().public_enabled);
    assert_eq!(remote.password_origin(&given), named);
    *remote.test_addresses.lock().unwrap() = Some(vec!["169.254.1.4".parse().unwrap()]);
    remote.changed.send_replace(());
    until(|| service.inner.lock().unwrap().addresses.is_empty()).await;
    let status = remote.status().unwrap();
    assert!(status.url.is_none());
    assert!(
        status
            .unavailable_reason
            .unwrap()
            .contains("No usable LAN address")
    );
    *remote.test_addresses.lock().unwrap() = Some(vec![LAN_IP.parse().unwrap()]);
    remote.changed.send_replace(());

    let attempts = new_mappings.lock().unwrap().len();
    *remote.test_network.lock().unwrap() = Some(router::Network {
        natpmp: Some(new_gateway),
        ..network
    });
    remote
        .configure(
            PutRemoteAccess {
                outside_enabled: Some(true),
                ..Default::default()
            },
            Condition::Match(8),
        )
        .unwrap();
    until(|| new_mappings.lock().unwrap().len() > attempts).await;
    server.stop_outside_access().await;
    assert_eq!(new_mappings.lock().unwrap().last().unwrap().lifetime, 0);
    relay.abort();
    router.abort();
    new_router.abort();
    refusing_router.abort();
    task.abort();
    let _ = task.await;
    let reopened = Remote::load(dir.path(), listen, &Url::parse(&given).unwrap());
    assert_eq!(reopened.state().settings.id.as_deref(), Some(ID));
    assert_eq!(
        crate::tls::spki(&reopened.certificate_for(&name).unwrap()).unwrap(),
        pin
    );

    let fresh = tempfile::tempdir().unwrap();
    private_save(&fresh.path().join("remote-access.json"), &settings).unwrap();
    private_save(
        &fresh.path().join("names-cert-key.json"),
        &service.leaf_key.serialize_pem(),
    )
    .unwrap();
    let new = Arc::new(Remote::load(
        fresh.path(),
        listen,
        &Url::parse(&given).unwrap(),
    ));
    *new.test_addresses.lock().unwrap() = Some(vec![LAN_IP.parse().unwrap()]);
    let attempt = |code: &str| RebindRemoteName {
        name: format!("{named}/"),
        code: code.to_owned(),
    };
    // It was registered for watching from away. That key makes room, because a key stands for one installation only.
    let base = Url::parse(&fake_origin).unwrap();
    names::Names::open(&client, &base, fresh.path(), false).unwrap();
    private_save(&fresh.path().join(TUNNEL_ID), &"aaaaaaaaaa").unwrap();
    let key = || fs::read(fresh.path().join(INSTALL_KEY)).unwrap();
    let first_key = key();
    assert_eq!(new.tunnel_id().as_deref(), Some("aaaaaaaaaa"));
    assert!(matches!(
        new.rebind(
            attempt(original["code"].as_str().unwrap()),
            Condition::Match(1)
        )
        .await,
        Err(sw_control::Error::Detail {
            code: "invalid_value",
            ..
        })
    ));
    assert!(!new.status().unwrap().enabled);
    assert_eq!(new.tunnel_id(), None);
    let rebound = new
        .rebind(attempt(code), Condition::Match(1))
        .await
        .unwrap();
    assert_eq!(rebound.status.url, Some(format!("{named}/")));
    assert_ne!(rebound.code, code);
    assert_eq!(new.tunnel_id().as_deref(), Some(ID));
    assert_ne!(key(), first_key);
    assert!(!rebound.status.recovery_code_pending);
    let settings_file = fs::read_to_string(fresh.path().join("remote-access.json")).unwrap();
    assert!(!settings_file.contains(code) && !settings_file.contains(&rebound.code));
    let old_names = names::Names::open(&client, &base, dir.path(), true).unwrap();
    let new_names = names::Names::open(&client, &base, fresh.path(), true).unwrap();
    assert!(!old_names.owns(ID).await.unwrap());
    assert!(new_names.owns(ID).await.unwrap());
    let losing = tempfile::tempdir().unwrap();
    let third = names::Names::open(&client, &base, losing.path(), false).unwrap();
    assert!(matches!(
        third
            .rebind(
                ID,
                &names::Code::parse(code).unwrap(),
                &names::Code::generate().unwrap()
            )
            .await,
        Err(Fault::RecoveryCode)
    ));
    service.inner.lock().unwrap().fail_orders = false;
    let running = new.clone();
    let task = tokio::spawn(async move { tokio::join!(running.run(), running.run_outside()) });
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(15)).await;
    tokio::time::resume();
    until(|| new.status().unwrap().name_health == Some(sw_api::NameHealth::Working)).await;
    assert_eq!(service.inner.lock().unwrap().addresses, answers);
    assert_eq!(service.inner.lock().unwrap().orders, 4);
    task.abort();
    fake_task.abort();
    let _ = tokio::join!(task, fake_task);
}

#[derive(Default)]
struct HandoffFake {
    key: Mutex<Vec<u8>>,
    lose_reply: bool,
    address_write: Mutex<Option<Instant>>,
    owner_status: Mutex<Option<StatusCode>>,
    dns_failures: Mutex<std::collections::VecDeque<StatusCode>>,
    dns_attempts: Mutex<Vec<Instant>>,
    hold_rotation: Option<(tokio::sync::Notify, tokio::sync::Notify)>,
}

async fn handoff(
    dir: &Path,
    fake: Arc<HandoffFake>,
    enabled: bool,
) -> (Url, Arc<Remote>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let settings = Settings {
        name_service_url: Some(base.clone()),
        acme_test_directory_url: Some(base.join("directory").unwrap()),
        enabled,
        id: enabled.then(|| ID.to_owned()),
        ..Settings::default()
    };
    private_save(&dir.join("remote-access.json"), &settings).unwrap();
    let client = name_client().unwrap();
    if enabled {
        names::Names::open(&client, &base, dir, false).unwrap();
    }
    let remote = load_handoff(dir);
    let app = Router::new()
        .fallback(
            |State(fake): State<Arc<HandoffFake>>, request: Request| async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 2048).await.unwrap();
                let path = parts.uri.path();
                match path.rsplit('/').next().unwrap() {
                    "rebind" => {
                        let body: Value = serde_json::from_slice(&bytes).unwrap();
                        let key = B64.decode(body["public_key"].as_str().unwrap()).unwrap();
                        assert!(verify_name_request(&parts, &bytes, &key));
                        *fake.key.lock().unwrap() = key;
                        assert!(
                            !fake.lose_reply,
                            "simulate a lost reply after moving the name"
                        );
                        StatusCode::NO_CONTENT
                    }
                    "owner" => fake.owner_status.lock().unwrap().unwrap_or_else(|| {
                        if verify_name_request(&parts, &bytes, &fake.key.lock().unwrap()) {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::UNAUTHORIZED
                        }
                    }),
                    "dns" => {
                        fake.dns_attempts.lock().unwrap().push(Instant::now());
                        if let Some(status) = fake.dns_failures.lock().unwrap().pop_front() {
                            return (status, [(header::RETRY_AFTER, "2")]).into_response();
                        }
                        fake.address_write
                            .lock()
                            .unwrap()
                            .get_or_insert_with(Instant::now);
                        if fake.key.lock().unwrap().is_empty() {
                            StatusCode::UNAUTHORIZED
                        } else {
                            StatusCode::NO_CONTENT
                        }
                    }
                    "recovery" => {
                        if let Some((arrived, release)) = &fake.hold_rotation {
                            arrived.notify_one();
                            release.notified().await;
                        }
                        StatusCode::NO_CONTENT
                    }
                    "directory" => StatusCode::SERVICE_UNAVAILABLE,
                    _ => panic!("unexpected handoff fixture request: {path}"),
                }
                .into_response()
            },
        )
        .with_state(fake);
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, remote, task)
}

fn load_handoff(dir: &Path) -> Arc<Remote> {
    let remote = Remote::load(
        dir,
        "0.0.0.0:8443".parse().unwrap(),
        &Url::parse("https://lan.example").unwrap(),
    );
    *remote.test_addresses.lock().unwrap() = Some(vec![LAN_IP.parse().unwrap()]);
    Arc::new(remote)
}

fn move_name() -> RebindRemoteName {
    RebindRemoteName {
        name: ID.to_owned(),
        code: names::Code::generate().unwrap().grouped(),
    }
}

#[tokio::test]
async fn dns_retries_at_the_budget_reset_and_rechecks_after_success() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(HandoffFake {
        dns_failures: Mutex::new([StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY].into()),
        ..HandoffFake::default()
    });
    let (_, remote, service) = handoff(dir.path(), fake.clone(), true).await;
    *fake.key.lock().unwrap() = vec![1];
    let task = tokio::spawn(async move { tokio::join!(remote.run(), remote.run_outside()) });
    until(|| fake.dns_attempts.lock().unwrap().len() == 2).await;
    {
        let attempts = fake.dns_attempts.lock().unwrap();
        let delay = attempts[1] - attempts[0];
        assert!((Duration::from_secs(2)..Duration::from_secs(5)).contains(&delay));
    }
    for attempts in [3, 4] {
        tokio::time::sleep(Duration::from_millis(30)).await;
        tokio::time::pause();
        tokio::time::advance(POLL + Duration::from_secs(1)).await;
        tokio::time::resume();
        until(|| fake.dns_attempts.lock().unwrap().len() == attempts).await;
    }
    service.abort();
    task.abort();
    let _ = tokio::join!(task, service);
}

#[tokio::test]
async fn a_rebound_name_waits_before_its_first_dns_write() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(HandoffFake::default());
    let (_, remote, service) = handoff(dir.path(), fake.clone(), false).await;
    let start = Instant::now();
    remote
        .rebind(move_name(), Condition::Match(1))
        .await
        .unwrap();
    tokio::time::pause();
    let task = tokio::spawn(async move { tokio::join!(remote.run(), remote.run_outside()) });
    timeout(Duration::from_secs(20), async {
        while fake.address_write.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(fake.address_write.lock().unwrap().unwrap() - start >= Duration::from_secs(15));
    task.abort();
    service.abort();
    let _ = tokio::join!(task, service);
}

#[tokio::test]
async fn a_restart_finishes_a_move_whose_response_was_lost() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(HandoffFake {
        lose_reply: true,
        owner_status: Mutex::new(Some(StatusCode::SERVICE_UNAVAILABLE)),
        ..HandoffFake::default()
    });
    let (_, remote, service) = handoff(dir.path(), fake.clone(), false).await;
    assert!(
        remote
            .rebind(move_name(), Condition::Match(1))
            .await
            .is_err()
    );
    assert!(!remote.status().unwrap().enabled);
    let saved = fs::read_to_string(dir.path().join("remote-access.json")).unwrap();
    assert!(saved.contains(ID));
    *fake.owner_status.lock().unwrap() = None;
    let restarted = load_handoff(dir.path());
    let running = restarted.clone();
    let task = tokio::spawn(async move { tokio::join!(running.run(), running.run_outside()) });
    until(|| restarted.status().unwrap().enabled).await;
    assert!(!restarted.status().unwrap().recovery_code_pending);
    restarted
        .recovery_code(true, Condition::Match(2))
        .await
        .unwrap();
    task.abort();
    service.abort();
    let _ = tokio::join!(task, service);
}

#[tokio::test]
async fn confirmed_loss_stops_the_old_name_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(HandoffFake {
        owner_status: Mutex::new(Some(StatusCode::SERVICE_UNAVAILABLE)),
        ..HandoffFake::default()
    });
    let (_, remote, service) = handoff(dir.path(), fake.clone(), true).await;
    let running = remote.clone();
    let task = tokio::spawn(async move { tokio::join!(running.run(), running.run_outside()) });
    until(|| fake.address_write.lock().unwrap().is_some()).await;
    assert!(remote.status().unwrap().enabled);
    *fake.owner_status.lock().unwrap() = Some(StatusCode::UNAUTHORIZED);
    drop(remote.outside_upkeep.lock().await);
    tokio::time::pause();
    tokio::time::advance(POLL + Duration::from_secs(1)).await;
    tokio::time::resume();
    until(|| !remote.status().unwrap().enabled).await;
    let reopened = load_handoff(dir.path());
    let status = reopened.status().unwrap();
    assert!(!status.enabled && !status.cleanup_pending);
    assert_eq!(
        status.unavailable_reason.as_deref(),
        Some("This name moved to another server.")
    );
    assert!(
        reopened
            .set_enabled(true, Condition::Match(status.version.into()))
            .is_err()
    );
    task.abort();
    service.abort();
    let _ = tokio::join!(task, service);
}

#[tokio::test]
async fn concurrent_rotations_from_one_version_cannot_both_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let (_, remote, service) = handoff(dir.path(), Arc::new(HandoffFake::default()), true).await;
    let (one, two) = tokio::join!(
        remote.recovery_code(true, Condition::Match(1)),
        remote.recovery_code(true, Condition::Match(1)),
    );
    assert!(one.is_ok());
    assert!(matches!(two, Err(sw_control::Error::Stale(Some(2)))));
    service.abort();
    let _ = service.await;
}

#[tokio::test]
async fn rotation_keeps_the_dns_sequence_advanced_during_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(HandoffFake {
        hold_rotation: Some(Default::default()),
        ..HandoffFake::default()
    });
    let (_, remote, service) = handoff(dir.path(), fake.clone(), true).await;
    let (arrived, release) = fake.hold_rotation.as_ref().unwrap();
    let (result, ()) = tokio::join!(remote.recovery_code(true, Condition::Match(1)), async {
        timeout(Duration::from_secs(3), arrived.notified())
            .await
            .unwrap();
        assert_eq!(remote.next_dns_sequence(ID, 1).unwrap(), 1);
        release.notify_one();
    });
    assert_eq!(result.unwrap().0, 2);
    assert_eq!(load_handoff(dir.path()).state().settings.dns_sequence, 1);
    service.abort();
    let _ = service.await;
}

#[test]
fn recovery_accepts_a_bare_name() {
    assert_eq!(
        names::recovery_id(" Abcdefgh23.Spywake.Me ").as_deref(),
        Some(ID)
    );
    assert!(names::recovery_id("home.abcdefgh23.spywake.me").is_none());
}

async fn redeem(
    client: &reqwest::Client,
    origin: &str,
    code: &Value,
    delivery: &str,
) -> reqwest::Response {
    let response = client
        .post(format!("{origin}/v0/pairings/redeem"))
        .header(header::ORIGIN, origin)
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", uuid::Uuid::new_v4().to_string())
        .body(json!({ "name": "Fixture device", "delivery": delivery, "code": code }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response
}

#[test]
fn retry_backoff_doubles_and_stops_growing_at_one_hour() {
    let mut retry = Retry::default();
    let start = Instant::now();
    assert!(retry.due(start));
    for seconds in [60, 120, 240, 480, 960, 1920, 3600, 3600] {
        retry.failed(start);
        assert!(!retry.due(start + Duration::from_secs(seconds - 1)));
        assert!(retry.due(start + Duration::from_secs(seconds)));
    }
}

#[test]
fn loopback_listener_cannot_enable_remote_access() {
    let dir = tempfile::tempdir().unwrap();
    let remote = Remote::load(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &Url::parse("https://localhost").unwrap(),
    );
    let status = serde_json::to_value(remote.status().unwrap()).unwrap();
    assert!(remote.set_enabled(true, Condition::Match(1)).is_err());
    assert!(
        status["unavailable_reason"]
            .as_str()
            .unwrap()
            .contains("LAN")
    );
}

#[tokio::test]
async fn bad_remote_settings_leave_both_listeners_running_and_preserve_the_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("remote-access.json");
    private_save(&path, &json!({ "enabled": "mistake" })).unwrap();
    let original = fs::read(&path).unwrap();
    let socket = dir.path().join("control.sock");
    let server = Arc::new(
        Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
            .await
            .unwrap(),
    );
    let address = server.remote_for_test().listen;
    let task = tokio::spawn(server.run(Router::new()));
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    drop(stream);
    let body = local_request(
        dir.path(),
        &socket,
        Method::GET,
        "/v0/remote-access",
        vec![],
    )
    .await
    .unwrap();
    let status: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["enabled"], false);
    assert!(
        status["unavailable_reason"]
            .as_str()
            .unwrap()
            .contains("remote-access.json")
    );
    assert_eq!(fs::read(path).unwrap(), original);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn configured_origin_cannot_also_use_the_issued_certificate_name() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    private_save(
        &dir.path().join("remote-access.json"),
        &Settings {
            enabled: true,
            id: Some(ID.to_owned()),
            ..Settings::default()
        },
    )
    .unwrap();
    let origin = format!("https://{}", domain(ID));
    let server = Server::bind(
        dir.path(),
        &dir.path().join("control.sock"),
        "127.0.0.1:0".parse().unwrap(),
        Some(&origin),
    )
    .await
    .unwrap();
    let remote = server.remote_for_test();
    let status = serde_json::to_value(remote.status().unwrap()).unwrap();
    assert_eq!(status["enabled"], false);
    assert!(
        status["unavailable_reason"]
            .as_str()
            .unwrap()
            .contains("configured HTTPS")
    );
    assert!(remote.set_enabled(true, Condition::Match(1)).is_err());
}

#[tokio::test]
async fn a_nat_pmp_refusal_tries_upnp_and_renews_and_deletes_the_tcp_lease() {
    let (pmp, attempts, pmp_task) = fake_pmp(0, true).await;
    let (discovery, soap, discovery_task, soap_task) = fake_igd().await;
    let target = router::Target {
        network: router::Network {
            lan: std::net::Ipv4Addr::LOCALHOST,
            natpmp: Some(pmp),
            ssdp: Some(discovery),
            gateway: Some(std::net::Ipv4Addr::LOCALHOST),
        },
        internal: 42002,
        requested: 42001,
    };
    let mut lease = target.map().await.unwrap();
    assert_eq!(attempts.lock().unwrap().len(), 1);
    assert_eq!(lease.method(), sw_api::OutsideMapping::Upnp);
    assert_eq!(lease.renew_after, Duration::from_secs(3600));
    assert_eq!(lease.port, 42001);
    lease.renew().await.unwrap();
    lease.remove().await;
    assert_eq!(
        *soap.lock().unwrap(),
        ["AddPortMapping", "AddPortMapping", "DeletePortMapping"]
    );
    discovery_task.await.unwrap();
    soap_task.abort();
    pmp_task.abort();
}

async fn fake_igd() -> (
    std::net::SocketAddrV4,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
) {
    fake_igd_with(false).await
}

/// A fake IGD; `permanent_only` refuses any lease but 0 with UPnP error 725, as some routers do.
async fn fake_igd_with(
    permanent_only: bool,
) -> (
    std::net::SocketAddrV4,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
) {
    let igd = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let igd_addr = igd.local_addr().unwrap();
    let ssdp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let discovery = ssdp.local_addr().unwrap().to_string().parse().unwrap();
    let discovery_task = tokio::spawn(async move {
        let mut buf = [0; 2048];
        let (size, client) = ssdp.recv_from(&mut buf).await.unwrap();
        assert!(buf[..size].starts_with(b"M-SEARCH"));
        ssdp.send_to(
            format!("HTTP/1.1 200 OK\r\nLOCATION: http://{igd_addr}/device\r\n\r\n").as_bytes(),
            client,
        )
        .await
        .unwrap();
    });
    let soap = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/device", axum::routing::get(async || {
            "<root><device><serviceList><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/control</controlURL><SCPDURL>/schema</SCPDURL></service></serviceList></device></root>"
        }))
        .route("/schema", axum::routing::get(async || {
            let action = |name, arguments: &[&str]| {
                let args: String = arguments.iter().map(|arg| {
                    format!("<argument><name>{arg}</name><direction>in</direction></argument>")
                }).collect();
                format!("<action><name>{name}</name><argumentList>{args}</argumentList></action>")
            };
            let add = action("AddPortMapping", &[
                "NewExternalPort", "NewInternalPort", "NewInternalClient", "NewProtocol",
                "NewLeaseDuration",
            ]);
            let delete = action("DeletePortMapping", &["NewExternalPort", "NewProtocol"]);
            format!("<scpd><actionList>{add}{delete}</actionList></scpd>")
        }))
        .route("/control", axum::routing::post({
            let soap = soap.clone();
            async move |headers: axum::http::HeaderMap, body: String| {
                assert!(body.contains("<NewExternalPort>42001</NewExternalPort>"));
                assert!(body.contains("<NewProtocol>TCP</NewProtocol>"));
                let action = headers["soapaction"].to_str().unwrap().trim_matches('"').rsplit_once('#').unwrap().1;
                if action == "AddPortMapping" {
                    assert!(body.contains("<NewInternalClient>127.0.0.1</NewInternalClient>"));
                    assert!(body.contains("<NewInternalPort>42002</NewInternalPort>"));
                    let permanent = body.contains("<NewLeaseDuration>0</NewLeaseDuration>");
                    assert!(permanent || body.contains("<NewLeaseDuration>7200</NewLeaseDuration>"));
                    if permanent_only && !permanent {
                        soap.lock().unwrap().push("AddPortMapping refused".to_owned());
                        return (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\"><errorCode>725</errorCode><errorDescription>OnlyPermanentLeasesSupported</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>".to_owned(),
                        );
                    }
                }
                soap.lock().unwrap().push(action.to_owned());
                (axum::http::StatusCode::OK, format!("<Envelope><Body><{action}Response/></Body></Envelope>"))
            }
        }));
    let soap_task = tokio::spawn(async move { axum::serve(igd, app).await.unwrap() });
    (discovery, soap, discovery_task, soap_task)
}

#[tokio::test]
async fn upnp_refuses_a_control_endpoint_on_another_loopback_host() {
    let (discovery, soap, discovery_task, soap_task) = fake_igd().await;
    let target = router::Target {
        network: router::Network {
            lan: std::net::Ipv4Addr::LOCALHOST,
            natpmp: None,
            ssdp: Some(discovery),
            gateway: Some(std::net::Ipv4Addr::LOCALHOST),
        },
        internal: 42002,
        requested: 42001,
    };
    let lease = target.map_upnp("127.0.0.2".parse().unwrap()).await;
    discovery_task.await.unwrap();
    soap_task.abort();
    assert!(soap.lock().unwrap().is_empty());
    assert!(lease.is_none());
}

async fn published_fixture() -> (tempfile::TempDir, Arc<Remote>, TcpListener) {
    let dir = tempfile::tempdir().unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    assert_ne!(port, 8765);
    let remote = Arc::new(Remote::load(
        dir.path(),
        ([0, 0, 0, 0], port).into(),
        &Url::parse("https://lan.example").unwrap(),
    ));
    {
        let mut state = remote.state();
        state.settings.enabled = true;
        state.settings.outside_enabled = true;
        state.settings.id = Some(ID.into());
        state.settings.external_port = port;
        state.outside.published = Some((std::net::Ipv4Addr::LOCALHOST, "127.0.×.×".into()));
        state.outside.mapping = Some(sw_api::OutsideMapping::Manual);
    }
    (dir, remote, tcp)
}

#[tokio::test]
async fn public_probe_shares_the_connection_and_stops_when_disabled() {
    let (_dir, remote, tcp) = published_fixture().await;
    let running = |remote: Arc<Remote>| tokio::spawn(async move { remote.test_public().await });
    let first = running(remote.clone());
    let (mut stream, _) = timeout(Duration::from_secs(1), tcp.accept())
        .await
        .unwrap()
        .unwrap();
    let second = running(remote.clone());
    let another = timeout(Duration::from_millis(600), tcp.accept()).await;
    assert!(another.is_err(), "overlapping tests opened two connections");
    remote
        .configure(
            PutRemoteAccess {
                outside_enabled: Some(false),
                ..Default::default()
            },
            Condition::Match(1),
        )
        .unwrap();
    for probe in [first, second] {
        let error = timeout(Duration::from_millis(500), probe)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code(), Some("conflict"));
    }
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    timeout(Duration::from_millis(500), stream.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert!(
        remote
            .status()
            .unwrap()
            .outside
            .unwrap()
            .last_test
            .is_none()
    );
}

#[tokio::test]
async fn manual_public_probe_is_scheduled_and_stops_when_disabled() {
    let (_dir, remote, tcp) = published_fixture().await;
    let test_root = rcgen::generate_simple_self_signed(vec![domain(ID)])
        .unwrap()
        .cert
        .pem();
    *remote.test_public_root.lock().unwrap() =
        Some(reqwest::Certificate::from_pem(test_root.as_bytes()).unwrap());
    assert!(
        remote
            .next_public_test()
            .is_some_and(|due| due <= Instant::now())
    );
    drop(tcp);
    assert_eq!(
        remote.test_public().await.unwrap().result,
        sw_api::RemoteAccessTestResult::Refused
    );
    let due = remote.next_public_test().unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(899)).await;
    assert!(due > Instant::now());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(due <= Instant::now());
    remote
        .configure(
            PutRemoteAccess {
                outside_enabled: Some(false),
                ..Default::default()
            },
            Condition::Match(1),
        )
        .unwrap();
    assert!(remote.next_public_test().is_none());
    assert!(
        remote
            .status()
            .unwrap()
            .outside
            .unwrap()
            .last_test
            .is_none()
    );
}

#[tokio::test]
async fn first_name_registration_failure_reports_retrying() {
    let (_dir, remote, _tcp) = published_fixture().await;
    {
        let mut state = remote.state();
        state.settings.id = None;
        state.failed = true;
    }
    assert_eq!(
        remote.status().unwrap().name_health,
        Some(sw_api::NameHealth::RetryingRegistration)
    );
}

#[tokio::test]
async fn a_lost_nat_pmp_reply_does_not_start_upnp() {
    let (discovery, soap, discovery_task, soap_task) = fake_igd().await;
    // A bound loopback socket drops every request, simulating a router that applied the mapping but lost the reply.
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = router::Target {
        network: router::Network {
            lan: std::net::Ipv4Addr::LOCALHOST,
            natpmp: Some(silent.local_addr().unwrap().to_string().parse().unwrap()),
            ssdp: Some(discovery),
            gateway: Some(std::net::Ipv4Addr::LOCALHOST),
        },
        internal: 42002,
        requested: 42001,
    };
    let retry = tokio::spawn(async move {
        let mut attempt = 0;
        while attempt < 4 {
            let mut request = [0; 12];
            let (size, from) = silent.recv_from(&mut request).await.unwrap();
            if answer_address_request(&silent, &request[..size], from).await {
                continue;
            }
            assert_eq!(size, request.len());
            assert_eq!(request, [0, 2, 0, 0, 164, 18, 164, 17, 0, 0, 28, 32]);
            if attempt == 3 {
                let reply = [0, 130, 0, 0, 0, 0, 0, 1, 164, 18, 164, 19, 0, 0, 0, 120];
                silent.send_to(&reply, from).await.unwrap();
            }
            attempt += 1;
        }
    });
    let mut lease = target.map().await.unwrap();
    assert!(!lease.confirmed);
    let (_dir, remote, _tcp) = published_fixture().await;
    remote.state().outside.mapping = Some(sw_api::OutsideMapping::Pending);
    let outside = remote.status().unwrap().outside.unwrap();
    let probe = remote.test_public().await;
    assert!(outside.url.is_none());
    assert_eq!(probe.unwrap_err().code(), Some("conflict"));
    assert!(lease.renew().await.is_some());
    assert!(lease.confirmed);
    assert_eq!(lease.port, 42003);
    retry.await.unwrap();
    discovery_task.abort();
    soap_task.abort();
    assert!(
        soap.lock().unwrap().is_empty(),
        "UPnP received AddPortMapping after an unknown NAT-PMP outcome"
    );
}

#[tokio::test]
async fn a_gateway_without_nat_pmp_uses_upnp() {
    let (discovery, soap, discovery_task, soap_task) = fake_igd().await;
    // A gateway with no NAT-PMP never answers on its port, as an Omada router with UPnP on does.
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = router::Target {
        network: router::Network {
            lan: std::net::Ipv4Addr::LOCALHOST,
            natpmp: Some(silent.local_addr().unwrap().to_string().parse().unwrap()),
            ssdp: Some(discovery),
            gateway: Some(std::net::Ipv4Addr::LOCALHOST),
        },
        internal: 42002,
        requested: 42001,
    };
    let lease = target.map().await.unwrap();
    assert!(lease.confirmed);
    assert_eq!(lease.method(), sw_api::OutsideMapping::Upnp);
    assert!(!soap.lock().unwrap().is_empty());
    discovery_task.abort();
    soap_task.abort();
}

#[tokio::test]
async fn a_router_that_takes_only_permanent_leases_gets_one() {
    let (discovery, soap, discovery_task, soap_task) = fake_igd_with(true).await;
    let target = router::Target {
        network: router::Network {
            lan: std::net::Ipv4Addr::LOCALHOST,
            natpmp: None,
            ssdp: Some(discovery),
            gateway: Some(std::net::Ipv4Addr::LOCALHOST),
        },
        internal: 42002,
        requested: 42001,
    };
    let mut lease = target.map().await.unwrap();
    assert!(lease.confirmed);
    assert_eq!(lease.port, 42001);
    assert!(lease.renew().await.is_some());
    assert!(lease.remove().await);
    discovery_task.abort();
    soap_task.abort();
    assert_eq!(
        *soap.lock().unwrap(),
        [
            "AddPortMapping refused",
            "AddPortMapping",
            "AddPortMapping refused",
            "AddPortMapping",
            "DeletePortMapping"
        ]
    );
}

#[tokio::test]
async fn unconfirmed_removal_stops_at_lease_expiry() {
    let ack = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (gateway, requests, task) = fake_pmp_with_removal(42003, false, Some(ack)).await;
    let target = router::Target {
        network: router::Network {
            lan: std::net::Ipv4Addr::LOCALHOST,
            natpmp: Some(gateway),
            ssdp: None,
            gateway: None,
        },
        internal: 42002,
        requested: 42001,
    };
    let lease = target.map().await.unwrap();
    assert!(!lease.remove().await);
    let attempts = requests.lock().unwrap().len();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    assert!(lease.remove().await);
    assert_eq!(requests.lock().unwrap().len(), attempts);
    task.abort();
}

#[test]
fn records_use_only_the_default_ipv4_route_address() {
    let listen: IpAddr = "0.0.0.0".parse().unwrap();
    let wired: IpAddr = "10.0.0.4".parse().unwrap();
    let wifi: IpAddr = "192.168.1.6".parse().unwrap();
    assert_eq!(
        lan_on_default(listen, Some(wired)).map(IpAddr::V4),
        Some(wired)
    );
    assert_eq!(
        lan_on_default(listen, Some(wifi)).map(IpAddr::V4),
        Some(wifi)
    );
    assert!(lan_on_default(listen, Some("100.64.0.5".parse().unwrap())).is_none());
    assert!(lan_on_default(listen, Some("169.254.1.4".parse().unwrap())).is_none());
    assert!(lan_on_default(listen, None).is_none());
    assert!(lan_on_default(wifi, Some(wired)).is_none());
    assert!(lan_on_default("::".parse().unwrap(), Some(wired)).is_none());
}

#[test]
fn setup_email_uses_the_name_with_the_active_port() {
    let dir = tempfile::tempdir().unwrap();
    let origin = Url::parse("https://lan.example:42010").unwrap();
    let remote = Remote::load(dir.path(), "0.0.0.0:42010".parse().unwrap(), &origin);
    {
        let mut state = remote.state();
        state.settings.id = Some(ID.into());
        state.settings.enabled = true;
    }
    let configured = origin.as_str();
    assert_eq!(remote.password_origin(configured), configured);
    let name = domain(ID);
    let key = KeyPair::generate().unwrap();
    let pem = CertificateParams::new(vec![name.clone()])
        .unwrap()
        .self_signed(&key)
        .unwrap()
        .pem();
    let chain = Chain {
        id: ID.into(),
        directory: origin.clone(),
        pem,
        own: None,
    };
    remote.state().certificate = Some(Certificate::load(&chain, &key, false).unwrap());
    assert_eq!(remote.password_origin(configured), configured);
    let lan = LAN_IP.parse().unwrap();
    *remote.test_addresses.lock().unwrap() = Some(vec![IpAddr::V4(lan)]);
    remote.state().lan = Some(Some(lan));
    assert_eq!(
        remote.password_origin(configured),
        format!("https://{name}:42010")
    );
    *remote.test_addresses.lock().unwrap() = Some(vec!["10.0.0.3".parse().unwrap()]);
    assert_eq!(remote.password_origin(configured), configured);
    {
        let mut state = remote.state();
        state.settings.outside_enabled = true;
        state.settings.external_port = 42011;
        state.outside.port = Some(42012);
    }
    assert_eq!(remote.password_origin(configured), configured);
    {
        let mut state = remote.state();
        state.outside.published = Some(("8.1.2.3".parse().unwrap(), "8.1.×.×".into()));
        state.outside.port = None;
        state.outside.mapping = Some(sw_api::OutsideMapping::Manual);
    }
    // Forwarded by hand: the apps are told the chosen port (they weren't, 31 December), an email only once it has worked.
    let route = remote.published_connection().unwrap();
    assert_eq!((route.host, route.port), (name.clone(), 42011));
    assert_eq!(remote.password_origin(configured), configured);
    for (result, origin) in [
        (sw_api::RemoteAccessTestResult::TimedOut, configured.into()),
        (
            sw_api::RemoteAccessTestResult::Ok,
            format!("https://{name}:42011"),
        ),
    ] {
        remote.state().outside.last_test = Some(sw_api::LastRemoteAccessTest {
            result,
            at_us: 1.try_into().unwrap(),
        });
        assert_eq!(remote.password_origin(configured), origin);
    }
    // The router was asked and hasn't confirmed.
    remote.state().outside.mapping = Some(sw_api::OutsideMapping::Pending);
    assert!(remote.published_connection().is_none());
    remote.state().outside.port = Some(42012);
    let route = remote.published_connection().unwrap();
    assert_eq!((route.host, route.port), (name.clone(), 42012));
    remote.state().outside.port = Some(42013);
    assert_eq!(remote.published_connection().unwrap().port, 42013);
    remote.state().outside.port = Some(42012);
    assert_eq!(
        remote.password_origin(configured),
        format!("https://{name}:42012")
    );
    remote.state().certificate.as_mut().unwrap().expires = now() - 1;
    assert_eq!(remote.password_origin(configured), configured);
}

/// Interfaces as a Mac has them: name, flags, address, and whether it has a router.
fn interface(name: &str, tunnel: bool, address: &str, router: bool) -> netdev::Interface {
    let mut made = netdev::Interface::dummy();
    let (up, point_to_point) = (
        0x1,
        if cfg!(target_os = "macos") {
            0x10
        } else {
            0x8 | 0x10
        },
    );
    made.name = name.into();
    made.flags = if tunnel { up | point_to_point } else { up };
    made.ipv4 = vec![netdev::ipnet::Ipv4Net::new(address.parse().unwrap(), 24).unwrap()];
    made.gateway = router.then(|| {
        let mut gateway = netdev::NetworkDevice::new();
        gateway.ipv4.push("192.168.1.1".parse().unwrap());
        gateway
    });
    made
}

#[test]
fn a_vpn_never_gives_the_name_its_own_address() {
    let home: IpAddr = "192.168.1.6".parse().unwrap();
    let all = || {
        vec![
            interface("bridge100", false, "192.168.64.1", false),
            interface("utun4", true, "10.8.0.2", true),
            interface("utun5", true, "100.64.0.5", false),
            interface("en0", false, "192.168.1.6", true),
        ]
    };
    // Tailscale beside the default route, a VPN that takes all of 10.x, and an exit node.
    for default in ["192.168.1.6", "10.8.0.2", "100.64.0.5"] {
        let found = home_address(Some(default.parse().unwrap()), all);
        assert_eq!(found, Some(home), "{default}");
    }
    let away = || vec![interface("utun4", true, "10.8.0.2", true)];
    assert_eq!(home_address(Some("10.8.0.2".parse().unwrap()), away), None);
    assert_eq!(home_address(None, all), None);
}

#[test]
fn a_routers_address_is_told_from_the_homes_other_ones() {
    let all = [
        interface("bridge100", false, "192.168.64.1", false),
        interface("en0", false, "192.168.1.6", true),
    ];
    for (ip, router) in [
        ("192.168.1.1", true),
        ("192.168.1.6", false),
        ("192.168.1.2", false),
        ("192.168.64.1", false),
        ("fe80::1", false),
    ] {
        assert_eq!(a_router_has(&all, ip.parse().unwrap()), router, "{ip}");
    }
}

/// What the Mac app does on a new installation: the name goes on over the owner's socket before anybody has signed in,
/// and the owner's ticket signs a browser in there.
#[tokio::test]
async fn the_owner_can_turn_the_name_on_first_and_sign_in_there() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let key_path = dir.path().join("names-cert-key.json");
    private_save(&key_path, &leaf_key.serialize_pem()).unwrap();
    let (fake_origin, ca_pem, service, fake_task) = fake_service(leaf_key).await;
    let settings = Settings {
        name_service_url: Some(Url::parse(&fake_origin).unwrap()),
        acme_test_directory_url: Some(Url::parse(&format!("{fake_origin}/directory")).unwrap()),
        ..Settings::default()
    };
    private_save(&dir.path().join("remote-access.json"), &settings).unwrap();
    let socket = dir.path().join("control.sock");
    let listen = "0.0.0.0:0".parse().unwrap();
    let server = Server::bind(
        dir.path(),
        &socket,
        listen,
        Some("https://fixture-mac.local"),
    )
    .await
    .unwrap();
    let server = Arc::new(server);
    let remote = server.remote_for_test();
    *remote.test_addresses.lock().unwrap() = Some(vec![LAN_IP.parse().unwrap()]);
    let task = tokio::spawn(server.clone().run(Router::new()));
    let local = |method, path, body: &str| {
        local_request(dir.path(), &socket, method, path, body.as_bytes().to_vec())
    };

    local(Method::POST, "/local/bootstrap", "").await.unwrap();
    let on = local(Method::PUT, "/local/name", r#"{"enabled":true}"#)
        .await
        .unwrap();
    let on: RemoteAccess = serde_json::from_slice(&on).unwrap();
    assert!(on.enabled && !on.outside.unwrap().enabled);
    until(|| remote.published_connection().is_some()).await;
    // Nobody has seen the recovery code, so it still waits.
    assert!(remote.status().unwrap().recovery_code_pending);

    let link = local(Method::POST, "/local/sign-in-link", "")
        .await
        .unwrap();
    let link: Value = serde_json::from_slice(&link).unwrap();
    let route = remote.published_connection().unwrap();
    let named = format!("https://{}:{}", route.host, route.port);
    let response = reqwest::Client::builder()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap())
        .resolve(&route.host, SocketAddr::from(([127, 0, 0, 1], route.port)))
        .build()
        .unwrap()
        .post(format!("{named}/v0/sign-in/local-ticket"))
        .header(header::ORIGIN, &named)
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({ "ticket": link["ticket"], "name": "Fixture browser" }).to_string())
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    assert!(response.headers().contains_key(header::SET_COOKIE));

    let off = local(Method::PUT, "/local/name", r#"{"enabled":false}"#)
        .await
        .unwrap();
    assert!(
        !serde_json::from_slice::<RemoteAccess>(&off)
            .unwrap()
            .enabled
    );
    until(|| service.inner.lock().unwrap().addresses.is_empty()).await;
    task.abort();
    fake_task.abort();
}
