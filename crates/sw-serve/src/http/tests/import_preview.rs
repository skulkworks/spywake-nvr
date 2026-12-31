//! POST /config/import-preview over HTTP: who may call it, its preconditions and key, the
//! 2 MiB budget, and that it changes nothing.
use super::*;

const TOML: &str = "application/toml";

/// The schema 2 export and its ETag.
async fn export(h: &Harness) -> (String, String) {
    let r = h
        .send(
            Method::GET,
            "/v0/configuration?schema=2",
            Some(&h.admin_token),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200);
    (
        r.header("etag").unwrap().to_owned(),
        String::from_utf8(r.raw_body.to_vec()).unwrap(),
    )
}

async fn preview(h: &Harness, token: &str, headers: &[(&str, &str)], text: &str) -> Reply {
    h.send_raw(
        Method::POST,
        "/v0/config/import-preview",
        Some(token),
        headers,
        Some((TOML, text.as_bytes().to_vec())),
    )
    .await
}

#[tokio::test]
async fn a_preview_answers_what_changes_writes_nothing_and_replays_its_key() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    let (etag, text) = export(&h).await;
    let renamed = text.replace("name = \"A\"", "name = \"Front\"");
    assert_ne!(renamed, text);
    let key = fresh_id();
    let headers = [
        ("If-Match", etag.as_str()),
        ("Idempotency-Key", key.as_str()),
    ];
    let first = preview(&h, &h.admin_token, &headers, &renamed).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.header("cache-control"), Some("no-store"));
    let version = etag.trim_matches('"').parse::<u64>().unwrap();
    assert_eq!(first.body["configuration_version"], version);
    assert_eq!(first.body["schema_version"], 2);
    assert_eq!(first.body["blockers"], json!([]));
    assert_eq!(
        first.body["changes"]["cameras"],
        json!([{"id": CAM_A, "name": "Front", "change": "changed", "parts": ["name"]}])
    );
    // Nothing changed: the ETag and the export are as they were.
    assert_eq!(export(&h).await, (etag.clone(), text.clone()));
    // The configuration moves on; the same key and file answer as before.
    h.add_camera(CAM_B, "B").await;
    let again = preview(&h, &h.admin_token, &headers, &renamed).await;
    assert_eq!((again.status, &again.body), (200, &first.body));
    // The same key with another file is refused, and so is the same file against another version: the receipt is
    // bound to If-Match.
    let other = preview(&h, &h.admin_token, &headers, &text).await;
    assert_eq!(
        (other.status, other.body["code"].as_str()),
        (409, Some("idempotency_mismatch"))
    );
    let (moved, _) = export(&h).await;
    let other = preview(
        &h,
        &h.admin_token,
        &[
            ("If-Match", moved.as_str()),
            ("Idempotency-Key", key.as_str()),
        ],
        &renamed,
    )
    .await;
    assert_eq!(
        (other.status, other.body["code"].as_str()),
        (409, Some("idempotency_mismatch"))
    );
    // A fresh key against the old ETag is stale, with the current version.
    let key = fresh_id();
    let stale = preview(
        &h,
        &h.admin_token,
        &[
            ("If-Match", etag.as_str()),
            ("Idempotency-Key", key.as_str()),
        ],
        &renamed,
    )
    .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["code"], "stale_version");
    let (now, _) = export(&h).await;
    assert_eq!(
        stale.body["current_version"],
        now.trim_matches('"').parse::<u64>().unwrap()
    );
    // Against the current ETag the old file leaves out B: a blocker, which the import refuses with the same code.
    let blocked = preview(
        &h,
        &h.admin_token,
        &[
            ("If-Match", now.as_str()),
            ("Idempotency-Key", key.as_str()),
        ],
        &renamed,
    )
    .await;
    assert_eq!(blocked.status, 200, "{}", blocked.body);
    assert_eq!(blocked.body["blockers"][0]["code"], "use_remove_action");
    assert_eq!(blocked.body["blockers"][0]["id"], CAM_B);
    let put = h
        .send_raw(
            Method::PUT,
            "/v0/configuration",
            Some(&h.admin_token),
            &[("If-Match", now.as_str())],
            Some((TOML, renamed.into_bytes())),
        )
        .await;
    assert_eq!(
        (put.status, put.body["code"].as_str()),
        (409, Some("use_remove_action"))
    );
}

#[tokio::test]
async fn a_preview_needs_if_match_a_key_and_a_toml_body() {
    let h = Harness::new().await;
    let (etag, text) = export(&h).await;
    let key = fresh_id();
    for (headers, status, code) in [
        (
            vec![("Idempotency-Key", key.as_str())],
            428,
            "precondition_required",
        ),
        (
            vec![("If-Match", etag.as_str())],
            428,
            "precondition_required",
        ),
        (
            vec![("If-Match", "W/\"1\""), ("Idempotency-Key", key.as_str())],
            412,
            "stale_version",
        ),
        // A preview is always of one version: If-None-Match is not accepted.
        (
            vec![("If-None-Match", "*"), ("Idempotency-Key", key.as_str())],
            428,
            "precondition_required",
        ),
    ] {
        let r = preview(&h, &h.admin_token, &headers, &text).await;
        assert_eq!(
            (r.status, r.body["code"].as_str()),
            (status, Some(code)),
            "{headers:?}"
        );
    }
    let r = h
        .send(
            Method::POST,
            "/v0/config/import-preview",
            Some(&h.admin_token),
            &[
                ("If-Match", etag.as_str()),
                ("Idempotency-Key", key.as_str()),
            ],
            Some(&json!({})),
        )
        .await;
    assert_eq!(
        (r.status, r.body["code"].as_str()),
        (400, Some("malformed"))
    );
    // GET is not a route.
    let r = h
        .send(
            Method::GET,
            "/v0/config/import-preview",
            Some(&h.admin_token),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 405);
}

#[tokio::test]
async fn a_preview_has_the_imports_2_mib_budget() {
    let h = Harness::new().await;
    let (etag, text) = export(&h).await;
    let limit = 2 * 1024 * 1024;
    // A file padded with a comment to the limit is read whole; one byte more is refused.
    let pad = |size: usize| format!("{text}#{}\n", "x".repeat(size - text.len() - 2));
    let at_limit = pad(limit);
    assert_eq!(at_limit.len(), limit);
    let key = fresh_id();
    let headers = [
        ("If-Match", etag.as_str()),
        ("Idempotency-Key", key.as_str()),
    ];
    let r = preview(&h, &h.admin_token, &headers, &at_limit).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let key = fresh_id();
    let headers = [
        ("If-Match", etag.as_str()),
        ("Idempotency-Key", key.as_str()),
    ];
    let r = preview(&h, &h.admin_token, &headers, &pad(limit + 1)).await;
    assert_eq!(
        (r.status, r.body["code"].as_str()),
        (413, Some("too_large"))
    );
}

#[tokio::test]
async fn a_viewer_and_a_key_get_403() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    let (etag, text) = export(&h).await;
    let grant = PutGrant {
        camera_id: id(CAM_A),
        live: true,
        playback: true,
        sound: false,
        talk: false,
    };
    let (_, key_token) = h.issue_viewer(vec![grant.clone()]).await;
    let device = super::viewing::viewer_device(&h, vec![grant]).await;
    for token in [&key_token, &device] {
        let key = fresh_id();
        let r = preview(
            &h,
            token,
            &[
                ("If-Match", etag.as_str()),
                ("Idempotency-Key", key.as_str()),
            ],
            &text,
        )
        .await;
        assert_eq!(
            (r.status, r.body["code"].as_str()),
            (403, Some("forbidden"))
        );
    }
}

/// A schema 2 file without `[credentials]` keeps the server's logins, and the
/// committed import keeps their password files too, so the camera's saved login still works.
#[tokio::test]
async fn an_import_without_logins_keeps_their_password_files() {
    let h = Harness::new().await;
    const LOGIN: &str = "c0000000-0000-4000-8000-00000000c146";
    let r = h
        .send(
            Method::PUT,
            &format!("/v0/credentials/{LOGIN}"),
            Some(&h.admin_token),
            &[("If-None-Match", "*")],
            Some(&json!({"name": "Yard login", "username": "viewer", "password": "s3cret"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    h.add_camera(CAM_A, "A").await;
    let path = format!("/v0/cameras/{CAM_A}");
    let current = h
        .send(Method::GET, &path, Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(current.status, 200, "{}", current.body);
    let mut camera = current.body["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    camera["credential_id"] = json!(LOGIN);
    let tag = current.header("etag").unwrap().to_owned();
    let r = h
        .send(
            Method::PUT,
            &path,
            Some(&h.admin_token),
            &[("If-Match", tag.as_str())],
            Some(&camera),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let shared = h.server.shared();
    let saved = || {
        let shared = shared.clone();
        async move {
            let saved = shared
                .read(|c| c.authorized(Credential::Owner, "unix", |a| a.saved_credentials()))
                .await
                .unwrap();
            let reference = saved
                .iter()
                .find(|s| s.id.as_str() == LOGIN)
                .and_then(|s| s.reference.clone())
                .expect("the login's password is saved");
            (reference.clone(), shared.secrets.get(&reference).unwrap())
        }
    };
    let before = saved().await;
    assert_eq!(before.1, ("viewer".to_owned(), "s3cret".to_owned()));

    let (etag, text) = export(&h).await;
    // The `[credentials...]` tables taken out, line by line (this crate reads no TOML).
    let mut skipping = false;
    let without: String = text
        .lines()
        .filter(|line| {
            if line.starts_with('[') {
                skipping = line.starts_with("[credentials");
            }
            !skipping
        })
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(
        text.contains(&format!("[credentials.\"{LOGIN}\"]"))
            || text.contains(&format!("[credentials.{LOGIN}]")),
        "{text}"
    );
    assert!(!without.contains("[credentials"), "{without}");
    assert!(
        without.contains(&format!("credential_id = \"{LOGIN}\"")),
        "{without}"
    );
    let key = fresh_id();
    let answer = preview(
        &h,
        &h.admin_token,
        &[
            ("If-Match", etag.as_str()),
            ("Idempotency-Key", key.as_str()),
        ],
        &without,
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(answer.body["blockers"], json!([]));
    assert_eq!(answer.body["changes"]["logins"], json!([]));
    assert_eq!(answer.body["passwords"], json!([]));
    let put = h
        .send_raw(
            Method::PUT,
            "/v0/configuration",
            Some(&h.admin_token),
            &[("If-Match", etag.as_str())],
            Some((TOML, without.into_bytes())),
        )
        .await;
    assert_eq!(put.status, 200, "{}", put.body);
    // The same file, still holding the password, and the camera still names the login.
    assert_eq!(saved().await, before);
    let after = h
        .send(Method::GET, &path, Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(after.body["value"]["credential_id"], LOGIN);
}

#[tokio::test]
async fn an_empty_text_list_round_trips_and_is_described_without_its_contents() {
    let h = Harness::new().await;
    h.add_camera(CAM_A, "A").await;
    let (current, with_defaults) = export(&h).await;
    let target = format!("/v0/cameras/{CAM_A}");
    let camera = h
        .send(Method::GET, &target, Some(&h.admin_token), &[], None)
        .await;
    let mut body = camera.body["value"].clone();
    body.as_object_mut()
        .unwrap()
        .remove("text_overlays_follow_defaults");
    body["text_overlays"] = json!([]);
    let cleared = h
        .admin_put(
            &target,
            &[("if-match", camera.header("etag").unwrap())],
            &body,
        )
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    let (now, empty) = export(&h).await;
    assert_ne!(now, current);
    assert!(empty.contains("text_overlays = []"));
    let key = fresh_id();
    let check = preview(
        &h,
        &h.admin_token,
        &[
            ("If-Match", now.as_str()),
            ("Idempotency-Key", key.as_str()),
        ],
        &with_defaults,
    )
    .await;
    assert_eq!(check.status, 200, "{}", check.body);
    assert_eq!(
        check.body["changes"]["cameras"][0]["parts"],
        json!(["text_overlays"])
    );
    assert!(!check.raw_body.windows(6).any(|bytes| bytes == b"{name}"));
    let imported = h
        .send_raw(
            Method::PUT,
            "/v0/configuration",
            Some(&h.admin_token),
            &[("If-Match", now.as_str())],
            Some((TOML, with_defaults.into_bytes())),
        )
        .await;
    assert_eq!(imported.status, 200, "{}", imported.body);
    let (etag, _) = export(&h).await;
    let imported = h
        .send_raw(
            Method::PUT,
            "/v0/configuration",
            Some(&h.admin_token),
            &[("If-Match", etag.as_str())],
            Some((TOML, empty.into_bytes())),
        )
        .await;
    assert_eq!(imported.status, 200, "{}", imported.body);
    let camera = h
        .send(Method::GET, &target, Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(camera.body["value"]["text_overlays"], json!([]));
}
