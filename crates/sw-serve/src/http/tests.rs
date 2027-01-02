use super::*;
use crate::{AnalysisRoutes, Server};
use axum::{
    body::Body,
    http::{HeaderMap, Method, Request, header},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr},
    os::unix::fs::PermissionsExt,
    sync::Mutex,
};
use sw_analysis_store::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, RunId, RunKind, WriteOp,
};
use sw_api::{
    Delivery, IssueKey, PutCamera, PutGrant, PutProfiles, PutUser, Redeem, Role as ApiRole,
};
use sw_control::ResourceKind;
use sw_notify::AccountEmail;
use tempfile::TempDir;
use uuid::Uuid;

mod browser_ticket;
mod import_preview;
mod modes;
mod refusals;
mod viewing;
mod visits;

const CAM_A: &str = "00000000-0000-4000-8000-00000000000a";
const CAM_B: &str = "00000000-0000-4000-8000-00000000000b";
const SEC: i64 = 1_000_000;

fn id(raw: &str) -> Id {
    Id::try_from(raw.to_owned()).unwrap()
}

fn fresh_id() -> String {
    Uuid::new_v4().hyphenated().to_string()
}

fn triangle() -> Value {
    json!([
        {"x": 0.1, "y": 0.1},
        {"x": 0.5, "y": 0.1},
        {"x": 0.3, "y": 0.5}
    ])
}

fn zone_body(camera_id: &str, name: &str) -> Value {
    json!({
        "camera_id": camera_id,
        "name": name,
        "polygon": triangle(),
        "classes": [1, 2]
    })
}

fn mask_body(camera_id: &str, name: &str, applies_to: &str) -> Value {
    json!({
        "camera_id": camera_id,
        "name": name,
        "polygon": triangle(),
        "applies_to": applies_to
    })
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    raw_body: Bytes,
    body: Value,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Every response header except `date`, which can tick between two requests.
    fn stable_headers(&self) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = self
            .headers
            .iter()
            .filter(|(k, _)| k.as_str() != "date")
            .map(|(k, v)| (k.as_str().to_owned(), v.as_bytes().to_vec()))
            .collect();
        out.sort();
        out
    }

    fn allow_set(&self) -> BTreeSet<String> {
        self.header("allow")
            .expect("Allow header present")
            .split(',')
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect()
    }
}

struct Harness {
    _dir: TempDir,
    server: Server,
    admin_token: String,
    store: Arc<Mutex<AnalysisStore>>,
    run_id: RunId,
}

impl Harness {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.path().join("spywake.sock");
        let server = Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
            .await
            .unwrap();

        let db_path = dir.path().join("analysis.sqlite");
        let image_root = dir.path().join("analysis");
        let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
        let run_id = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "test-model@1".to_owned(),
                model_sha256: "test-hash".to_owned(),
                compute: "ane".to_owned(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let store = Arc::new(Mutex::new(store));
        let reader_store = store.clone();
        server.set_analysis(AnalysisRoutes {
            images_ready: Arc::new(|| true),
            reader: Arc::new(move || reader_store.lock().unwrap().reader()),
            timed_reader: None,
            timezone: "Etc/UTC".to_owned(),
        });

        let receipt_key = id(&fresh_id());
        let admin_token = server
            .shared()
            .database(move |c| {
                let (code, _) = c.authorized(Credential::Owner, "unix", |a| a.bootstrap())?;
                let receipt = Receipt {
                    key: &receipt_key,
                    method: "POST",
                    target: "/v0/pairings/redeem",
                    content_type: "application/json",
                    body: b"{}",
                };
                let issued = c.redeem(
                    Redeem {
                        code,
                        name: "admin-device".into(),
                        delivery: Delivery::Bearer,
                    },
                    receipt,
                    "127.0.0.1",
                )?;
                Ok(issued.response.token.unwrap().expose().to_owned())
            })
            .await
            .unwrap();

        Self {
            _dir: dir,
            server,
            admin_token,
            store,
            run_id,
        }
    }

    async fn add_camera(&self, camera_id: &str, name: &str) {
        let cam_id = id(camera_id);
        let name = name.to_owned();
        self.server
            .shared()
            .database(move |c| {
                c.authorized(Credential::Owner, "unix", |a| {
                    let put = PutCamera {
                        text_overlays_follow_defaults: None,
                        text_overlays_viewing_version: None,
                        text_overlays: None,
                        name,
                        enabled: true,
                        state: None,
                        camera_events: None,
                        sound: None,
                        speaker: None,
                        template_id: None,
                        credential_id: None,
                        management: None,
                        endpoints: PutProfiles {
                            main: Some("rtsp://127.0.0.1:554/main".into()),
                            sub: Some("rtsp://127.0.0.1:554/sub".into()),
                        },
                        settings: PutProfiles {
                            main: vec![],
                            sub: vec![],
                        },
                    };
                    a.put_resource(
                        ResourceKind::Camera,
                        &cam_id,
                        Condition::Create,
                        serde_json::to_value(put)?,
                    )?;
                    Ok(())
                })
            })
            .await
            .unwrap();
    }

    async fn issue_viewer(&self, grants: Vec<PutGrant>) -> (Id, String) {
        let user_id = id(&fresh_id());
        let uid_ret = user_id.clone();
        let receipt_key = id(&fresh_id());
        let token = self
            .server
            .shared()
            .database(move |c| {
                c.authorized(Credential::Owner, "unix", |a| {
                    a.put_user(
                        &user_id,
                        Condition::Create,
                        PutUser {
                            email: None,
                            name: "viewer".into(),
                            role: ApiRole::Viewer,
                            grants: grants.clone(),
                            can_switch_mode: None,
                            may_send_links: None,
                        },
                    )?;
                    let receipt = Receipt {
                        key: &receipt_key,
                        method: "POST",
                        target: "/v0/keys",
                        content_type: "application/json",
                        body: b"{}",
                    };
                    let issued = a.key(
                        IssueKey {
                            user_id: user_id.clone(),
                            name: "viewer-key".into(),
                            grants,
                            expires_us: None,
                        },
                        receipt,
                    )?;
                    Ok(issued.token.unwrap().expose().to_owned())
                })
            })
            .await
            .unwrap();
        (uid_ret, token)
    }

    fn add_snapshot(&self, camera: &str, at_us: i64, bytes: &[u8]) -> Uuid {
        let incident_uuid = Uuid::new_v4();
        let snapshot_uuid = Uuid::new_v4();
        let mut store = self.store.lock().unwrap();
        store
            .apply(vec![WriteOp::Incident(IncidentRow {
                uuid: incident_uuid,
                run: self.run_id,
                camera: camera.to_owned(),
                kind: "object".to_owned(),
                start_us: at_us,
                end_us: Some(at_us + 5 * SEC),
                activity_start_us: at_us,
                activity_end_us: at_us + 4 * SEC,
                snapshot: Some(snapshot_uuid),
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".to_owned()),
                tracks: vec![],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            })])
            .unwrap();
        store
            .append_snapshot(
                NewSnapshot {
                    uuid: snapshot_uuid,
                    incident: incident_uuid,
                    camera: camera.to_owned(),
                    at_us,
                    media_type: "image/webp".to_owned(),
                    boxes_json: "[]".to_owned(),
                    subject: None,
                },
                vec![Image {
                    width: 320,
                    height: 180,
                    bytes: bytes.to_vec(),
                }],
            )
            .unwrap();
        snapshot_uuid
    }

    fn add_preview(&self, camera: &str, at_us: i64, bytes: &[u8]) {
        self.store
            .lock()
            .unwrap()
            .append_preview(
                camera,
                at_us,
                Image {
                    width: 320,
                    height: 180,
                    bytes: bytes.to_vec(),
                },
                "image/webp",
            )
            .unwrap();
    }

    async fn send(
        &self,
        method: Method,
        target: &str,
        bearer: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Reply {
        let body = body.map(|v| ("application/json", serde_json::to_vec(v).unwrap()));
        self.send_raw(method, target, bearer, headers, body).await
    }

    /// [`Harness::send`] with a body of any media type.
    async fn send_raw(
        &self,
        method: Method,
        target: &str,
        bearer: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> Reply {
        self.send_from(
            Ipv4Addr::LOCALHOST.into(),
            method,
            target,
            bearer,
            headers,
            body,
        )
        .await
    }

    async fn send_from(
        &self,
        address: IpAddr,
        method: Method,
        target: &str,
        bearer: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> Reply {
        self.send_peer(Peer::Tls(address), method, target, bearer, headers, body)
            .await
    }

    async fn send_peer(
        &self,
        peer: Peer,
        method: Method,
        target: &str,
        bearer: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> Reply {
        let shared = self.server.shared();
        let host = peer
            .origin(&shared.origin)
            .trim_start_matches("https://")
            .to_owned();
        let app = crate::transport::public_router(shared).layer(Extension(peer));
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(async move {
            let mut builder = hyper::server::conn::http1::Builder::new();
            builder.timer(TokioTimer::new());
            let _ = builder
                .serve_connection(TokioIo::new(server_io), TowerToHyperService::new(app))
                .await;
        });
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(client_io))
            .await
            .unwrap();
        let client_task = tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(target)
            .header(header::CONNECTION, "close");
        if headers.iter().all(|(name, _)| *name != "host") {
            req = req.header(header::HOST, host);
        }
        if let Some(token) = bearer {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let payload = match body {
            Some((content_type, bytes)) => {
                req = req.header(header::CONTENT_TYPE, content_type);
                Body::from(bytes)
            }
            None => Body::empty(),
        };
        let response = sender
            .send_request(req.body(payload).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let resp_headers = response.headers().clone();
        let raw_body = to_bytes(Body::new(response.into_body()), 8 * 1024 * 1024)
            .await
            .unwrap();
        drop(sender);
        let _ = client_task.await;
        let _ = server_task.await;
        let body: Value = if raw_body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&raw_body).unwrap_or(Value::Null)
        };
        Reply {
            status,
            headers: resp_headers,
            raw_body,
            body,
        }
    }

    fn control_pages_count(&self) -> i64 {
        let conn = rusqlite::Connection::open_with_flags(
            self._dir.path().join("config.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.query_row("SELECT COUNT(*) FROM control_pages", [], |r| r.get(0))
            .unwrap()
    }

    fn control_page_cuts_count(&self) -> i64 {
        let conn = rusqlite::Connection::open_with_flags(
            self._dir.path().join("config.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.query_row("SELECT COUNT(*) FROM control_page_cuts", [], |r| r.get(0))
            .unwrap()
    }

    async fn admin_put(&self, target: &str, headers: &[(&str, &str)], body: &Value) -> Reply {
        self.send(
            Method::PUT,
            target,
            Some(&self.admin_token),
            headers,
            Some(body),
        )
        .await
    }
}

fn expected_allow(methods: &[&str]) -> BTreeSet<String> {
    methods.iter().map(|m| (*m).to_owned()).collect()
}

async fn assert_head_matches_get(
    h: &Harness,
    path: &str,
    token: &str,
    headers: &[(&str, &str)],
    expected_status: u16,
) -> Reply {
    let get = h.send(Method::GET, path, Some(token), headers, None).await;
    let head = h.send(Method::HEAD, path, Some(token), headers, None).await;
    assert_eq!(get.status, expected_status, "GET {path}: {}", get.body);
    assert_eq!(head.status, get.status, "HEAD {path}");
    assert!(head.raw_body.is_empty(), "HEAD {path} returned a body");
    if expected_status == 200 {
        assert!(!get.raw_body.is_empty(), "GET {path} returned empty body");
    }
    assert_eq!(
        head.stable_headers(),
        get.stable_headers(),
        "HEAD {path} headers differed from GET"
    );
    get
}

#[tokio::test]
async fn unrouted_method_is_api_error() {
    let h = Harness::new().await;
    let zid = fresh_id();
    let sid = fresh_id();
    let cases = [
        (
            Method::DELETE,
            "/v0/analysis".to_owned(),
            expected_allow(&["GET", "HEAD", "PUT"]),
        ),
        (
            Method::PATCH,
            format!("/v0/zones/{zid}"),
            expected_allow(&["GET", "HEAD", "PUT", "DELETE"]),
        ),
        (
            Method::PATCH,
            "/v0/zones".to_owned(),
            expected_allow(&["GET", "HEAD"]),
        ),
        (
            Method::POST,
            format!("/v0/snapshots/{sid}"),
            expected_allow(&["GET", "HEAD"]),
        ),
        (
            Method::PUT,
            "/v0/info".to_owned(),
            expected_allow(&["GET", "HEAD"]),
        ),
    ];
    for bearer in [None, Some(h.admin_token.as_str())] {
        for (method, path, allow) in &cases {
            let r = h.send(method.clone(), path, bearer, &[], None).await;
            assert_eq!(r.status, 405, "{method} {path} auth={}", bearer.is_some());
            assert_eq!(
                r.body["code"], "method_not_allowed",
                "{method} {path}: raw={:?}",
                r.raw_body
            );
            assert_eq!(r.body["message"], "method not allowed", "{method} {path}");
            assert!(r.body["field"].is_null(), "{method} {path}: {}", r.body);
            assert_eq!(r.allow_set(), *allow, "{method} {path}");
            assert_eq!(
                r.header("cache-control"),
                Some("no-store"),
                "{method} {path}"
            );
            assert_eq!(
                r.header("x-content-type-options"),
                Some("nosniff"),
                "{method} {path}"
            );
        }
    }
}

#[tokio::test]
async fn unknown_path_headers() {
    let h = Harness::new().await;
    for bearer in [None, Some(h.admin_token.as_str())] {
        let r = h.send(Method::GET, "/v0/nothing", bearer, &[], None).await;
        assert_eq!(r.status, 404, "{}", r.body);
        assert_eq!(r.body["code"], "not_found");
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    }
}

/// A snapshot is sent small to a client that takes gzip and says the same as the plain one. What may carry a secret
/// never is.
#[tokio::test]
async fn a_snapshot_is_sent_as_gzip_to_a_client_that_takes_it() {
    use std::io::Read;
    let h = Harness::new().await;
    for n in 0..8 {
        h.add_camera(&fresh_id(), &format!("Camera {n}")).await;
    }
    let token = Some(h.admin_token.as_str());
    let packed = [("accept-encoding", "gzip, deflate, br")];
    let get = async |path, headers| h.send(Method::GET, path, token, headers, None).await;

    let plain = get("/v0/snapshot?limit=200", &[]).await;
    assert_eq!(plain.header("content-encoding"), None);
    let small = get("/v0/snapshot?limit=200", &packed).await;
    assert_eq!(small.header("content-encoding"), Some("gzip"));
    assert!(small.raw_body.len() * 3 < plain.raw_body.len());
    let mut text = vec![];
    flate2::read::GzDecoder::new(&small.raw_body[..])
        .read_to_end(&mut text)
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&text).unwrap(), plain.body);

    for path in ["/v0/session", "/v0/connection", "/v0/info", "/v0/devices"] {
        let r = get(path, &packed).await;
        assert_eq!(
            (r.status, r.header("content-encoding")),
            (200, None),
            "{path}"
        );
    }
}

#[tokio::test]
async fn head_matches_get() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    let zid = fresh_id();
    assert_eq!(
        h.admin_put(
            &format!("/v0/zones/{zid}"),
            &[("If-None-Match", "*")],
            &zone_body(CAM_A, "Driveway"),
        )
        .await
        .status,
        201
    );
    let mid = fresh_id();
    assert_eq!(
        h.admin_put(
            &format!("/v0/masks/{mid}"),
            &[("If-None-Match", "*")],
            &mask_body(CAM_A, "Tree", "motion_and_detection"),
        )
        .await
        .status,
        201
    );
    let snap = h.add_snapshot(CAM_A, 10 * SEC, b"snapshot-webp-bytes");
    h.add_preview(CAM_A, 10 * SEC, b"preview-webp-bytes");

    let (_, live_viewer) = h
        .issue_viewer(vec![PutGrant {
            camera_id: id(CAM_A),
            live: true,
            playback: false,
            sound: false,
            talk: false,
        }])
        .await;
    let (_, playback_viewer) = h
        .issue_viewer(vec![PutGrant {
            camera_id: id(CAM_A),
            live: false,
            playback: true,
            sound: false,
            talk: false,
        }])
        .await;

    let zones_filtered = format!("/v0/zones?camera_id={CAM_A}");
    let zone_item = format!("/v0/zones/{zid}");
    let picture_path = format!("/v0/cameras/{CAM_A}/picture?at_us={}", 10 * SEC);
    let snapshot_path = format!("/v0/snapshots/{}", snap.hyphenated());

    // Live viewer: zones, masks, catalog, info (200) and analysis (403).
    for path in [
        "/v0/zones",
        zones_filtered.as_str(),
        zone_item.as_str(),
        "/v0/masks",
        "/v0/catalog",
        "/v0/info",
    ] {
        assert_head_matches_get(&h, path, &live_viewer, &[], 200).await;
    }
    assert_head_matches_get(&h, "/v0/analysis", &live_viewer, &[], 403).await;

    // Playback viewer: preview picture and snapshot (200 and conditional 304).
    let pic_get = assert_head_matches_get(&h, &picture_path, &playback_viewer, &[], 200).await;
    assert_eq!(
        pic_get.header("x-picture-us"),
        Some((10 * SEC).to_string().as_str())
    );
    let pic_etag = pic_get.header("etag").unwrap().to_owned();
    assert_head_matches_get(
        &h,
        &picture_path,
        &playback_viewer,
        &[("If-None-Match", &pic_etag)],
        304,
    )
    .await;

    let snap_get = assert_head_matches_get(&h, &snapshot_path, &playback_viewer, &[], 200).await;
    let snap_etag = snap_get.header("etag").unwrap().to_owned();
    assert_head_matches_get(
        &h,
        &snapshot_path,
        &playback_viewer,
        &[("If-None-Match", &snap_etag)],
        304,
    )
    .await;

    // Admin: zones, zone item, masks, catalog, image routes, info.
    for path in [
        "/v0/zones",
        zone_item.as_str(),
        "/v0/masks",
        "/v0/catalog",
        picture_path.as_str(),
        snapshot_path.as_str(),
        "/v0/info",
    ] {
        assert_head_matches_get(&h, path, &h.admin_token, &[], 200).await;
    }
}

#[tokio::test]
async fn head_is_not_a_change() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    let zid = fresh_id();
    let zone_path = format!("/v0/zones/{zid}");
    assert_eq!(
        h.admin_put(
            &zone_path,
            &[("If-None-Match", "*")],
            &zone_body(CAM_A, "Driveway"),
        )
        .await
        .status,
        201
    );
    let (_, viewer) = h
        .issue_viewer(vec![PutGrant {
            camera_id: id(CAM_A),
            live: true,
            playback: false,
            sound: false,
            talk: false,
        }])
        .await;

    // Proof: (1) holding the single writer lock proves HEAD of a non-paged item takes no write
    // transaction; (2) subscribing to recorder.access() and recorder.journal() proves
    // recorder.changed() is never called.
    let access = h.server.recorder().access();
    let journal = h.server.recorder().journal();
    let before_access = *access.borrow();
    let before_journal = *journal.borrow();

    let writer_guard = h.server.shared().control.clone().lock_owned().await;
    for token in [h.admin_token.as_str(), viewer.as_str()] {
        let reply = tokio::time::timeout(
            Duration::from_secs(2),
            h.send(Method::HEAD, &zone_path, Some(token), &[], None),
        )
        .await
        .expect("HEAD /v0/zones/{id} blocked waiting for the write lock");
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert!(reply.raw_body.is_empty());
        assert_eq!(reply.header("etag"), Some("\"1\""));
        assert_eq!(
            *access.borrow(),
            before_access,
            "HEAD signalled recorder.changed() (access)"
        );
        assert_eq!(
            *journal.borrow(),
            before_journal,
            "HEAD signalled recorder.changed() (journal)"
        );
    }
    // A paged collection HEAD is also read-only and never signals changed().
    let catalog = tokio::time::timeout(
        Duration::from_secs(2),
        h.send(Method::HEAD, "/v0/catalog", Some(&viewer), &[], None),
    )
    .await
    .expect("HEAD /v0/catalog blocked waiting for the write lock");
    assert_eq!(catalog.status, 200);
    assert!(catalog.raw_body.is_empty());
    assert_eq!(
        *access.borrow(),
        before_access,
        "HEAD /v0/catalog signalled recorder.changed() (access)"
    );
    assert_eq!(
        *journal.borrow(),
        before_journal,
        "HEAD /v0/catalog signalled recorder.changed() (journal)"
    );
    drop(writer_guard);
}

#[tokio::test]
async fn head_keeps_no_cursor_page() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    h.add_camera(CAM_B, "Back").await;
    for name in ["Zone 1", "Zone 2"] {
        let zid = fresh_id();
        assert_eq!(
            h.admin_put(
                &format!("/v0/zones/{zid}"),
                &[("If-None-Match", "*")],
                &zone_body(CAM_A, name),
            )
            .await
            .status,
            201
        );
    }
    let (_, viewer) = h
        .issue_viewer(vec![
            PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            },
            PutGrant {
                camera_id: id(CAM_B),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            },
        ])
        .await;

    let zones_path = format!("/v0/zones?camera_id={CAM_A}&limit=1");
    for path in [
        zones_path.as_str(),
        "/v0/catalog?limit=1",
        "/v0/snapshot?limit=1",
    ] {
        let before_pages = h.control_pages_count();
        let before_cuts = h.control_page_cuts_count();

        // Holding the single writer mutex proves HEAD of a paged collection runs read-only.
        let writer_guard = h.server.shared().control.clone().lock_owned().await;
        let first_head = tokio::time::timeout(
            Duration::from_secs(2),
            h.send(Method::HEAD, path, Some(&viewer), &[], None),
        )
        .await
        .unwrap_or_else(|_| panic!("HEAD {path} blocked waiting for the write lock"));
        assert_eq!(first_head.status, 200, "HEAD {path}");
        assert!(
            first_head.raw_body.is_empty(),
            "HEAD {path} returned a body"
        );
        drop(writer_guard);
        assert_eq!(
            h.control_pages_count(),
            before_pages,
            "HEAD {path} inserted a control_pages row"
        );
        assert_eq!(
            h.control_page_cuts_count(),
            before_cuts,
            "HEAD {path} inserted a control_page_cuts row"
        );

        // Nine HEADs must never exhaust the 8-page per-principal limit or insert rows.
        for n in 0..9 {
            let r = h.send(Method::HEAD, path, Some(&viewer), &[], None).await;
            assert_eq!(r.status, 200, "HEAD #{n} {path}");
            assert!(r.raw_body.is_empty(), "HEAD #{n} {path} returned a body");
        }
        assert_eq!(
            h.control_pages_count(),
            before_pages,
            "repeated HEADs on {path} changed control_pages count"
        );
        assert_eq!(
            h.control_page_cuts_count(),
            before_cuts,
            "repeated HEADs on {path} changed control_page_cuts count"
        );

        // The following GET answers 200 with a cursor and identical headers (including Content-Length).
        let get = h.send(Method::GET, path, Some(&viewer), &[], None).await;
        assert_eq!(get.status, 200, "GET {path}: {}", get.body);
        assert!(
            get.body["next_cursor"].is_string(),
            "GET {path} should paginate: {}",
            get.body
        );
        assert_eq!(
            first_head.stable_headers(),
            get.stable_headers(),
            "HEAD {path} headers differed from paginated GET"
        );
    }
}

#[tokio::test]
async fn head_on_upgrades() {
    let h = Harness::new().await;
    for path in ["/v0/media", "/v0/events"] {
        for bearer in [None, Some(h.admin_token.as_str())] {
            let head = h.send(Method::HEAD, path, bearer, &[], None).await;
            assert_eq!(head.status, 405, "HEAD {path}");
            assert_eq!(head.header("allow"), Some("GET"), "HEAD {path}");
            assert_eq!(
                head.header("cache-control"),
                Some("no-store"),
                "HEAD {path}"
            );
            assert_eq!(
                head.header("x-content-type-options"),
                Some("nosniff"),
                "HEAD {path}"
            );
            assert_eq!(
                head.header("content-type"),
                Some("application/json"),
                "HEAD {path}"
            );
            assert!(head.raw_body.is_empty(), "HEAD {path} returned a body");

            let del = h.send(Method::DELETE, path, bearer, &[], None).await;
            assert_eq!(del.status, 405, "DELETE {path}");
            assert_eq!(del.header("allow"), Some("GET"), "DELETE {path}");
            assert_eq!(del.body["code"], "method_not_allowed", "DELETE {path}");
            assert_eq!(del.body["message"], "method not allowed", "DELETE {path}");
            assert!(del.body["field"].is_null(), "DELETE {path}");
            assert_eq!(
                del.header("cache-control"),
                Some("no-store"),
                "DELETE {path}"
            );
            assert_eq!(
                del.header("x-content-type-options"),
                Some("nosniff"),
                "DELETE {path}"
            );
        }
    }
}

#[tokio::test]
async fn expired_cursor_is_410() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    for name in ["Zone 1", "Zone 2"] {
        let zid = fresh_id();
        assert_eq!(
            h.admin_put(
                &format!("/v0/zones/{zid}"),
                &[("If-None-Match", "*")],
                &zone_body(CAM_A, name),
            )
            .await
            .status,
            201
        );
    }
    let (viewer_user_id, viewer_token) = h
        .issue_viewer(vec![PutGrant {
            camera_id: id(CAM_A),
            live: true,
            playback: false,
            sound: false,
            talk: false,
        }])
        .await;

    let first = h
        .send(
            Method::GET,
            &format!("/v0/zones?camera_id={CAM_A}&limit=1"),
            Some(&viewer_token),
            &[],
            None,
        )
        .await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["items"].as_array().unwrap().len(), 1);
    let cursor = first.body["next_cursor"]
        .as_str()
        .expect("next_cursor present")
        .to_owned();

    // Admin changes the viewer's grants, rotating the viewer's authorization generation.
    let updated = h
        .admin_put(
            &format!("/v0/users/{}", viewer_user_id.as_str()),
            &[("If-Match", "\"1\"")],
            &json!({
                "name": "viewer",
                "role": "viewer",
                "grants": [{"camera_id": CAM_A, "live": true, "playback": true}]
            }),
        )
        .await;
    assert_eq!(updated.status, 200, "{}", updated.body);

    let second = h
        .send(
            Method::GET,
            &format!("/v0/zones?camera_id={CAM_A}&limit=1&cursor={cursor}"),
            Some(&viewer_token),
            &[],
            None,
        )
        .await;
    assert_eq!(second.status, 410, "{}", second.body);
    assert_eq!(second.body["code"], "expired");
    assert_eq!(second.header("cache-control"), Some("no-store"));
    assert_eq!(second.header("x-content-type-options"), Some("nosniff"));
}

#[test]
fn paged_matches_the_cursor_collections() {
    /// Computed-cursor GET routes that only read and never store pages in the control database.
    const COMPUTED_CURSOR: &[&str] = &[
        "/v0/incidents",
        "/v0/incidents/search",
        "/v0/movement",
        "/v0/cameras/{id}/coverage",
        "/v0/cameras/{id}/stills",
    ];
    const PAGED_410_DESC: &str = "the cursor's pages expired or its authorization generation changed; start again without a cursor";
    const COVERAGE_410_DESC: &str = "the cursor points into a pruned range";

    let doc: Value =
        serde_json::from_str(include_str!("../../../sw-api/generated/openapi.json")).unwrap();
    let paths = doc["paths"].as_object().unwrap();

    let mut cursor_gets = BTreeSet::new();
    for (path, ops) in paths {
        let Some(get) = ops.get("get") else {
            continue;
        };
        let has_cursor = get
            .get("parameters")
            .and_then(Value::as_array)
            .is_some_and(|params| {
                params
                    .iter()
                    .any(|p| p["in"] == "query" && p["name"] == "cursor")
            });
        if has_cursor {
            cursor_gets.insert(format!("/v0{path}"));
        }
    }

    let paged: BTreeSet<String> = PAGED.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(paged.len(), PAGED.len(), "PAGED contains duplicate entries");
    for path in PAGED {
        assert!(
            !path.contains('{'),
            "PAGED entry {path} contains a path template; PAGED matches literal request paths"
        );
    }
    let computed: BTreeSet<String> = COMPUTED_CURSOR.iter().map(|s| (*s).to_owned()).collect();
    assert!(
        paged.is_disjoint(&computed),
        "PAGED and COMPUTED_CURSOR must not overlap"
    );

    let expected: BTreeSet<String> = paged.union(&computed).cloned().collect();
    assert_eq!(
        cursor_gets, expected,
        "every GET with a cursor query param must be in PAGED or COMPUTED_CURSOR, and vice versa"
    );

    // Every PAGED collection documents 410 expired with the shared description.
    for full_path in PAGED {
        let openapi_path = full_path.strip_prefix("/v0").unwrap();
        let resp_410 = &paths[openapi_path]["get"]["responses"]["410"];
        assert!(
            resp_410.is_object(),
            "{openapi_path} is missing its 410 response in openapi.json"
        );
        assert_eq!(
            resp_410["description"], PAGED_410_DESC,
            "{openapi_path} 410 description"
        );
    }

    // Coverage documents 410 for pruned ranges.
    let cov_410 = &paths["/cameras/{id}/coverage"]["get"]["responses"]["410"];
    assert!(
        cov_410.is_object(),
        "/cameras/{{id}}/coverage is missing its 410 response in openapi.json"
    );
    assert_eq!(cov_410["description"], COVERAGE_410_DESC);

    // Incidents uses a keyset cursor that never expires and gets no 410.
    assert!(
        paths["/incidents"]["get"]["responses"].get("410").is_none(),
        "/incidents must not document 410"
    );
}

#[tokio::test]
async fn connection_descriptor_requires_authentication_and_allows_viewers() {
    let h = Harness::new().await;
    let path = "/v0/connection";
    assert_eq!(h.send(Method::GET, path, None, &[], None).await.status, 401);
    let (user, _) = h.issue_viewer(vec![]).await;
    let pairing = h
        .send(
            Method::POST,
            "/v0/pairings",
            Some(&h.admin_token),
            &[("idempotency-key", &fresh_id())],
            Some(&json!({"user_id": user})),
        )
        .await;
    assert_eq!(pairing.status, 201);
    let issued = h.send(
        Method::POST, "/v0/pairings/redeem", None, &[("idempotency-key", &fresh_id())],
        Some(&json!({"delivery": "bearer", "name": "Viewer", "code": pairing.body["payload"]["code"]})),
    ).await;
    assert_eq!(issued.status, 201);
    let viewer = issued.body["token"].as_str().unwrap();
    let info = h
        .send(Method::GET, "/v0/info", Some(viewer), &[], None)
        .await;
    assert!(
        info.body["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("connection.v1"))
    );
    let reply = h.send(Method::GET, path, Some(viewer), &[], None).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    let shared = h.server.shared();
    let identity = shared.identity.read().unwrap();
    assert_eq!(
        reply.body,
        json!({"direct_origin": shared.origin, "direct_spki_sha256": [identity.spki]})
    );
}

#[tokio::test]
async fn info_advertises_analysis_v1_only_while_available() {
    let h = Harness::new().await;
    // camera.states is advertised from the commit that turns the whole of camera removal on.
    let mut base = json!([
        "video.configure",
        "video.camera_text",
        "footage.mirror",
        "coverage.summary",
        "playback.follow",
        "export.skip_gaps",
        "camera.states",
        "viewing.v1",
        "viewing.text_overlays",
        "camera.order",
        "modes.v1",
        "config.import_preview",
        "analysis.preview",
        "analysis.record_classes",
        "server.settings",
        "remote.access",
        "connection.v1",
        "connection.peer.v1",
        "sign_in.browser_ticket.v1",
        "retention.preview",
        "refusal_reasons.v1",
        "health.offline",
        "incidents.camera_events",
        "notifications.apple.v1",
        "notifications.apple.pictures.v1",
        "notifications.mqtt.v1",
        "media.sound",
        "media.sound.recorded",
        "cameras.sound_levels",
        "media.connections",
        "camera.talk",
        "video.save_own"
    ]);
    let mut with_analysis = json!([
        "video.configure",
        "video.camera_text",
        "footage.mirror",
        "coverage.summary",
        "playback.follow",
        "export.skip_gaps",
        "camera.states",
        "viewing.v1",
        "viewing.text_overlays",
        "camera.order",
        "modes.v1",
        "config.import_preview",
        "analysis.preview",
        "analysis.record_classes",
        "server.settings",
        "remote.access",
        "connection.v1",
        "connection.peer.v1",
        "sign_in.browser_ticket.v1",
        "retention.preview",
        "refusal_reasons.v1",
        "health.offline",
        "incidents.camera_events",
        "notifications.apple.v1",
        "notifications.apple.pictures.v1",
        "notifications.mqtt.v1",
        "media.sound",
        "media.sound.recorded",
        "cameras.sound_levels",
        "media.connections",
        "camera.talk",
        "video.save_own",
        "analysis.v1",
        "analysis.still",
        "tracks.still_samples",
        "incidents.left_objects"
    ]);

    // Only a Linux server finds out by itself what the detector runs on.
    if cfg!(target_os = "linux") {
        for list in [&mut base, &mut with_analysis] {
            let list = list.as_array_mut().unwrap();
            let at = list.iter().position(|c| c == "video.save_own").unwrap();
            list.insert(at, "analysis.detector_place".into());
        }
    }

    let before = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(before.status, 200, "{}", before.body);
    assert_eq!(before.body["capabilities"], base);

    h.server.set_analysis_available(true);
    let loaded = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(loaded.status, 200, "{}", loaded.body);
    assert_eq!(loaded.body["capabilities"], with_analysis);
    // Nothing else in /info changes apart from capabilities (and the live clock).
    let mut b_rest = before.body.clone();
    let mut l_rest = loaded.body.clone();
    for obj in [
        b_rest.as_object_mut().unwrap(),
        l_rest.as_object_mut().unwrap(),
    ] {
        obj.remove("capabilities");
        obj.remove("now_us");
    }
    assert_eq!(b_rest, l_rest);

    h.server.set_analysis_available(false);
    let cleared = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert_eq!(cleared.body["capabilities"], base);
}

#[tokio::test]
async fn info_classes_lists_full_builtin_table_in_order() {
    let h = Harness::new().await;
    let reply = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    let info: sw_api::Info = serde_json::from_value(reply.body.clone()).unwrap();
    let expected = [
        (0u16, "unknown", None),
        (1, "person", None),
        (2, "vehicle", None),
        (3, "animal", None),
        (101, "cyclist", Some(1)),
        (102, "motorcyclist", Some(1)),
        (201, "car", Some(2)),
        (202, "bicycle", Some(2)),
        (203, "motorcycle", Some(2)),
        (204, "bus", Some(2)),
        (205, "truck", Some(2)),
        (301, "bird", Some(3)),
        (302, "cat", Some(3)),
        (303, "dog", Some(3)),
        (304, "bear", Some(3)),
        (305, "deer", Some(3)),
        (306, "mountain lion", Some(3)),
        (307, "bobcat", Some(3)),
        (308, "coyote", Some(3)),
    ];
    assert_eq!(info.classes.len(), expected.len());
    for (got, &(code, name, parent)) in info.classes.iter().zip(&expected) {
        assert_eq!(got.code, code);
        assert_eq!(got.name, name);
        assert_eq!(got.parent, parent);
    }
    assert!(info.classes.windows(2).all(|w| w[0].code < w[1].code));

    let builtin = sw_geom::builtin_classes();
    let got_entries: Vec<sw_geom::ClassEntry> = info
        .classes
        .into_iter()
        .map(|c| sw_geom::ClassEntry {
            code: c.code,
            name: c.name,
            parent: c.parent,
        })
        .collect();
    assert_eq!(got_entries, builtin);
}

/// The receiver took the test, then the writer stays busy past its five-second wait, so saving the
/// outcome is refused as `rate_limited`. The save is tried again until it lands, the request answers the outcome, and a
/// replay answers it too, without a second send.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_test_outcome_is_saved_after_the_writer_was_busy_past_its_wait() {
    let h = Harness::new().await;
    let channel = fresh_id();
    let r = h
        .admin_put(
            &format!("/v0/notification-channels/{channel}"),
            &[("If-None-Match", "*")],
            &json!({"name":"Hook","type":"webhook","settings":{"url":"http://127.0.0.1:9/in"}}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let writer = h.server.shared().control.clone();
    let counting = sent.clone();
    h.server.set_notify_test(Arc::new(move |_| {
        let (writer, counting) = (writer.clone(), counting.clone());
        Box::pin(async move {
            counting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // The writer is busy from the moment the receiver answered until past the save's wait for it.
            let (held, holding) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let busy = writer.lock_owned().await;
                let _ = held.send(());
                tokio::time::sleep(std::time::Duration::from_secs(6)).await;
                drop(busy);
            });
            let _ = holding.await;
            Ok(crate::ChannelTestRun {
                result: sw_api::ChannelTestResult {
                    delivered: true,
                    status: Some(204),
                    error: None,
                },
                attempted: true,
            })
        })
    }));
    let key = fresh_id();
    let test = format!("/v0/notification-channels/{channel}/test");
    let headers = [("Idempotency-Key", key.as_str())];
    let r = h
        .send(
            Method::POST,
            &test,
            Some(&h.admin_token),
            &headers,
            Some(&json!({})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body, json!({"delivered":true,"status":204,"error":null}));
    let replay = h
        .send(
            Method::POST,
            &test,
            Some(&h.admin_token),
            &headers,
            Some(&json!({})),
        )
        .await;
    assert_eq!(replay.status, 200, "{}", replay.body);
    assert_eq!(replay.body, r.body);
    assert_eq!(
        sent.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "sent once"
    );
}

/// A webhook channel for the channel test tests, and its test path.
async fn test_channel(h: &Harness) -> String {
    let channel = fresh_id();
    let r = h
        .admin_put(
            &format!("/v0/notification-channels/{channel}"),
            &[("If-None-Match", "*")],
            &json!({"name":"Hook","type":"webhook","settings":{"url":"http://127.0.0.1:9/in"}}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    format!("/v0/notification-channels/{channel}/test")
}

/// A channel test hook that counts its calls and answers delivered, except the calls `fails` lists (counted from 0),
/// which could not start.
fn counted_tests(h: &Harness, fails: &'static [usize]) -> Arc<std::sync::atomic::AtomicUsize> {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = calls.clone();
    h.server.set_notify_test(Arc::new(move |_| {
        let call = counting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            if fails.contains(&call) {
                return Err(Error::Unavailable);
            }
            Ok(crate::ChannelTestRun {
                result: sw_api::ChannelTestResult {
                    delivered: true,
                    status: Some(204),
                    error: None,
                },
                attempted: true,
            })
        })
    }));
    calls
}

/// A channel test request with `key`, answered within 20 s.
async fn send_test(h: &Harness, test: &str, key: &str) -> Reply {
    let (headers, body) = ([("Idempotency-Key", key)], json!({}));
    let request = h.send(
        Method::POST,
        test,
        Some(&h.admin_token),
        &headers,
        Some(&body),
    );
    tokio::time::timeout(Duration::from_secs(20), request)
        .await
        .expect("the channel test did not answer")
}

/// A test that was sent keeps its outcome although the writer fails its settle twice; a replay answers it
/// without sending again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sent_channel_test_keeps_its_outcome_after_its_settle_fails_twice() {
    let h = Harness::new().await;
    let test = test_channel(&h).await;
    let calls = counted_tests(&h, &[]);
    let failing = h.server.shared().data.join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = fresh_id();
    let r = send_test(&h, &test, &key).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!failing.exists(), "the settle was not tried twice");
    let replay = send_test(&h, &test, &key).await;
    assert_eq!((replay.status, &replay.body), (200, &r.body));
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "sent again"
    );
}

/// A test that could not start releases its key although the writer fails the release twice, so the same key
/// then sends the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_test_that_could_not_start_releases_its_key_after_its_release_fails_twice() {
    let h = Harness::new().await;
    let test = test_channel(&h).await;
    let calls = counted_tests(&h, &[0]);
    let failing = h.server.shared().data.join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = fresh_id();
    let r = send_test(&h, &test, &key).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(!failing.exists(), "the release was not tried twice");
    let retry = send_test(&h, &test, &key).await;
    assert_eq!(retry.status, 200, "{}", retry.body);
    assert_eq!(retry.body["delivered"], true, "{}", retry.body);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// A test that was sent and whose outcome the storage limits refuse answers its outcome, and its key stays
/// reserved: a retry with it answers conflict and sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sent_channel_test_whose_outcome_is_refused_keeps_its_key_and_never_sends_again() {
    let h = Harness::new().await;
    let test = test_channel(&h).await;
    let calls = counted_tests(&h, &[]);
    // One outcome kept, so the admin's principal is found by it; then its room for outcomes is filled.
    let r = send_test(&h, &test, &fresh_id()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let db = rusqlite::Connection::open(h.server.shared().data.join("config.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let principal: String = db
        .query_row("SELECT principal FROM control_outcomes LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    db.execute(
        "INSERT INTO control_receipts(principal,key,digest,created) VALUES(?1,'fill',x'00',?2)",
        rusqlite::params![principal, sw_control::now_us().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO control_outcomes VALUES(?1,'fill',?2)",
        rusqlite::params![principal, "x".repeat(8 * 1024 * 1024)],
    )
    .unwrap();
    drop(db);
    let key = fresh_id();
    let r = send_test(&h, &test, &key).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["delivered"], true, "{}", r.body);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let retry = send_test(&h, &test, &key).await;
    assert_eq!(retry.status, 409, "{}", retry.body);
    assert_eq!(retry.body["code"], "conflict", "{}", retry.body);
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "sent again"
    );
}

/// A removal retried without a usable If-Match checks admin in the same transaction as its receipt
/// lookup, as the valid-header path does. A viewer reaching that path (the route's own admin check passed by a role
/// that changed since) is refused `forbidden`, the refusal the route gives a viewer, never the header's refusal or a
/// replay; over HTTP a viewer's removal without If-Match is refused `forbidden` as before.
#[tokio::test]
async fn a_removal_replay_without_if_match_checks_admin_in_its_own_transaction() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "Front").await;
    let (_, viewer) = h
        .issue_viewer(vec![PutGrant {
            camera_id: id(CAM_A),
            live: true,
            playback: true,
            sound: false,
            talk: false,
        }])
        .await;
    let target = format!("/v0/cameras/{CAM_A}/remove");
    let proof = Proof {
        token: Some((viewer.clone(), false)),
        peer: Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    };
    let request = removal::Request {
        key: id(&fresh_id()),
        target: target.clone(),
        content_type: String::new(),
    };
    let refused = removal::remove_for(
        &h.server.shared(),
        removal::Caller::Request(proof),
        id(CAM_A),
        Err(Error::Rule("precondition_required")),
        request,
    )
    .await;
    assert!(
        matches!(refused, Err(Error::Rule("forbidden"))),
        "{:?}",
        refused.map(|_| ())
    );
    let key = fresh_id();
    let reply = h
        .send(
            Method::POST,
            &target,
            Some(&viewer),
            &[("Idempotency-Key", &key)],
            None,
        )
        .await;
    assert_eq!(reply.status, 403, "{}", reply.body);
    assert_eq!(reply.body["code"], "forbidden");
}

#[tokio::test]
async fn smtp_endpoint_and_account_edits_require_the_password() {
    let h = Harness::new().await;
    let path = format!("/v0/notification-channels/{}", fresh_id());
    let mut put = json!({"name":"Mail","type":"email","settings":{"email":{
        "method":"smtp","host":"127.0.0.1","port":465,"security":"tls",
        "account":"sender@example.invalid","app_password":"fixture-password"
    }}});
    let created = h.admin_put(&path, &[("If-None-Match", "*")], &put).await;
    assert_eq!(created.status, 201, "{}", created.body);
    put["settings"]["email"]
        .as_object_mut()
        .unwrap()
        .remove("app_password");
    for (field, value) in [
        ("host", json!("127.0.0.2")),
        ("port", json!(587)),
        ("account", json!("other@example.invalid")),
    ] {
        let mut changed = put.clone();
        changed["settings"]["email"][field] = value;
        let response = h.admin_put(&path, &[("If-Match", "\"1\"")], &changed).await;
        assert_eq!(response.status, 422, "{field}: {}", response.body);
    }
}

#[tokio::test]
async fn identical_resolved_settings_keep_the_file_a_sender_may_be_about_to_read() {
    let h = Harness::new().await;
    let id = fresh_id();
    let path = format!("/v0/notification-channels/{id}");
    let mut put = json!({"name":"Mail","type":"email","settings":{"email":{
        "method":"resend","api_key":"fixture-key","from":"sender@example.invalid","to":"owner@example.invalid"
    }}});
    let created = h.admin_put(&path, &[("If-None-Match", "*")], &put).await;
    assert_eq!(created.status, 201, "{}", created.body);
    let c = sw_control::Control::open(h._dir.path()).unwrap();
    let before = c
        .notification_channel(&id)
        .unwrap()
        .unwrap()
        .reference
        .unwrap();
    put["settings"]["email"]
        .as_object_mut()
        .unwrap()
        .remove("api_key");
    let saved = h.admin_put(&path, &[("If-Match", "\"1\"")], &put).await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    assert_eq!(
        c.notification_channel(&id)
            .unwrap()
            .unwrap()
            .reference
            .as_deref(),
        Some(before.as_str())
    );
    let secrets = sw_control::secrets::FileSecrets::open(h._dir.path()).unwrap();
    assert!(secrets.get_channel(&before).is_ok());
}

#[tokio::test]
async fn smtp_channel_read_preserves_an_omitted_recipient() {
    let h = Harness::new().await;
    let path = format!("/v0/notification-channels/{}", fresh_id());
    let put = json!({"name":"Mail","type":"email","settings":{"email":{
        "method":"smtp","host":"127.0.0.1","port":465,"security":"tls",
        "account":"sender@example.invalid","app_password":"fixture-password"
    }}});
    let created = h.admin_put(&path, &[("If-None-Match", "*")], &put).await;
    assert_eq!(created.status, 201, "{}", created.body);
    let read = h
        .send(Method::GET, &path, Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(read.status, 200);
    assert!(
        read.body["value"]["email"].get("to").is_none(),
        "{}",
        read.body
    );
}

#[tokio::test]
async fn smtp_receiver_edit_keeps_refusal_until_login_changes() {
    let h = Harness::new().await;
    let id = fresh_id();
    let path = format!("/v0/notification-channels/{id}");
    let db = rusqlite::Connection::open(h._dir.path().join("config.db")).unwrap();
    let mut put = json!({"name":"Mail","type":"email","settings":{"email":{
        "method":"smtp","host":"127.0.0.1","port":465,"security":"tls",
        "account":"sender@example.invalid","app_password":"fixture-password"
    }}});
    let created = h.admin_put(&path, &[("If-None-Match", "*")], &put).await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(
        created.body["value"]["email"],
        json!({
            "method":"smtp","host":"127.0.0.1","port":465,"security":"tls",
            "account":"sender@example.invalid","credential_set":true
        })
    );
    let latch = || {
        db.execute(
            "UPDATE control_receivers SET auth_refused=1 WHERE channel_id=?",
            [&id],
        )
        .unwrap();
    };
    let refused = || {
        db.query_row(
            "SELECT auth_refused FROM control_receivers WHERE channel_id=?",
            [&id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    };
    latch();
    put["settings"]["email"]["to"] = json!("owner@example.invalid");
    let changed = h.admin_put(&path, &[("If-Match", "\"1\"")], &put).await;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert!(refused(), "a recipient change kept the same password");
    put["settings"]["email"]
        .as_object_mut()
        .unwrap()
        .remove("app_password");

    put["settings"]["email"]["app_password"] = json!("fixture-password");
    for (version, field, value) in [
        (2, "host", json!("127.0.0.2")),
        (3, "port", json!(587)),
        (4, "account", json!("other@example.invalid")),
        (5, "app_password", json!("new-password")),
    ] {
        latch();
        put["settings"]["email"][field] = value;
        let changed = h
            .admin_put(&path, &[("If-Match", &format!("\"{version}\""))], &put)
            .await;
        assert_eq!(changed.status, 200, "{}", changed.body);
        assert!(!refused(), "changing {field} should clear the refusal");
    }

    put["settings"]["email"] =
        json!({"method":"resend","from":"sender@example.invalid","to":"owner@example.invalid"});
    let changed = h.admin_put(&path, &[("If-Match", "\"6\"")], &put).await;
    assert_eq!(changed.status, 422, "{}", changed.body);
    let created = h
        .admin_put(
            &format!("/v0/notification-channels/{}", fresh_id()),
            &[("If-None-Match", "*")],
            &put,
        )
        .await;
    assert_eq!(created.status, 422, "{}", created.body);
}

/// A channel's writes wake the event sockets like every other write: creating it with a receiver, renaming it,
/// replacing its receiver and deleting it each signal the journal, so a client's mirror hears of the change.
#[tokio::test]
async fn every_channel_write_signals_the_event_sockets() {
    let h = Harness::new().await;
    let channel = fresh_id();
    let path = format!("/v0/notification-channels/{channel}");
    let journal = h.server.recorder().journal();
    let mut seen = *journal.borrow();
    let mut signalled = |what: &str| {
        let now = *journal.borrow();
        assert_ne!(now, seen, "{what} did not signal the event sockets");
        seen = now;
    };
    let r = h
        .admin_put(
            &path,
            &[("If-None-Match", "*")],
            &json!({"name":"Hook","type":"webhook","settings":{"url":"http://127.0.0.1:9/in"}}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    signalled("creating a channel");
    let r = h
        .admin_put(
            &path,
            &[("If-Match", "\"1\"")],
            &json!({"name":"Garage hook","type":"webhook"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    signalled("renaming a channel");
    let r = h
        .admin_put(
            &path,
            &[("If-Match", "\"2\"")],
            &json!({"name":"Garage","type":"ntfy","settings":{"server":"http://127.0.0.1:9","topic":"garage"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    signalled("replacing a channel's receiver");
    let token = h.admin_token.clone();
    let r = h
        .send(
            Method::DELETE,
            &path,
            Some(&token),
            &[("If-Match", "\"3\"")],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    signalled("deleting a channel");
}

#[tokio::test]
async fn zones_accept_left_objects_and_masks_refuse_it() {
    let h = Harness::new().await;
    let cam_id = fresh_id();
    let r = h
        .admin_put(
            &format!("/v0/cameras/{cam_id}"),
            &[("If-None-Match", "*")],
            &json!({
                "name": "Porch",
                "enabled": true,
                "endpoints": {"main": "rtsp://127.0.0.1:554/main"},
                "settings": {"main": [], "sub": []}
            }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);

    let zone_id = fresh_id();
    let poly = json!([[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]);
    let r = h
        .admin_put(
            &format!("/v0/zones/{zone_id}"),
            &[("If-None-Match", "*")],
            &json!({
                "camera_id": cam_id,
                "name": "Mat",
                "polygon": poly,
                "classes": [],
                "left_objects": true
            }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["value"]["left_objects"], true);

    let r = h
        .send(
            Method::GET,
            &format!("/v0/zones/{zone_id}"),
            Some(&h.admin_token),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["value"]["left_objects"], true);

    // Mask refuses unknown field left_objects (deny_unknown_fields).
    let mask_id = fresh_id();
    let r = h
        .admin_put(
            &format!("/v0/masks/{mask_id}"),
            &[("If-None-Match", "*")],
            &json!({
                "camera_id": cam_id,
                "name": "Tree",
                "polygon": poly,
                "applies_to": "motion",
                "left_objects": true
            }),
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.body["code"], "malformed");
}

#[tokio::test]
async fn account_email_password_signs_in_a_new_device_without_an_invitation() {
    let h = Harness::new().await;
    let user = fresh_id();
    let created = h.send(
        Method::PUT, &format!("/v0/users/{user}"), Some(&h.admin_token),
        &[("if-none-match", "*")],
        Some(&json!({"name": "Household member", "role": "viewer", "grants": [], "email": "person@example.test"})),
    ).await;
    assert_eq!(created.status, 201);
    let password = "a fixture password";
    let set = h
        .send(
            Method::PUT,
            &format!("/v0/users/{user}/password"),
            Some(&h.admin_token),
            &[],
            Some(&json!({"password": password})),
        )
        .await;
    assert_eq!(set.status, 204);
    let origin = h.server.shared().origin.clone();
    *h.server.shared().lan_peer.write().unwrap() = |_| true;
    let body = json!({"email": "PERSON@example.test", "password": password, "name": "New browser", "delivery": "cookie"});
    let signed = h
        .send_from(
            "192.168.1.2".parse().unwrap(),
            Method::POST,
            "/v0/sign-in",
            None,
            &[("origin", &origin)],
            Some(("application/json", serde_json::to_vec(&body).unwrap())),
        )
        .await;
    assert_eq!(signed.status, 201);
    assert_eq!(signed.body["item"]["value"]["user_id"], user);
    assert_eq!(signed.body["item"]["value"]["name"], "New browser");
    assert!(signed.header("set-cookie").unwrap().contains("HttpOnly"));
    assert!(signed.body["token"].is_null());

    // The server's name: a password is enough only at home, and only while outside access is off.
    let named = "https://abcdefgh23.spywake.me:42010";
    *h.server.shared().lan_peer.write().unwrap() =
        |ip| matches!(ip, IpAddr::V4(ip) if ip.is_private());
    for (outside, ip, status) in [
        (false, "192.168.1.2", 201),
        (false, "203.0.113.7", 409),
        (true, "192.168.1.2", 409),
    ] {
        h.server.shared().remote.set_outside(outside);
        let peer = Peer::Named {
            ip: ip.parse().unwrap(),
            origin: named.into(),
            spki: format!("{}=", "A".repeat(43)).try_into().unwrap(),
        };
        let json = Some(("application/json", serde_json::to_vec(&body).unwrap()));
        let headers = [("origin", named)];
        let reply = h
            .send_peer(peer, Method::POST, "/v0/sign-in", None, &headers, json)
            .await;
        assert_eq!(reply.status, status, "outside {outside}, from {ip}");
        assert_eq!(reply.header("set-cookie").is_some(), status == 201);
        if status == 409 {
            assert_eq!(reply.body["code"], "account_email_unavailable");
        }
    }
}

/// Guesses from outside pause the account for outside alone, whatever they say about where they come from.
#[tokio::test]
async fn wrong_passwords_from_outside_leave_home_and_the_owners_network_alone() {
    let h = Harness::new().await;
    let user = fresh_id();
    let person = json!({"name": "Household member", "role": "viewer", "grants": [], "email": "person@example.test"});
    let path = format!("/v0/users/{user}");
    let created = [("if-none-match", "*")];
    let created = h
        .send(
            Method::PUT,
            &path,
            Some(&h.admin_token),
            &created,
            Some(&person),
        )
        .await;
    assert_eq!(created.status, 201);
    let password = "a fixture password";
    let set = h
        .send(
            Method::PUT,
            &format!("{path}/password"),
            Some(&h.admin_token),
            &[],
            Some(&json!({ "password": password })),
        )
        .await;
    assert_eq!(set.status, 204);
    *h.server.shared().lan_peer.write().unwrap() =
        |ip| matches!(ip, IpAddr::V4(ip) if ip.is_private());
    *h.server.shared().router_peer.write().unwrap() = |ip| ip == IpAddr::from([192, 168, 1, 1]);

    let direct = |ip: &str| Peer::Tls(ip.parse().unwrap());
    let named = |ip: &str| Peer::Named {
        ip: ip.parse().unwrap(),
        origin: "https://abcdefgh23.spywake.me:42010".into(),
        spki: format!("{}=", "A".repeat(43)).try_into().unwrap(),
    };
    let tunnel = |key: u8| Peer::Tunnel {
        key: [key; 32],
        relayed: tokio::sync::watch::channel(true).1,
        named: None,
    };
    let sign_in = async |peer: Peer, password: &str, headers: &[(&str, &str)]| {
        let body = json!({"email": "person@example.test", "password": password, "name": "Phone", "delivery": "bearer"});
        let body = Some(("application/json", serde_json::to_vec(&body).unwrap()));
        h.send_peer(peer, Method::POST, "/v0/sign-in", None, headers, body)
            .await
    };
    let forged = [
        ("x-forwarded-for", "192.168.1.2"),
        ("x-real-ip", "192.168.1.2"),
        ("forwarded", "for=192.168.1.2"),
        ("host", "192.168.1.1"),
        ("cookie", "place=home"),
    ];
    for n in 1..=10 {
        // Neither another address, nor the tunnel, nor the name starts a count of its own.
        let peer = match n % 3 {
            0 => tunnel(n),
            1 => direct(&format!("203.0.113.{n}")),
            _ => named(&format!("203.0.113.{n}")),
        };
        let wrong = sign_in(peer, "a wrong password", &forged).await;
        assert_eq!(wrong.status, if n < 10 { 401 } else { 429 }, "guess {n}");
    }

    // The right password: a sign-in at home, and elsewhere the emailed code, which this server can't send.
    let remote = &h.server.shared().remote;
    for (peer, outside, status) in [
        (direct("203.0.113.50"), false, 429),
        (tunnel(50), false, 429),
        (named("203.0.113.50"), true, 429),
        // With outside access on, a home address at the name may be the router's for somebody outside.
        (named("192.168.1.2"), true, 429),
        (named("192.168.1.2"), false, 201),
        (direct("192.168.1.2"), true, 201),
        // The router's own address is a stranger's, also without the name and with outside access off.
        (direct("192.168.1.1"), true, 429),
        (direct("192.168.1.1"), false, 429),
        (direct("::ffff:192.168.1.1"), false, 429),
        (named("192.168.1.1"), false, 429),
        (direct("::ffff:192.168.1.2"), true, 201),
        (direct("127.0.0.1"), true, 409),
        (direct("100.64.0.4"), true, 409),
        (named("fd7a:115c:a1e0::4"), true, 409),
    ] {
        remote.set_outside(outside);
        let from = format!("{:?}, outside access {outside}", peer.ip());
        let reply = sign_in(peer, password, &[]).await;
        assert_eq!(reply.status, status, "{from}");
        let wait = reply.header("retry-after");
        if status == 429 {
            let wait: u64 = wait.unwrap().parse().unwrap();
            assert!((840..=900).contains(&wait), "{from}: {wait}");
        } else {
            assert!(wait.is_none(), "{from}");
        }
    }
}

#[tokio::test]
async fn account_away_sign_in_requires_mail_and_uses_the_code_once() {
    check_away_sign_in("100.64.0.4".parse().unwrap()).await;
}

#[tokio::test]
async fn review245_loopback_sign_in_asks_for_a_code() {
    check_away_sign_in("127.0.0.1".parse().unwrap()).await;
}

async fn check_away_sign_in(away: IpAddr) {
    let h = Harness::new().await;
    let user = fresh_id();
    let channel = fresh_id();
    let created = h.send(
        Method::PUT, &format!("/v0/users/{user}"), Some(&h.admin_token), &[("if-none-match", "*")],
        Some(&json!({"name":"Household member","role":"viewer","grants":[],"email":"person@example.test"})),
    ).await;
    assert_eq!(created.status, 201);
    let set = h
        .send(
            Method::PUT,
            &format!("/v0/users/{user}/password"),
            Some(&h.admin_token),
            &[],
            Some(&json!({"password":"a fixture password"})),
        )
        .await;
    assert_eq!(set.status, 204);
    let mail_settings = json!({
        "name": "Account sender", "type": "email", "settings": {
            "email": {"method":"resend", "from":"sender@example.test", "to":"different@example.test", "api_key":"fixture"},
        }
    });
    let put = h
        .send(
            Method::PUT,
            &format!("/v0/notification-channels/{channel}"),
            Some(&h.admin_token),
            &[("if-none-match", "*")],
            Some(&mail_settings),
        )
        .await;
    assert_eq!(put.status, 201);

    // The server is in Boise and writes times on the 12-hour clock.
    h.server.set_timezone("America/Boise".into());
    let twelve = h
        .send(
            Method::PUT,
            "/v0/viewing",
            Some(&h.admin_token),
            &[("if-match", "\"1\"")],
            Some(&json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","plain_motion_tiles":"off","not_moving_labels":"off","time_format":"12h"})),
        )
        .await;
    assert_eq!(twelve.status, 200, "{}", twelve.body);

    let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
    // A peer from Tailscale stays away even if the interface check says it is on a local subnet.
    h.server.set_account_sign_in(
        Arc::new(move |to, email| {
            let send = send.clone();
            Box::pin(async move { send.send((to, email)).map_err(|_| Error::Unavailable) })
        }),
        |_| true,
    );
    let post = |path, body: Value| {
        h.send_from(
            away,
            Method::POST,
            path,
            None,
            &[],
            Some(("application/json", serde_json::to_vec(&body).unwrap())),
        )
    };
    let login = json!({"email":"person@example.test","password":"a fixture password","name":"Phone","delivery":"bearer"});
    let refused = post("/v0/sign-in", login.clone()).await;
    assert_eq!(refused.status, 409);
    assert_eq!(refused.body["code"], "account_email_unavailable");
    assert_eq!(refused.body["reason"], "sign_in_email_not_configured");

    let select = h
        .send(
            Method::PUT,
            "/v0/server-settings/account-email",
            Some(&h.admin_token),
            &[],
            Some(&json!({"channel_id": channel})),
        )
        .await;
    assert_eq!(select.status, 204);
    let selected = h
        .server
        .shared()
        .read(|c| c.read(Credential::Owner, "unix", |a| a.account_email_sender()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected.as_str(), channel);

    let challenge = post("/v0/sign-in", login).await;
    assert_eq!(challenge.status, 202);
    assert!(challenge.header("set-cookie").is_none());
    let (to, email) = received.recv().await.unwrap();
    assert_eq!(to.channel.as_str(), channel);
    assert_eq!(to.email, "person@example.test");
    let AccountEmail::SignInCode { code, device } = email else {
        panic!("not a sign-in code");
    };
    assert_eq!(device, "Phone");
    assert!(code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit()));
    assert!(!challenge.body.to_string().contains(&code));
    let verify = json!({"challenge":challenge.body["challenge"],"code":code});
    let signed_in = post("/v0/sign-in/verify", verify.clone()).await;
    assert_eq!(signed_in.status, 201);
    assert!(signed_in.body["token"].is_string());
    assert_eq!(signed_in.body["item"]["value"]["user_id"], user);
    let repeated = post("/v0/sign-in/verify", verify).await;
    assert_eq!(repeated.status, 401);
    let (to, email) = received.recv().await.unwrap();
    assert_eq!(to.email, "person@example.test");
    let AccountEmail::SignedIn {
        device,
        at_us,
        home,
        admin,
        page,
    } = email
    else {
        panic!("not a sign-in notice");
    };
    assert_eq!((device.as_str(), home, admin), ("Phone", false, false));
    assert_eq!(signed_in.body["item"]["value"]["created_us"], at_us);
    // The fixture's address is a number, which no button opens.
    assert_eq!(page, None);

    for email in ["person@example.test", "unknown@example.test"] {
        let response = post("/v0/password/forgot", json!({"email": email})).await;
        assert_eq!(response.status, 202);
        assert!(response.raw_body.is_empty());
    }
    let (_, email) = received.recv().await.unwrap();
    let AccountEmail::ResetPassword { link } = email else {
        panic!("not a reset link");
    };
    assert!(link.starts_with(&format!("{}/password/reset#", h.server.shared().origin)));
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn account_verifying_an_unknown_password_leaves_the_writer_available() {
    let h = Harness::new().await;
    let state = h.server.shared();
    let body = json!({
        "email":"absent@example.test", "password":"fixture invalid password", "name":"Fixture", "delivery":"bearer"
    });
    let sign_in = h.send(Method::POST, "/v0/sign-in", None, &[], Some(&body));
    tokio::pin!(sign_in);
    // Give the request time to reach Argon2. The operation runs once, with the normal production parameters.
    let reply = tokio::select! {
        reply = &mut sign_in => Some(reply),
        () = tokio::time::sleep(Duration::from_millis(30)) => None,
    };
    assert!(
        tokio::time::timeout(Duration::from_millis(80), state.control.lock())
            .await
            .is_ok(),
        "checking a password held the control writer"
    );
    assert_eq!(
        match reply {
            Some(reply) => reply,
            None => sign_in.await,
        }
        .status,
        401
    );
}

#[tokio::test]
async fn password_completion_throttles_the_source_before_waiting_for_the_writer() {
    let h = Harness::new().await;
    let state = h.server.shared();
    let body =
        json!({"token": "fixture-invalid", "password": "a fixture password", "name": "Browser"});
    let headers = [("origin", state.origin.as_str())];
    let attempt = || {
        h.send(
            Method::POST,
            "/v0/password/complete",
            None,
            &headers,
            Some(&body),
        )
    };
    assert_eq!(attempt().await.status, 401);
    for _ in 1..20 {
        attempt().await;
    }
    for i in 0..10 {
        let email = format!("missing-{i}@example.test");
        h.send(
            Method::POST,
            "/v0/password/forgot",
            None,
            &headers,
            Some(&json!({ "email": email })),
        )
        .await;
    }
    let guard = state.control.lock().await;
    for (path, body) in [
        ("/v0/password/complete", body),
        (
            "/v0/sign-in/verify",
            json!({"challenge": fresh_id(), "code": "000000"}),
        ),
        (
            "/v0/password/forgot",
            json!({"email": "person@example.test"}),
        ),
    ] {
        let reply = tokio::time::timeout(
            Duration::from_secs(1),
            h.send(Method::POST, path, None, &headers, Some(&body)),
        )
        .await
        .expect("a throttled account request waited for the writer");
        assert_eq!(reply.status, 429);
        assert!(reply.header("retry-after").is_some());
    }
    drop(guard);
}

#[tokio::test]
async fn local_ticket_reuses_the_owner_cookie_without_a_second_device_or_notice() {
    let h = Harness::new().await;
    let state = h.server.shared();
    let (first, owner, _) = state.database(Control::mint_local_ticket).await.unwrap();
    let channel = fresh_id();
    let email = "owner@example.test";
    assert_eq!(
        h.admin_put(
            &format!("/v0/users/{}", owner.as_str()),
            &[("if-match", "\"1\"")],
            &json!({"name":"Owner","role":"admin","grants":[],"email":email}),
        )
        .await
        .status,
        200
    );
    assert_eq!(
        h.admin_put(
            &format!("/v0/notification-channels/{channel}"),
            &[("if-none-match", "*")],
            &json!({"name":"Account sender","type":"email","settings":{"email":{
                "method":"resend","from":"sender@example.test","to":"receiver@example.test","api_key":"fixture"
            }}}),
        )
        .await
        .status,
        201
    );
    assert_eq!(
        h.admin_put(
            "/v0/server-settings/account-email",
            &[],
            &json!({"channel_id":channel}),
        )
        .await
        .status,
        204
    );
    let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
    h.server.set_account_sign_in(
        Arc::new(move |to, email| {
            let send = send.clone();
            Box::pin(async move { send.send((to.email, email)).map_err(|_| Error::Unavailable) })
        }),
        |_| false,
    );

    let origin = ("origin", state.origin.as_str());
    let first = h
        .send(
            Method::POST,
            "/v0/sign-in/local-ticket",
            None,
            &[origin],
            Some(&json!({"ticket":first,"name":"Fixture browser"})),
        )
        .await;
    assert_eq!(first.status, 201);
    let cookie = (
        "cookie",
        first
            .header("set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap(),
    );
    let (to, notice) = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(to, email);
    assert!(matches!(notice, AccountEmail::SignedIn { admin: true, .. }));

    let devices = h
        .send(Method::GET, "/v0/devices", Some(&h.admin_token), &[], None)
        .await;
    let (next, _, _) = state.database(Control::mint_local_ticket).await.unwrap();
    let body = json!({"ticket":next,"name":"Fixture browser"});
    let repeat = h
        .send(
            Method::POST,
            "/v0/sign-in/local-ticket",
            None,
            &[origin, cookie],
            Some(&body),
        )
        .await;
    assert_eq!(repeat.status, 204);
    assert!(repeat.header("set-cookie").is_none());
    let after = h
        .send(Method::GET, "/v0/devices", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(after.body, devices.body);
    let session = h
        .send(Method::GET, "/v0/session", None, &[cookie], None)
        .await;
    assert_eq!(session.body["principal_id"], first.body["item"]["id"]);
    let used = h
        .send(
            Method::POST,
            "/v0/sign-in/local-ticket",
            None,
            &[origin, cookie],
            Some(&body),
        )
        .await;
    assert_eq!(used.status, 401);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), received.recv())
            .await
            .is_err()
    );
}

/// An MQTT receiver's password is kept on an edit for the same broker and login, and dropped when the broker changes.
#[tokio::test]
async fn mqtt_receiver_edit_keeps_the_password_for_the_same_login() {
    let h = Harness::new().await;
    let path = format!("/v0/notification-channels/{}", fresh_id());
    let mut put = json!({"name":"Home","type":"mqtt","settings":{"mqtt":{
        "host":"broker.local","port":1883,"tls":false,"username":"cameras","password":"fixture-password",
        "topic":"cameras/alerts"
    }}});
    let created = h.admin_put(&path, &[("If-None-Match", "*")], &put).await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(
        created.body["value"]["mqtt"],
        json!({"host":"broker.local","port":1883,"tls":false,"username":"cameras","password_set":true,
            "topic":"cameras/alerts","keep_picture":false})
    );
    put["settings"]["mqtt"]
        .as_object_mut()
        .unwrap()
        .remove("password");
    for (version, field, value, kept) in [
        (1, "topic", "cameras/other", true),
        (2, "host", "other.local", false),
    ] {
        put["settings"]["mqtt"][field] = json!(value);
        let changed = h
            .admin_put(&path, &[("If-Match", &format!("\"{version}\""))], &put)
            .await;
        assert_eq!(changed.status, 200, "{}", changed.body);
        assert_eq!(
            changed.body["value"]["mqtt"]["password_set"], kept,
            "{field}"
        );
    }
}

/// Homes stand side by side under one domain, so another home's server can add cookies of its own to what a browser sends.
#[test]
fn a_session_counts_only_in_a_cookie_that_no_other_host_could_have_set() {
    let read = |header: &'static str| session_cookie(header).map(|found| found.map(str::to_owned));
    let is = |header, wanted: Option<&str>| {
        assert_eq!(read(header).unwrap().as_deref(), wanted, "{header}");
    };
    is("", None);
    is(
        "other=1; __Host-sw_session=id.host-new",
        Some("id.host-new"),
    );
    is(
        "sw_session=theirs; __Host-sw_session=id.host-new; sw_session=more",
        Some("id.host-new"),
    );
    // From before the update, until it runs out.
    is("sw_session=id.old", Some("id.old"));
    // Somebody's newer session, put here by another host.
    is("sw_session=id.host-new", None);
    // One of the two is somebody else's. Signing in still works.
    is("sw_session=id.old; sw_session=theirs", None);
    assert!(read("__Host-sw_session=a; __Host-sw_session=b").is_err());
}
