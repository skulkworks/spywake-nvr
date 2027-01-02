//! Versioned configuration resource routes under `/v0`.
//!
//! Undecided-input behaviour chosen to keep API invariants on `/v0/zones`, `/v0/masks`,
//! `/v0/analysis`, `/v0/cameras/{id}/analysis`, and `/v0/cameras/{id}/analysis/effective`:
//! - Unknown query parameters on `GET /v0/zones` and `GET /v0/masks` are ignored, matching
//!   `PageQuery` and the analysis read endpoints.
//! - An empty `camera_id` (`?camera_id=`) or non-UUID `camera_id` answers `400 malformed`.
//! - When `camera_id` is given on `GET /v0/zones` or `GET /v0/masks`, visibility is checked
//!   through the catalog resource before parsing `limit` or `cursor`, so an unknown camera (for
//!   admins and viewers alike), a concealed camera, or a retired camera for a live-only viewer
//!   always answers `404 not_found`.
//! - `GET /v0/cameras/{id}/analysis/effective` requires admin because
//!   `sw_control::Authorized::effective_analysis` enforces `self.admin()?`.

use super::*;
use sw_control::ResourceKind;

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route("/v0/cameras", get(handle))
        .route("/v0/cameras/{id}", get(handle).put(handle).delete(handle))
        .route("/v0/cameras/{id}/effective", get(handle))
        .route("/v0/cameras/{id}/state", put(handle))
        .route("/v0/cameras/{id}/removal", get(handle))
        .route("/v0/cameras/{id}/remove", post(handle))
        .route("/v0/cameras/{id}/health", get(handle))
        .route("/v0/cameras/{id}/analysis", get(handle).put(handle))
        .route("/v0/cameras/{id}/analysis/effective", get(handle))
        .route("/v0/catalog", get(handle))
        .route("/v0/defaults", get(handle).put(handle))
        .route("/v0/analysis", get(handle).put(handle))
        .route("/v0/zones", get(handle))
        .route("/v0/zones/{id}", get(handle).put(handle).delete(handle))
        .route("/v0/masks", get(handle))
        .route("/v0/masks/{id}", get(handle).put(handle).delete(handle))
        .route("/v0/templates", get(handle))
        .route("/v0/templates/{id}", get(handle).put(handle).delete(handle))
        .route("/v0/storage", get(handle))
        .route("/v0/storage/{id}", get(handle).put(handle).delete(handle))
        .route("/v0/configuration", get(handle).put(handle))
        .route("/v0/config/import-preview", post(handle))
        .route("/v0/viewing", get(handle).put(handle))
        .route("/v0/camera-order", get(handle).put(handle))
        .route("/v0/mode", get(handle).put(handle))
        .route("/v0/mode/switches", get(handle))
}

fn tagged<T: Serialize>(item: sw_api::Item<T>) -> Response {
    (
        [(header::ETAG, format!("\"{}\"", u64::from(item.version)))],
        Json(item),
    )
        .into_response()
}

fn put_response(
    a: &mut Authorized<'_>,
    kind: ResourceKind,
    id: &Id,
    i: &Input,
) -> Result<Response> {
    let condition = precondition(&i.headers)?;
    let item = if matches!(kind, ResourceKind::Analysis | ResourceKind::CameraAnalysis) {
        let fields = analysis_fields(i)?;
        a.put_analysis(kind, id, condition, i.json()?, fields)?
    } else {
        a.put_resource(kind, id, condition, i.json()?)?
    };
    let status = if matches!(condition, Condition::Create) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        [("x-resource-version", u64::from(item.version).to_string())],
        Json(item),
    )
        .into_response())
}

/// What an analysis PUT opts in to writing: `?fields=` with `preview` (the stills fields, capability analysis.preview)
/// and `record_classes` (capability analysis.record_classes), separated by commas. An absent `fields` asks for none;
/// any other value is malformed. Other query parameters are ignored, as elsewhere.
fn analysis_fields(i: &Input) -> Result<sw_control::AnalysisFields> {
    let q: sw_api::AnalysisWriteQuery = serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
        .map_err(|_| Error::Rule("malformed"))?;
    sw_control::AnalysisFields::parse(q.fields.as_deref())
}

/// Only the `camera_id` of `sw_api::CameraItemsQuery`, read first so camera visibility is checked
/// before `limit` and `cursor`; its type must stay the same as `CameraItemsQuery::camera_id`.
#[derive(serde::Deserialize)]
struct CameraIdOnly {
    camera_id: Option<Id>,
}

pub(super) fn dispatch(s: &Shared, a: &mut Authorized<'_>, i: &Input) -> Result<Option<Response>> {
    let parts: Vec<_> = i.uri.path().trim_start_matches('/').split('/').collect();
    let method = i.method.as_str();
    if parts == ["v0", "configuration"] {
        let mut dropped = None;
        let mut closing = None;
        let (version, body) = match method {
            "GET" => {
                let q: sw_api::ConfigurationQuery =
                    serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
                        .map_err(|_| Error::Rule("malformed"))?;
                a.export_config_schema(q.schema.unwrap_or(0))?
            }
            "PUT" => {
                // Media type names are case-insensitive and may carry parameters, as for JSON bodies.
                if !field(&i.headers, "content-type")?.is_some_and(|s| {
                    s.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("application/toml")
                }) {
                    return Err(Error::Rule("malformed"));
                }
                let before = a.footage_locations()?;
                let (exported, files) = a.import_config_files(
                    precondition(&i.headers)?,
                    std::str::from_utf8(&i.body).map_err(|_| Error::Rule("malformed"))?,
                )?;
                // A footage location the import drops is deleted as by DELETE: the same guard, in the same
                // transaction, and the answer waits for its archive to shut down.
                let after = a.footage_locations()?;
                let gone: Vec<Id> = before
                    .into_iter()
                    .map(|(id, _)| id)
                    .filter(|id| !after.iter().any(|(kept, _)| kept == id))
                    .collect();
                for id in &gone {
                    crate::removal::refuse_while_removing(a, &s.recorder, id)?;
                }
                if !gone.is_empty() {
                    closing = Some(Closing(gone));
                }
                dropped = Some(Dropped(files));
                exported
            }
            _ => return Err(Error::Rule("not_found")),
        };
        let (name, value) = if method == "GET" {
            ("etag", format!("\"{}\"", u64::from(version)))
        } else {
            ("x-resource-version", u64::from(version).to_string())
        };
        let mut r = (
            [
                ("content-type", "application/toml".to_string()),
                (name, value),
            ],
            body,
        )
            .into_response();
        if let Some(d) = dropped {
            r.extensions_mut().insert(d);
        }
        if let Some(c) = closing {
            r.extensions_mut().insert(c);
        }
        return Ok(Some(r));
    }
    if parts == ["v0", "viewing"] {
        return Ok(Some(match method {
            "GET" => tagged(a.viewing()?),
            "PUT" => {
                let item = a.put_viewing_json(precondition(&i.headers)?, i.json()?)?;
                (
                    [("x-resource-version", u64::from(item.version).to_string())],
                    Json(item),
                )
                    .into_response()
            }
            _ => return Err(Error::Rule("not_found")),
        }));
    }
    if parts == ["v0", "backup"] {
        return Ok(Some(match method {
            "GET" => tagged(a.backup_settings()?),
            "PUT" => {
                let settings = a.sent_backup_settings(i.json()?)?;
                let item = a.put_backup_settings(precondition(&i.headers)?, settings)?;
                (
                    [("x-resource-version", u64::from(item.version).to_string())],
                    Json(item),
                )
                    .into_response()
            }
            _ => return Err(Error::Rule("not_found")),
        }));
    }
    if parts == ["v0", "camera-order"] {
        return Ok(Some(match method {
            "GET" => tagged(a.camera_order()?),
            "PUT" => {
                let item = a.put_camera_order(precondition(&i.headers)?, i.json()?)?;
                (
                    [("x-resource-version", u64::from(item.version).to_string())],
                    Json(item),
                )
                    .into_response()
            }
            _ => return Err(Error::Rule("not_found")),
        }));
    }
    if parts == ["v0", "mode"] {
        return Ok(Some(match method {
            "GET" => tagged(a.mode()?),
            "PUT" => {
                let item = a.put_mode(&i.json()?)?;
                (
                    [("x-resource-version", u64::from(item.version).to_string())],
                    Json(item),
                )
                    .into_response()
            }
            _ => return Err(Error::Rule("not_found")),
        }));
    }
    if parts == ["v0", "mode", "switches"] {
        let q: sw_api::PageQuery = serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
            .map_err(|_| Error::Rule("malformed"))?;
        let page = a.mode_switches(q.limit.unwrap_or(50), q.cursor.as_deref())?;
        return Ok(Some(Json(page).into_response()));
    }
    let kind = match parts.get(1).copied() {
        Some("cameras") => ResourceKind::Camera,
        Some("storage") => ResourceKind::Storage,
        Some("templates") => ResourceKind::Template,
        Some("catalog") => ResourceKind::Catalog,
        Some("defaults") => ResourceKind::Defaults,
        Some("credentials") => ResourceKind::Credential,
        Some("zones") => ResourceKind::Zone,
        Some("masks") => ResourceKind::Mask,
        Some("analysis") => ResourceKind::Analysis,
        Some("notification-rules") => ResourceKind::NotificationRule,
        Some("notification-channels") => ResourceKind::NotificationChannel,
        // Its writes look at the disk and are handled before this (`backup::write`).
        Some("backup-places") => ResourceKind::BackupPlace,
        _ => return Ok(None),
    };
    if parts.len() == 2 && !matches!(kind, ResourceKind::Defaults | ResourceKind::Analysis) {
        let query = i.uri.query().unwrap_or("");
        if matches!(kind, ResourceKind::Zone | ResourceKind::Mask) {
            // Check camera visibility before parsing limit or cursor so a concealed or unknown
            // camera always answers 404 not_found regardless of the rest of the query.
            let only: CameraIdOnly =
                serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
            if let Some(camera) = only.camera_id.as_ref() {
                a.resource(ResourceKind::Catalog, camera)?;
            }
            let q: sw_api::CameraItemsQuery =
                serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
            return Ok(Some(
                Json(a.camera_items(
                    kind,
                    q.camera_id.as_ref(),
                    q.limit.unwrap_or(50),
                    q.cursor.as_deref(),
                )?)
                .into_response(),
            ));
        }
        if matches!(kind, ResourceKind::Camera | ResourceKind::Catalog) {
            let q: sw_api::CameraListQuery =
                serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
            return Ok(Some(
                Json(a.camera_list(
                    kind,
                    q.state.as_deref(),
                    q.limit.unwrap_or(50),
                    q.cursor.as_deref(),
                )?)
                .into_response(),
            ));
        }
        let q: PageQuery =
            serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
        return Ok(Some(
            Json(a.resources(kind, q.limit.unwrap_or(50), q.cursor.as_deref())?).into_response(),
        ));
    }
    let id = if matches!(kind, ResourceKind::Defaults | ResourceKind::Analysis) {
        a.installation().clone()
    } else {
        parts
            .get(2)
            .ok_or(Error::Rule("malformed"))?
            .to_string()
            .try_into()
            .map_err(|_| Error::Rule("malformed"))?
    };
    let tail = parts.get(3..).unwrap_or(&[]);
    let r = match (method, tail) {
        ("GET", ["effective"]) if kind == ResourceKind::Camera => {
            Json(a.effective(&id)?).into_response()
        }
        ("GET", ["health"]) if kind == ResourceKind::Camera => {
            tagged(a.resource(ResourceKind::Health, &id)?)
        }
        ("GET", ["analysis"]) if kind == ResourceKind::Camera => {
            tagged(a.resource(ResourceKind::CameraAnalysis, &id)?)
        }
        ("PUT", ["analysis"]) if kind == ResourceKind::Camera => {
            put_response(a, ResourceKind::CameraAnalysis, &id, i)?
        }
        ("PUT", ["state"]) if kind == ResourceKind::Camera => {
            let condition = precondition(&i.headers)?;
            let item = a.put_camera_state(&id, condition, camera_state(i)?)?;
            (
                [("x-resource-version", u64::from(item.version).to_string())],
                Json(item),
            )
                .into_response()
        }
        ("GET", ["analysis", "effective"]) if kind == ResourceKind::Camera => {
            Json(a.effective_analysis(&id)?).into_response()
        }
        ("PUT", []) if kind == ResourceKind::NotificationRule => {
            let condition = precondition(&i.headers)?;
            let item = a.put_rule(&id, condition, i.json()?)?;
            let status = if matches!(condition, Condition::Create) {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (
                status,
                [("x-resource-version", u64::from(item.version).to_string())],
                Json(item),
            )
                .into_response()
        }
        ("DELETE", []) if kind == ResourceKind::NotificationRule => {
            Json(a.delete_rule(&id, precondition(&i.headers)?)?).into_response()
        }
        // Channel writes carry secrets and are handled before this (`notifications::write`).
        ("PUT" | "DELETE", []) if kind == ResourceKind::NotificationChannel => {
            return Err(Error::Rule("not_found"));
        }
        ("GET", []) => tagged(a.resource(kind, &id)?),
        ("DELETE", []) if kind == ResourceKind::Storage => {
            crate::removal::refuse_while_removing(a, &s.recorder, &id)?;
            let mut r =
                Json(a.delete_resource(kind, &id, precondition(&i.headers)?)?).into_response();
            r.extensions_mut().insert(Closing(vec![id.clone()]));
            r
        }
        ("DELETE", []) => {
            Json(a.delete_resource(kind, &id, precondition(&i.headers)?)?).into_response()
        }
        ("PUT", []) => put_response(a, kind, &id, i)?,
        _ => return Err(Error::Rule("not_found")),
    };
    Ok(Some(r))
}

/// A settings file in the body of POST /config/import-preview: `application/toml` (media type names are
/// case-insensitive and may carry parameters, as for JSON bodies), in UTF-8, as PUT /configuration checks it.
pub(super) fn toml_body(i: &Input) -> Result<&str> {
    if !field(&i.headers, "content-type")?.is_some_and(|s| {
        s.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/toml")
    }) {
        return Err(Error::Rule("malformed"));
    }
    std::str::from_utf8(&i.body).map_err(|_| Error::Rule("malformed"))
}

/// The body of PUT /cameras/{id}/state: `{"state": ...}` and nothing else (malformed otherwise); a state the
/// server does not know is 422 invalid_value.
fn camera_state(i: &Input) -> Result<sw_api::CameraState> {
    let body: serde_json::Map<String, serde_json::Value> = i.json()?;
    match (body.len(), body.get("state")) {
        (1, Some(serde_json::Value::String(name))) => {
            sw_api::CameraState::parse(name).ok_or(Error::Rule("invalid_value"))
        }
        _ => Err(Error::Rule("malformed")),
    }
}

/// Storage locations whose deletion committed, by DELETE or by an import that dropped them: the answer waits for the
/// server to close their archives.
#[derive(Clone)]
pub(super) struct Closing(pub Vec<Id>);

/// The secret files an accepted configuration import left without a credential, removed once it has committed.
#[derive(Clone)]
pub(super) struct Dropped(pub Vec<String>);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Server;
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
        net::{IpAddr, Ipv4Addr},
        os::unix::fs::PermissionsExt,
    };
    use sw_api::{
        Delivery, IssueKey, PutCamera, PutGrant, PutProfiles, PutUser, Redeem, Role as ApiRole,
    };
    use tempfile::TempDir;
    use uuid::Uuid;

    const CAM_A: &str = "00000000-0000-4000-8000-00000000000a";
    const CAM_B: &str = "00000000-0000-4000-8000-00000000000b";
    const UNKNOWN_ID: &str = "00000000-0000-4000-8000-0000000000ff";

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
        body: Value,
    }

    impl Reply {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).and_then(|v| v.to_str().ok())
        }
    }

    struct Harness {
        _dir: TempDir,
        server: Server,
        admin_token: String,
    }

    impl Harness {
        async fn new() -> Self {
            let dir = TempDir::new().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let socket = dir.path().join("spywake.sock");
            let server = Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
                .await
                .unwrap();

            // Bootstrap an admin device bearer token so tests exercise TLS bearer auth as admin.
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

        async fn issue_viewer_token(&self, grants: Vec<PutGrant>) -> String {
            let user_id = id(&fresh_id());
            let receipt_key = id(&fresh_id());
            self.server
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
                .unwrap()
        }

        async fn send(
            &self,
            method: Method,
            target: &str,
            bearer: Option<&str>,
            headers: &[(&str, &str)],
            body: Option<&Value>,
        ) -> Reply {
            let peer = Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST));
            let app = crate::http::routes()
                .with_state(self.server.shared())
                .layer(Extension(peer));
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
                .header(header::HOST, "localhost")
                .header(header::CONNECTION, "close");
            if let Some(token) = bearer {
                req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            let payload = match body {
                Some(v) => {
                    req = req.header(header::CONTENT_TYPE, "application/json");
                    Body::from(serde_json::to_vec(v).unwrap())
                }
                None => Body::empty(),
            };
            let response = sender
                .send_request(req.body(payload).unwrap())
                .await
                .unwrap();
            let status = response.status().as_u16();
            let resp_headers = response.headers().clone();
            let bytes = to_bytes(Body::new(response.into_body()), 8 * 1024 * 1024)
                .await
                .unwrap();
            drop(sender);
            let _ = client_task.await;
            let _ = server_task.await;
            let body: Value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            };
            Reply {
                status,
                headers: resp_headers,
                body,
            }
        }

        async fn admin_get(&self, target: &str) -> Reply {
            self.send(Method::GET, target, Some(&self.admin_token), &[], None)
                .await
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

        async fn admin_delete(&self, target: &str, headers: &[(&str, &str)]) -> Reply {
            self.send(
                Method::DELETE,
                target,
                Some(&self.admin_token),
                headers,
                None,
            )
            .await
        }
    }

    #[tokio::test]
    async fn zone_create_read_list_delete() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let zid = fresh_id();
        let path = format!("/v0/zones/{zid}");

        let created = h
            .admin_put(
                &path,
                &[("If-None-Match", "*")],
                &zone_body(CAM_A, "Driveway"),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.body);
        assert_eq!(created.body["id"], zid);
        assert_eq!(created.body["version"], 1);
        assert_eq!(created.header("x-resource-version"), Some("1"));

        let got = h.admin_get(&path).await;
        assert_eq!(got.status, 200, "{}", got.body);
        assert_eq!(got.header("etag"), Some("\"1\""));
        assert_eq!(got.body, created.body);

        let listed = h.admin_get(&format!("/v0/zones?camera_id={CAM_A}")).await;
        assert_eq!(listed.status, 200, "{}", listed.body);
        let items = listed.body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], created.body);
        assert!(listed.body["next_cursor"].is_null());

        let deleted = h.admin_delete(&path, &[("If-Match", "\"1\"")]).await;
        assert_eq!(deleted.status, 200, "{}", deleted.body);
        assert_eq!(deleted.body["id"], zid);
        assert_eq!(deleted.body["version"], 2);

        let after = h.admin_get(&path).await;
        assert_eq!(after.status, 404, "{}", after.body);
        assert_eq!(after.body["code"], "not_found");
    }

    #[tokio::test]
    async fn viewer_reads_zones_of_permitted_cameras_only() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let za = fresh_id();
        let zb = fresh_id();
        assert_eq!(
            h.admin_put(
                &format!("/v0/zones/{za}"),
                &[("If-None-Match", "*")],
                &zone_body(CAM_A, "Zone A"),
            )
            .await
            .status,
            201
        );
        assert_eq!(
            h.admin_put(
                &format!("/v0/zones/{zb}"),
                &[("If-None-Match", "*")],
                &zone_body(CAM_B, "Zone B"),
            )
            .await
            .status,
            201
        );

        let viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;

        let list = h
            .send(Method::GET, "/v0/zones", Some(&viewer), &[], None)
            .await;
        assert_eq!(list.status, 200, "{}", list.body);
        let items = list.body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], za);

        let get_a = h
            .send(
                Method::GET,
                &format!("/v0/zones/{za}"),
                Some(&viewer),
                &[],
                None,
            )
            .await;
        assert_eq!(get_a.status, 200, "{}", get_a.body);

        let get_b = h
            .send(
                Method::GET,
                &format!("/v0/zones/{zb}"),
                Some(&viewer),
                &[],
                None,
            )
            .await;
        assert_eq!(get_b.status, 404, "{}", get_b.body);
        assert_eq!(get_b.body["code"], "not_found");
    }

    #[tokio::test]
    async fn viewer_cannot_write() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;

        let zid = fresh_id();
        let reply = h
            .send(
                Method::PUT,
                &format!("/v0/zones/{zid}"),
                Some(&viewer),
                &[("If-None-Match", "*")],
                Some(&zone_body(CAM_A, "Blocked")),
            )
            .await;
        assert_eq!(reply.status, 403, "{}", reply.body);
        assert_eq!(reply.body["code"], "forbidden");
    }

    #[tokio::test]
    async fn masks_round_trip_applies_to() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let mid = fresh_id();
        let path = format!("/v0/masks/{mid}");

        let created = h
            .admin_put(
                &path,
                &[("If-None-Match", "*")],
                &mask_body(CAM_A, "Tree", "motion_and_detection"),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.body);
        assert_eq!(created.header("x-resource-version"), Some("1"));
        assert_eq!(created.body["value"]["applies_to"], "motion_and_detection");

        let got = h.admin_get(&path).await;
        assert_eq!(got.status, 200, "{}", got.body);
        assert_eq!(got.header("etag"), Some("\"1\""));
        assert_eq!(got.body, created.body);

        let bad_id = fresh_id();
        let bad = h
            .admin_put(
                &format!("/v0/masks/{bad_id}"),
                &[("If-None-Match", "*")],
                &mask_body(CAM_A, "Bad", "both"),
            )
            .await;
        assert_eq!(bad.status, 400, "{}", bad.body);
        assert_eq!(bad.body["code"], "malformed");
    }

    #[tokio::test]
    async fn rule_error_is_422() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let zid = fresh_id();
        let bowtie = json!({
            "camera_id": CAM_A,
            "name": "Bowtie",
            "polygon": [
                {"x": 0.1, "y": 0.1},
                {"x": 0.9, "y": 0.9},
                {"x": 0.9, "y": 0.1},
                {"x": 0.1, "y": 0.9}
            ],
            "classes": []
        });

        let reply = h
            .admin_put(
                &format!("/v0/zones/{zid}"),
                &[("If-None-Match", "*")],
                &bowtie,
            )
            .await;
        assert_eq!(reply.status, 422, "{}", reply.body);
        assert_eq!(reply.body["code"], "invalid_value");
        // The refusal names the field and the check that refused it.
        assert_eq!(reply.body["field"], "polygon", "{}", reply.body);
        assert_eq!(reply.body["reason"], "crossing_edges", "{}", reply.body);
    }

    #[tokio::test]
    async fn stale_if_match_is_412() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let zid = fresh_id();
        let path = format!("/v0/zones/{zid}");

        assert_eq!(
            h.admin_put(&path, &[("If-None-Match", "*")], &zone_body(CAM_A, "V1"))
                .await
                .status,
            201
        );
        let updated = h
            .admin_put(&path, &[("If-Match", "\"1\"")], &zone_body(CAM_A, "V2"))
            .await;
        assert_eq!(updated.status, 200, "{}", updated.body);
        assert_eq!(updated.header("x-resource-version"), Some("2"));

        let stale = h
            .admin_put(&path, &[("If-Match", "\"1\"")], &zone_body(CAM_A, "Stale"))
            .await;
        assert_eq!(stale.status, 412, "{}", stale.body);
        assert_eq!(stale.body["code"], "stale_version");
        assert_eq!(stale.body["current_version"], 2);
    }

    #[tokio::test]
    async fn analysis_needs_admin() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;

        let reply = h
            .send(Method::GET, "/v0/analysis", Some(&viewer), &[], None)
            .await;
        assert_eq!(reply.status, 403, "{}", reply.body);
        assert_eq!(reply.body["code"], "forbidden");
    }

    #[tokio::test]
    async fn analysis_and_camera_overrides_round_trip() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        let viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;

        let got = h.admin_get("/v0/analysis").await;
        assert_eq!(got.status, 200, "{}", got.body);
        assert_eq!(got.header("etag"), Some("\"1\""));
        assert_eq!(got.body["value"]["defaults"]["schedule"], "steady-1");
        assert!(got.body["value"]["detector"]["model"].is_null());

        let mut next = got.body["value"].clone();
        next.as_object_mut().unwrap().remove("models");
        next["defaults"]["schedule"] = json!("gate");
        let put = h
            .admin_put("/v0/analysis", &[("If-Match", "\"1\"")], &next)
            .await;
        assert_eq!(put.status, 200, "{}", put.body);
        assert_eq!(put.header("x-resource-version"), Some("2"));
        assert_eq!(put.body["value"]["defaults"]["schedule"], "gate");

        // Missing If-Match -> 428; stale If-Match -> 412; uninstalled model -> 422; models key -> 400.
        let no_pre = h.admin_put("/v0/analysis", &[], &next).await;
        assert_eq!(no_pre.status, 428, "{}", no_pre.body);
        assert_eq!(no_pre.body["code"], "precondition_required");

        let stale = h
            .admin_put("/v0/analysis", &[("If-Match", "\"1\"")], &next)
            .await;
        assert_eq!(stale.status, 412, "{}", stale.body);
        assert_eq!(stale.body["code"], "stale_version");

        let mut bad_model = next.clone();
        bad_model["detector"]["model"] = json!("missing@1");
        let bad_model_resp = h
            .admin_put("/v0/analysis", &[("If-Match", "\"2\"")], &bad_model)
            .await;
        assert_eq!(bad_model_resp.status, 422, "{}", bad_model_resp.body);
        assert_eq!(bad_model_resp.body["code"], "invalid_value");
        assert!(bad_model_resp.body["field"].is_null());

        let mut with_models = next.clone();
        with_models["models"] = json!([]);
        let with_models_resp = h
            .admin_put("/v0/analysis", &[("If-Match", "\"2\"")], &with_models)
            .await;
        assert_eq!(with_models_resp.status, 400, "{}", with_models_resp.body);
        assert_eq!(with_models_resp.body["code"], "malformed");

        // Per-camera analysis overrides and effective analysis.
        let cam_path = format!("/v0/cameras/{CAM_A}/analysis");
        let eff_path = format!("/v0/cameras/{CAM_A}/analysis/effective");
        let ca_get = h.admin_get(&cam_path).await;
        assert_eq!(ca_get.status, 200, "{}", ca_get.body);
        assert_eq!(ca_get.header("etag"), Some("\"1\""));
        assert_eq!(ca_get.body["value"], json!({}));

        let ca_put = h
            .admin_put(
                &cam_path,
                &[("If-Match", "\"1\"")],
                &json!({"schedule": "always-10"}),
            )
            .await;
        assert_eq!(ca_put.status, 200, "{}", ca_put.body);
        assert_eq!(ca_put.header("x-resource-version"), Some("2"));
        assert_eq!(ca_put.body["value"], json!({"schedule": "always-10"}));

        let null_override = h
            .admin_put(
                &cam_path,
                &[("If-Match", "\"2\"")],
                &json!({"display_aspect": null}),
            )
            .await;
        assert_eq!(null_override.status, 422, "{}", null_override.body);
        assert_eq!(null_override.body["code"], "invalid_value");

        let eff = h.admin_get(&eff_path).await;
        assert_eq!(eff.status, 200, "{}", eff.body);
        assert_eq!(eff.body["camera_id"], CAM_A);
        assert_eq!(eff.body["values"]["schedule"], "always-10");
        assert_eq!(eff.body["sources"]["schedule"], "camera");
        assert_eq!(eff.body["sources"]["source"], "server");

        // Missing camera answers 404.
        let miss_ca = h
            .admin_get(&format!("/v0/cameras/{UNKNOWN_ID}/analysis"))
            .await;
        assert_eq!(miss_ca.status, 404, "{}", miss_ca.body);
        let miss_eff = h
            .admin_get(&format!("/v0/cameras/{UNKNOWN_ID}/analysis/effective"))
            .await;
        assert_eq!(miss_eff.status, 404, "{}", miss_eff.body);

        // Viewer cannot read or write /cameras/{id}/analysis or PUT /analysis.
        for (method, path) in [
            (Method::PUT, "/v0/analysis"),
            (Method::GET, cam_path.as_str()),
            (Method::PUT, cam_path.as_str()),
            (Method::GET, eff_path.as_str()),
        ] {
            let r = h.send(method, path, Some(&viewer), &[], None).await;
            assert_eq!(r.status, 403, "{path}: {}", r.body);
        }
    }

    #[tokio::test]
    async fn camera_visibility_precedes_query_checks() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;

        let live_a = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;
        let playback_a = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: false,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;

        // Hidden or unknown camera answers 404 before limit/cursor parsing or bounds checks.
        for path in [
            format!("/v0/zones?camera_id={CAM_B}&limit=bogus"),
            format!("/v0/zones?camera_id={UNKNOWN_ID}&limit=bogus"),
            format!("/v0/masks?camera_id={CAM_B}&limit=0"),
            format!("/v0/masks?camera_id={UNKNOWN_ID}&limit=201"),
        ] {
            let r = h.send(Method::GET, &path, Some(&live_a), &[], None).await;
            assert_eq!(r.status, 404, "{path}: {}", r.body);
            assert_eq!(r.body["code"], "not_found");
        }

        // Admin querying an unknown camera also answers 404 before other query checks.
        let admin_unknown = h
            .admin_get(&format!("/v0/zones?camera_id={UNKNOWN_ID}&limit=bogus"))
            .await;
        assert_eq!(admin_unknown.status, 404, "{}", admin_unknown.body);
        assert_eq!(admin_unknown.body["code"], "not_found");

        // Permitted camera parses the rest of the query normally.
        let bad_limit = h
            .send(
                Method::GET,
                &format!("/v0/zones?camera_id={CAM_A}&limit=bogus"),
                Some(&live_a),
                &[],
                None,
            )
            .await;
        assert_eq!(bad_limit.status, 400, "{}", bad_limit.body);
        assert_eq!(bad_limit.body["code"], "malformed");

        let zero_limit = h
            .send(
                Method::GET,
                &format!("/v0/zones?camera_id={CAM_A}&limit=0"),
                Some(&live_a),
                &[],
                None,
            )
            .await;
        assert_eq!(zero_limit.status, 422, "{}", zero_limit.body);
        assert_eq!(zero_limit.body["code"], "invalid_value");

        // Malformed or empty camera_id answers 400 malformed.
        for path in ["/v0/zones?camera_id=", "/v0/zones?camera_id=not-a-uuid"] {
            let r = h.send(Method::GET, path, Some(&live_a), &[], None).await;
            assert_eq!(r.status, 400, "{path}: {}", r.body);
            assert_eq!(r.body["code"], "malformed");
        }

        // DELETE does not remove a camera: refused, and A still answers.
        let del_cam = h
            .admin_delete(&format!("/v0/cameras/{CAM_A}"), &[("If-Match", "\"1\"")])
            .await;
        assert_eq!(del_cam.status, 409, "{}", del_cam.body);
        assert_eq!(del_cam.body["code"], "use_remove_action");
        let kept = h
            .send(
                Method::GET,
                &format!("/v0/zones?camera_id={CAM_A}"),
                Some(&live_a),
                &[],
                None,
            )
            .await;
        assert_eq!(kept.status, 200, "{}", kept.body);

        // Camera A is removed by its own action: every viewer gets 404, before the bogus
        // limit is read.
        let key = fresh_id();
        let removed = h
            .send(
                Method::POST,
                &format!("/v0/cameras/{CAM_A}/remove"),
                Some(&h.admin_token),
                &[("If-Match", "\"1\""), ("Idempotency-Key", &key)],
                None,
            )
            .await;
        assert_eq!(removed.status, 200, "{}", removed.body);

        let retired_live = h
            .send(
                Method::GET,
                &format!("/v0/zones?camera_id={CAM_A}&limit=bogus"),
                Some(&live_a),
                &[],
                None,
            )
            .await;
        assert_eq!(retired_live.status, 404, "{}", retired_live.body);
        assert_eq!(retired_live.body["code"], "not_found");

        let retired_playback = h
            .send(
                Method::GET,
                &format!("/v0/zones?camera_id={CAM_A}"),
                Some(&playback_a),
                &[],
                None,
            )
            .await;
        assert_eq!(retired_playback.status, 404, "{}", retired_playback.body);
        assert_eq!(retired_playback.body["code"], "not_found");
    }

    #[tokio::test]
    async fn zone_and_mask_pagination_and_edge_cases() {
        let h = Harness::new().await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;

        let z1 = fresh_id();
        let z2 = fresh_id();
        assert_eq!(
            h.admin_put(
                &format!("/v0/zones/{z1}"),
                &[("If-None-Match", "*")],
                &zone_body(CAM_A, "  Trimmed  "),
            )
            .await
            .status,
            201
        );
        let got_z1 = h.admin_get(&format!("/v0/zones/{z1}")).await;
        assert_eq!(got_z1.body["value"]["name"], "Trimmed");

        assert_eq!(
            h.admin_put(
                &format!("/v0/zones/{z2}"),
                &[("If-None-Match", "*")],
                &zone_body(CAM_A, "Second"),
            )
            .await
            .status,
            201
        );

        let page1 = h
            .admin_get(&format!("/v0/zones?camera_id={CAM_A}&limit=1"))
            .await;
        assert_eq!(page1.status, 200, "{}", page1.body);
        assert_eq!(page1.body["items"].as_array().unwrap().len(), 1);
        let cursor = page1.body["next_cursor"].as_str().unwrap().to_owned();

        let page2 = h
            .admin_get(&format!(
                "/v0/zones?camera_id={CAM_A}&limit=1&cursor={cursor}"
            ))
            .await;
        assert_eq!(page2.status, 200, "{}", page2.body);
        assert_eq!(page2.body["items"].as_array().unwrap().len(), 1);
        assert!(page2.body["next_cursor"].is_null());

        // Cursor bound to camera A is rejected for camera B.
        let wrong_scope = h
            .admin_get(&format!(
                "/v0/zones?camera_id={CAM_B}&limit=1&cursor={cursor}"
            ))
            .await;
        assert_eq!(wrong_scope.status, 400, "{}", wrong_scope.body);
        assert_eq!(wrong_scope.body["code"], "invalid_cursor");

        // Precondition edge cases on PUT and DELETE.
        let no_pre = h
            .admin_put(&format!("/v0/zones/{z1}"), &[], &zone_body(CAM_A, "X"))
            .await;
        assert_eq!(no_pre.status, 428, "{}", no_pre.body);
        assert_eq!(no_pre.body["code"], "precondition_required");

        let del_no_pre = h.admin_delete(&format!("/v0/zones/{z1}"), &[]).await;
        assert_eq!(del_no_pre.status, 428, "{}", del_no_pre.body);

        let del_star = h
            .admin_delete(&format!("/v0/zones/{z1}"), &[("If-None-Match", "*")])
            .await;
        assert_eq!(del_star.status, 400, "{}", del_star.body);
        assert_eq!(del_star.body["code"], "malformed");

        // Masks list + viewer visibility + delete.
        let m1 = fresh_id();
        assert_eq!(
            h.admin_put(
                &format!("/v0/masks/{m1}"),
                &[("If-None-Match", "*")],
                &mask_body(CAM_A, "Clock", "motion"),
            )
            .await
            .status,
            201
        );
        let viewer_a = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;
        let masks_list = h
            .send(
                Method::GET,
                &format!("/v0/masks?camera_id={CAM_A}"),
                Some(&viewer_a),
                &[],
                None,
            )
            .await;
        assert_eq!(masks_list.status, 200, "{}", masks_list.body);
        assert_eq!(masks_list.body["items"].as_array().unwrap().len(), 1);
        assert_eq!(masks_list.body["items"][0]["id"], m1);

        let del_mask = h
            .admin_delete(&format!("/v0/masks/{m1}"), &[("If-Match", "\"1\"")])
            .await;
        assert_eq!(del_mask.status, 200, "{}", del_mask.body);
    }
}
