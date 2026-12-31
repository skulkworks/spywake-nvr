//! Visits to a demo server, over HTTP.
use super::*;
use crate::visits::{PATH, limits};

/// All that a visit may ask for. Whoever adds a route finds it refused, and decides here and in `visits::ALLOWED` whether
/// strangers may have it.
const READS: &[&str] = &[
    "/activity",
    "/activity/days",
    "/camera-order",
    "/cameras/{id}/coverage",
    "/cameras/{id}/enhanced",
    "/cameras/{id}/export",
    "/cameras/{id}/frame",
    "/cameras/{id}/health",
    "/cameras/{id}/picture",
    "/cameras/{id}/pictures",
    "/cameras/{id}/stills",
    "/cameras/{id}/stills/nearest",
    "/cameras/{id}/stills/{time_us}",
    "/cameras/{id}/tracks",
    "/catalog",
    "/coverage",
    "/events",
    "/incidents",
    "/incidents/search",
    "/incidents/{id}",
    "/info",
    "/masks",
    "/masks/{id}",
    "/media",
    "/movement",
    "/session",
    "/snapshot",
    "/snapshots/{id}",
    "/tracks/{id}",
    "/viewing",
    "/zones",
    "/zones/{id}",
];
/// The end of the visit itself, another in its place, and a picture to enlarge, of which nothing is kept.
const WRITES: &[(&str, &str)] = &[
    ("post", "/cameras/{id}/enhanced"),
    ("post", "/logout"),
    ("post", "/visits"),
];

impl Harness {
    async fn demo() -> Self {
        let h = Self::new().await;
        h.server.be_a_demo().await;
        h.add_camera(CAM_A, "Front Door").await;
        h
    }

    async fn visit_from(&self, address: [u8; 4]) -> Reply {
        let body = json!({"delivery": "bearer"});
        let body = Some(("application/json", serde_json::to_vec(&body).unwrap()));
        self.send_from(address.into(), Method::POST, PATH, None, &[], body)
            .await
    }

    async fn visit(&self) -> String {
        let reply = self.visit_from([127, 0, 0, 1]).await;
        assert_eq!(reply.status, 201, "{}", reply.body);
        reply.body["token"].as_str().unwrap().to_owned()
    }
}

/// The boundary test in `sw-server` holds that the document has every route of the API, so this goes through all of them.
#[tokio::test]
async fn every_route_a_visit_may_ask_for_is_listed() {
    let h = Harness::demo().await;
    let doc: Value =
        serde_json::from_str(include_str!("../../../../sw-api/generated/openapi.json")).unwrap();
    let mut seen = 0;
    for path in doc["paths"].as_object().unwrap().keys() {
        let url = path
            .replace("{id}", CAM_B)
            .replace("{environment}", "production")
            .replace("{time_us}", "1");
        let url = format!("/v0{}", url.replace(['{', '}'], ""));
        // Every method, also those the route doesn't have.
        for method in ["get", "head", "put", "post", "delete", "patch"] {
            let visit = h.server.shared().demo_token();
            let name = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
            let reply = h.send(name, &url, Some(&visit), &[], None).await;
            let read = matches!(method, "get" | "head") && READS.contains(&path.as_str());
            let listed = read || WRITES.contains(&(method, path));
            let refused = reply.status == 403
                && (method == "head" || reply.body["reason"] == "demo")
                && reply.header("x-error-code") == Some("forbidden");
            assert_eq!(
                refused, !listed,
                "{method} {path}: {} {}",
                reply.status, reply.body
            );
            assert_ne!(reply.status, 401, "{method} {path}");
            seen += usize::from(listed);
        }
    }
    assert_eq!(
        seen,
        2 * READS.len() + WRITES.len(),
        "a listed route is gone"
    );
    // What isn't there yet is refused as well.
    let token = h.visit().await;
    let new = h
        .send(Method::PUT, "/v0/thought-of-later", Some(&token), &[], None)
        .await;
    assert_eq!((new.status, &new.body["reason"]), (403, &json!("demo")));
    // None of this is for people with an account.
    let own = h
        .send(Method::GET, "/v0/users", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(own.status, 200);
    let info = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(info.body.get("demo"), None);
}

#[tokio::test]
async fn a_visitor_sees_the_cameras_and_nothing_private() {
    let h = Harness::demo().await;
    let mode = json!({"mode": "away", "now": true});
    let put = h
        .send(
            Method::PUT,
            "/v0/mode",
            Some(&h.admin_token),
            &[],
            Some(&mode),
        )
        .await;
    assert_eq!(put.status, 200, "{}", put.body);
    let token = h.visit().await;
    let get = async |path: &str| {
        h.send(Method::GET, path, Some(&token), &[], None)
            .await
            .body
    };

    let session = get("/v0/session").await;
    assert_eq!(session["role"], "viewer");
    assert_eq!(
        session["grants"],
        json!([{"camera_id": CAM_A, "live": true, "playback": true, "sound": true}])
    );
    let info = get("/v0/info").await;
    assert_eq!(info["demo"], true);
    assert_eq!(info["limits"]["export_max_duration_us"], limits::EXPORT_US);
    for capability in ["connection.v1", "camera.talk", "notifications.apple"] {
        assert!(
            !info["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(capability))
        );
    }
    let snapshot = get("/v0/snapshot?limit=200").await;
    let kinds: BTreeSet<&str> = snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["resource"]["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains("catalog"));
    for kind in ["device", "user", "camera", "credential", "storage", "mode"] {
        assert!(!kinds.contains(kind), "{kind}");
    }
    // The switch was made by "Owner" on "admin-device".
    let text = snapshot.to_string();
    for private in ["Owner", "admin-device", "rtsp://", "127.0.0.1"] {
        assert!(!text.contains(private), "{private} in {text}");
    }
    // A camera that comes later is there too, and the client is told to begin again.
    h.add_camera(CAM_B, "Side Gate").await;
    let again = get("/v0/snapshot?limit=200").await;
    assert_ne!(again["generation"], snapshot["generation"]);
    assert_eq!(
        get("/v0/session").await["grants"].as_array().unwrap().len(),
        2
    );
}

#[tokio::test]
async fn a_visit_is_over_when_it_is_left() {
    let h = Harness::demo().await;
    let token = h.visit().await;
    let left = h
        .send(Method::POST, "/v0/logout", Some(&token), &[], None)
        .await;
    assert_eq!(left.status, 204);
    let after = h
        .send(Method::GET, "/v0/session", Some(&token), &[], None)
        .await;
    // The client can tell that a new visit can be had here.
    assert_eq!((after.status, &after.body["reason"]), (401, &json!("demo")));
}

#[tokio::test]
async fn a_browser_gets_its_visit_as_a_cookie_for_a_day() {
    let h = Harness::demo().await;
    let body = json!({"delivery": "cookie"});
    let without = h.send(Method::POST, PATH, None, &[], Some(&body)).await;
    assert_eq!(without.status, 403);
    let elsewhere = [("origin", "https://elsewhere.example")];
    let other = h
        .send(Method::POST, PATH, None, &elsewhere, Some(&body))
        .await;
    assert_eq!(other.status, 403);
    let origin = h.server.shared().origin.clone();
    let own = [("origin", origin.as_str())];
    let reply = h.send(Method::POST, PATH, None, &own, Some(&body)).await;
    assert_eq!(reply.status, 201, "{}", reply.body);
    assert_eq!(reply.body["token"], Value::Null);
    let cookie = reply.header("set-cookie").unwrap().to_owned();
    for part in [
        "Path=/",
        "Secure",
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=86400",
    ] {
        assert!(cookie.contains(part), "{cookie}");
    }
    let cookie = cookie.split(';').next().unwrap();
    let headers = [("cookie", cookie)];
    let session = h
        .send(Method::GET, "/v0/session", None, &headers, None)
        .await;
    assert_eq!(session.status, 200);
    // The gate knows it by its cookie as well.
    let headers = [("cookie", cookie), ("origin", origin.as_str())];
    let users = h.send(Method::GET, "/v0/users", None, &headers, None).await;
    assert_eq!((users.status, &users.body["reason"]), (403, &json!("demo")));
}

#[tokio::test]
async fn one_address_gets_so_many_visits_an_hour() {
    let h = Harness::demo().await;
    for _ in 0..30 {
        assert_eq!(h.visit_from([192, 0, 2, 1]).await.status, 201);
    }
    let refused = h.visit_from([192, 0, 2, 1]).await;
    assert_eq!(
        (refused.status, &refused.body["reason"]),
        (429, &json!("demo_visits"))
    );
    let wait: u64 = refused.header("retry-after").unwrap().parse().unwrap();
    assert!((3500..=3601).contains(&wait), "{wait}");
    assert_eq!(h.visit_from([192, 0, 2, 2]).await.status, 201);
}

#[tokio::test]
async fn a_server_that_is_no_demo_knows_nothing_of_visits() {
    let h = Harness::new().await;
    let body = json!({"delivery": "bearer"});
    for method in [Method::GET, Method::POST, Method::OPTIONS] {
        let here = h.send(method.clone(), PATH, None, &[], Some(&body)).await;
        let nowhere = h.send(method, "/v0/nowhere", None, &[], Some(&body)).await;
        assert_eq!(here.status, 404);
        assert_eq!(here.stable_headers(), nowhere.stable_headers());
        assert_eq!(here.raw_body, nowhere.raw_body);
    }
    let info = h
        .send(Method::GET, "/v0/info", Some(&h.admin_token), &[], None)
        .await;
    assert_eq!(info.body.get("demo"), None);
    let nobody = h.send(Method::GET, "/v0/info", None, &[], None).await;
    assert_eq!((nobody.status, nobody.body.get("reason")), (401, None));
    // A visit's token from a time when it was one, and any other that is no good: the same answers, to what a visit may ask
    // for, to what it may not and to nothing, until the address has tried too often.
    let old = "visit-11111111-1111-4111-8111-111111111111.x";
    let bad = "guest-11111111-1111-4111-8111-111111111111.x";
    let mut answers = vec![];
    for token in [old, bad] {
        let h = Harness::new().await;
        let mut seen = vec![];
        for round in 0..30 {
            let path = ["/v0/info", "/v0/users", "/v0/nowhere"][round % 3];
            let reply = h.send(Method::GET, path, Some(token), &[], None).await;
            seen.push((reply.status, reply.raw_body));
        }
        answers.push(seen);
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0][0].0, 401);
    assert_eq!(answers[0][27].0, 429);
}

/// Pages are held with the visit, so a stranger can neither fill the table that everybody's are in nor hold up a write.
#[tokio::test]
async fn a_visit_reads_page_after_page_and_writes_nothing() {
    let h = Harness::demo().await;
    h.add_camera(CAM_B, "Side Gate").await;
    let db = rusqlite::Connection::open(h._dir.path().join("config.db")).unwrap();
    let stamp = || -> i64 {
        db.query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap()
    };
    let token = h.visit().await;
    let before = stamp();
    for path in ["/v0/snapshot", "/v0/catalog"] {
        for _ in 0..12 {
            let first = format!("{path}?limit=1");
            let first = h.send(Method::GET, &first, Some(&token), &[], None).await;
            assert_eq!(first.status, 200, "{}", first.body);
            let cursor = first.body["next_cursor"].as_str().unwrap();
            let next = format!("{path}?limit=1&cursor={cursor}");
            let next = h.send(Method::GET, &next, Some(&token), &[], None).await;
            assert_eq!(next.status, 200, "{}", next.body);
            assert_ne!(next.body["items"], first.body["items"]);
        }
    }
    let left = h
        .send(Method::POST, "/v0/logout", Some(&token), &[], None)
        .await;
    assert_eq!(left.status, 204);
    assert_eq!(stamp(), before, "a visit committed something");
}

/// A browser sends its cookie for a day, also after the visit is over.
#[tokio::test]
async fn the_cookie_of_an_ended_visit_is_in_nobodys_way() {
    let h = Harness::demo().await;
    let origin = h.server.shared().origin.clone();
    let begin = json!({"delivery": "cookie"});
    let own = [("origin", origin.as_str())];
    let reply = h.send(Method::POST, PATH, None, &own, Some(&begin)).await;
    let first = reply.header("set-cookie").unwrap().to_owned();
    let first = first.split(';').next().unwrap();
    let with = [("cookie", first), ("origin", origin.as_str())];

    // Another visit begun during one takes its place.
    let reply = h.send(Method::POST, PATH, None, &with, Some(&begin)).await;
    assert_eq!(reply.status, 201, "{}", reply.body);
    assert_eq!(h.server.shared().demo.get().unwrap().count_visits(), 1);
    let session = h.send(Method::GET, "/v0/session", None, &with, None).await;
    assert_eq!(
        (session.status, &session.body["reason"]),
        (401, &json!("demo"))
    );

    // With the old cookie, whatever needs no sign-in goes on as without one.
    let nothing = json!({});
    for path in [
        "/v0/sign-in",
        "/v0/sign-in/verify",
        "/v0/pairings/redeem",
        "/v0/password/forgot",
        "/v0/password/complete",
    ] {
        let without = h.send(Method::POST, path, None, &own, Some(&nothing)).await;
        let stale = h
            .send(Method::POST, path, None, &with, Some(&nothing))
            .await;
        assert_eq!((stale.status, &stale.body), (without.status, &without.body));
        assert_ne!(stale.body["reason"], "demo", "{path}");
    }
    let again = h.send(Method::POST, PATH, None, &with, Some(&begin)).await;
    assert_eq!(again.status, 201, "{}", again.body);
}
