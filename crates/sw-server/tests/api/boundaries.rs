use super::{Service, media_socket, ws_json};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

/// Operations that take no credential: an empty unauthenticated call is refused, but never as unauthenticated.
const PUBLIC: [&str; 8] = [
    "/pairings/redeem",
    "/sign-in",
    "/sign-in/verify",
    "/sign-in/local-ticket",
    "/password/forgot",
    "/password/complete",
    "/remote-access/echo/{nonce}",
    "/apple-push/pictures/{id}",
];

#[test]
fn running_public_routes_match_openapi() {
    let mut s = Service::new();
    let doc: Value =
        serde_json::from_str(include_str!("../../../sw-api/generated/openapi.json")).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    let mut declared = BTreeSet::new();
    for source in [
        include_str!("../../../sw-serve/src/http.rs"),
        include_str!("../../../sw-serve/src/http/resources.rs"),
        include_str!("../../../sw-serve/src/http/accounts.rs"),
        include_str!("../../../sw-serve/src/http/peer.rs"),
        include_str!("../../../sw-serve/src/http/plus.rs"),
        include_str!("../../../sw-serve/src/http/own_name.rs"),
        include_str!("../../../sw-serve/src/http/down_watch.rs"),
        include_str!("../../../sw-serve/src/http/clip_links.rs"),
    ] {
        // Routes are registered with a literal or with a `const NAME: &str = "..."` path.
        let calls = source.split(".route(").skip(1);
        let consts = source.split(": &str = ").skip(1);
        for call in calls.chain(consts) {
            let Some(rest) = call.trim_start().strip_prefix('"') else {
                continue;
            };
            if let Some(path) = rest.split('"').next().unwrap().strip_prefix("/v0") {
                declared.insert(path);
            }
        }
    }
    assert_eq!(declared, paths.keys().map(String::as_str).collect());
    // There only on a demo server; `sw-serve`'s tests of visits hold it, and that it is unknown here.
    let paths = paths.iter().filter(|(path, _)| *path != "/visits");
    for (path, ops) in paths.clone() {
        let url = format!(
            "/v0{}",
            path.replace("{id}", "11111111-1111-4111-8111-111111111111")
        );
        let options = s.request("OPTIONS", &url, &[], None);
        let actual = options
            .header("Allow")
            .unwrap()
            .split(',')
            .map(str::trim)
            .filter(|m| *m != "HEAD")
            .map(str::to_ascii_lowercase)
            .collect::<BTreeSet<_>>();
        let expected = ops.as_object().unwrap().keys().cloned().collect();
        assert_eq!(actual, expected, "{path}");
        for method in actual {
            let r = s.request(&method.to_uppercase(), &url, &[], None);
            if PUBLIC.contains(&path.as_str()) {
                assert!(
                    (400..500).contains(&r.status) && r.status != 401,
                    "{method} {path}: {}",
                    r.status
                );
            } else {
                assert_eq!(r.status, 401, "{method} {path}");
            }
        }
    }
    // Bad input is never judged before the credential: every operation answers an unauthenticated call carrying an
    // out-of-range limit, a reversed range, a bad cursor, a bad stream or an unparsable query with 401.
    let bad = [
        "?stream=main&start_us=0&end_us=1000000&limit=0",
        "?stream=main&start_us=0&end_us=1000000&limit=201",
        "?stream=main&start_us=5&end_us=1",
        "?stream=main&start_us=0&end_us=1000000&cursor=x",
        "?stream=bogus&start_us=0&end_us=1000000",
        "?limit=x",
    ];
    for (path, ops) in paths.clone() {
        for query in bad {
            let url = format!(
                "/v0{}{query}",
                path.replace("{id}", "11111111-1111-4111-8111-111111111111")
            );
            for method in ops.as_object().unwrap().keys() {
                let r = s.request(&method.to_uppercase(), &url, &[], None);
                if PUBLIC.contains(&path.as_str()) {
                    assert!(
                        (400..500).contains(&r.status) && r.status != 401,
                        "{method} {path}{query}: {}",
                        r.status
                    );
                } else {
                    assert_eq!(r.status, 401, "{method} {path}{query}: {}", r.json);
                }
            }
        }
    }
    // Every documented operation is implemented: an admin never gets unsupported_feature, except from the
    // operations listed here as not built yet, and /info advertises video.configure only when none are left.
    let absent: BTreeSet<(&str, &str)> = BTreeSet::new();
    let (_, owner) = s.owner();
    for (path, ops) in paths.clone() {
        let url = format!(
            "/v0{}",
            path.replace("{id}", "11111111-1111-4111-8111-111111111111")
        );
        for method in ops.as_object().unwrap().keys() {
            // Logging out would revoke the device this loop uses.
            if path == "/logout" {
                continue;
            }
            let r = s.request(
                &method.to_uppercase(),
                &url,
                &[("Authorization", &owner)],
                None,
            );
            let unsupported = r.json["code"] == "unsupported_feature";
            assert_eq!(
                unsupported,
                absent.contains(&(method.as_str(), path.as_str())),
                "{method} {path}: {} {}",
                r.status,
                r.json
            );
        }
    }
    // A camera the caller may not see answers as a missing one does, with good input or bad.
    let viewer = super::review1::restricted_key(&mut s, &owner);
    for (path, ops) in paths.filter(|(p, _)| p.contains("{id}")) {
        for method in ops.as_object().unwrap().keys() {
            for query in std::iter::once("?stream=main&start_us=0&end_us=1000000").chain(bad) {
                let answer = |id: &str| {
                    let r = s.request(
                        &method.to_uppercase(),
                        &format!("/v0{}{query}", path.replace("{id}", id)),
                        &[("Authorization", &viewer)],
                        None,
                    );
                    (r.status, r.json["code"].clone())
                };
                assert_eq!(
                    answer(super::review1::CAMERA_B),
                    answer("11111111-1111-4111-8111-111111111111"),
                    "{method} {path}{query}"
                );
            }
        }
    }
    // Visibility comes before the query is even read: coverage and export of a hidden camera are not found.
    for route in ["coverage", "export"] {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{}/{route}?limit=x", super::review1::CAMERA_B),
            &[("Authorization", &viewer)],
            None,
        );
        assert_eq!(r.status, 404, "{route}: {}", r.json);
    }
    let info = s.request("GET", "/v0/info", &[("Authorization", &owner)], None);
    let advertised = info.json["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "video.configure");
    assert_eq!(advertised, absent.is_empty(), "{}", info.json);
}
fn path(instance: &str, purpose: &str, set: Value) -> String {
    let q = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("instance", instance)
        .append_pair("purpose", purpose)
        .append_pair("initial", &set.to_string())
        .finish();
    format!("/v0/media?{q}")
}
#[test]
fn admission_limits_and_malformed_commands() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let mut ids = vec![];
    let mut sockets = vec![];
    let set = json!({"request":1,"lanes":[]});
    for _ in 0..4 {
        let id = s.key();
        let mut w = media_socket(&s, &auth, "live", &set, &id);
        ws_json(&mut w);
        sockets.push(w);
        ids.push(id);
    }
    // The limit the server advertises is the one it enforces.
    let info = s.request("GET", "/v0/info", &[("Authorization", &auth)], None);
    assert_eq!(info.json["limits"]["media_instances_per_credential"], 4);
    let fifth = s.key();
    s.refused_at_cap(&path(&fifth, "live", set.clone()), &auth);
    // Refused, it took no slot: one of the four closing frees one, and the fifth instance is admitted.
    drop(sockets.pop());
    ids.pop();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let w = loop {
        let mut w = s.socket(&path(&fifth, "live", set.clone()), &auth, "sw.media.v0");
        match w.read() {
            Ok(tungstenite::Message::Text(t)) => {
                assert!(t.contains("accepted"), "{t}");
                break w;
            }
            other => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the freed slot was never taken: {other:?}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    sockets.push(w);
    ids.push(fifth);
    for _ in 0..12 {
        let mut w = media_socket(&s, &auth, "live", &set, &ids[0]);
        ws_json(&mut w);
        sockets[0] = w;
    }
    let mut w = media_socket(&s, &auth, "archive", &set, &ids[0]);
    ws_json(&mut w);
    w.send(tungstenite::Message::text(
        r#"{"type":"clock","client_us":0,"id":2}"#,
    ))
    .unwrap();
    assert!(
        matches!(w.read().unwrap(),tungstenite::Message::Close(Some(c)) if u16::from(c.code)==1002)
    );
    let mut w = sockets.remove(0);
    w.send(tungstenite::Message::text(
        r#"{"type":"playback","request":2,"lane":0,"action":{}}"#,
    ))
    .unwrap();
    let r = ws_json(&mut w);
    assert_eq!(r["request"], 2);
    assert_eq!(r["error"]["code"], "malformed");
    w.send(tungstenite::Message::text("{")).unwrap();
    assert!(
        matches!(w.read().unwrap(),tungstenite::Message::Close(Some(c)) if u16::from(c.code)==1002)
    );
    let huge = "a".repeat(300_000);
    assert_eq!(
        s.request(
            "PUT",
            "/v0/users/11111111-1111-4111-8111-111111111111",
            &[("Authorization", &auth), ("If-None-Match", "*")],
            Some(&json!({"name":huge}))
        )
        .status,
        413
    );
}

/// Two upgrades of one credential reaching its last slot together. Both pass the early check (held
/// there by the test build's `fixture-admission-hold` until both have); the one that loses the final
/// locked admission is told the cap (4429) on an open socket, never HTTP 429.
#[test]
fn two_upgrades_reaching_the_last_slot_together_both_learn_the_cap() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let set = json!({"request":1,"lanes":[]});
    let mut held = vec![];
    for _ in 0..3 {
        let id = s.key();
        let mut w = media_socket(&s, &auth, "live", &set, &id);
        ws_json(&mut w);
        held.push(w);
    }
    let data = s.dir.path().to_path_buf();
    let hold = data.join("fixture-admission-hold");
    let markers = |data: &std::path::Path| {
        std::fs::read_dir(data)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("fixture-admission-held-")
            })
            .map(|e| e.path())
            .collect::<Vec<_>>()
    };
    // Both upgrades are held after the first check, with the last slot free to each, then let go together: one takes
    // the slot and the other is refused by the final locked admission.
    std::fs::write(&hold, b"").unwrap();
    let ids = [s.key(), s.key()];
    let outcomes: Vec<Result<Option<super::api::Ws>, u16>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ids
            .iter()
            .map(|id| {
                let (s, auth, set) = (&s, &auth, &set);
                scope.spawn(move || {
                    let mut w =
                        s.try_socket(&path(id, "live", set.clone()), auth, "sw.media.v0")?;
                    loop {
                        match w.read() {
                            Ok(tungstenite::Message::Text(t)) => {
                                assert!(t.contains("accepted"), "{t}");
                                return Ok(Some(w));
                            }
                            Ok(tungstenite::Message::Close(Some(frame))) => {
                                assert_eq!(
                                    (u16::from(frame.code), frame.reason.as_str()),
                                    (4429, "media_instances_per_credential")
                                );
                                return Ok(None);
                            }
                            Ok(tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_)) => {}
                            other => {
                                panic!("expected accepted or the cap's close, got {other:?}")
                            }
                        }
                    }
                })
            })
            .collect();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while markers(&data).len() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "both upgrades never passed the first check"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_file(&hold).unwrap();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for marker in markers(&data) {
        std::fs::remove_file(marker).unwrap();
    }
    let statuses: Vec<_> = outcomes.iter().filter_map(|o| o.as_ref().err()).collect();
    assert!(
        statuses.is_empty(),
        "the upgrade refused by the final check answered HTTP {statuses:?}"
    );
    let admitted: Vec<_> = outcomes
        .into_iter()
        .filter_map(|o| o.ok().flatten())
        .collect();
    assert_eq!(admitted.len(), 1, "exactly one takes the last slot");
    drop((admitted, held));
}

#[test]
fn archive_connections_are_capped_at_sixteen_per_installation() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let user = s
        .request("GET", "/v0/session", &[("Authorization", &owner)], None)
        .json["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Five principals: the owner's device and four integration keys.
    let mut principals = vec![owner.clone()];
    for n in 0..4 {
        let key = s.key();
        let r = s.request(
            "POST",
            "/v0/keys",
            &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
            Some(&json!({"user_id":user,"name":format!("key {n}"),"grants":[]})),
        );
        assert_eq!(r.status, 201, "{}", r.json);
        principals.push(format!("Bearer {}", r.json["token"].as_str().unwrap()));
    }
    let set = json!({"request":1,"lanes":[]});
    let mut held = vec![];
    // Four principals take four archive instances each: sixteen sockets.
    for auth in &principals[..4] {
        for _ in 0..4 {
            let instance = s.key();
            let mut w = media_socket(&s, auth, "archive", &set, &instance);
            assert_eq!(ws_json(&mut w)["type"], "accepted");
            held.push((auth.clone(), instance, w));
        }
    }
    // The fifth principal is within its own four but the installation is full.
    let fifth = s.key();
    assert_eq!(
        s.try_socket(
            &path(&fifth, "archive", set.clone()),
            &principals[4],
            "sw.media.v0"
        )
        .err(),
        Some(429)
    );
    // A live socket is counted separately.
    let mut live = media_socket(&s, &principals[4], "live", &set, &fifth);
    assert_eq!(ws_json(&mut live)["type"], "accepted");
    // Replacing an admitted archive socket at the cap is never refused.
    let (auth, instance, _) = &held[0];
    let mut again = media_socket(&s, auth, "archive", &set, instance);
    assert_eq!(ws_json(&mut again)["type"], "accepted");
    // A closed one frees its slot.
    let (_, _, mut w) = held.pop().unwrap();
    w.close(None).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match s.try_socket(
            &path(&fifth, "archive", set.clone()),
            &principals[4],
            "sw.media.v0",
        ) {
            Ok(mut w) => {
                assert_eq!(ws_json(&mut w)["type"], "accepted");
                break;
            }
            Err(429) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Err(e) => panic!("the freed archive slot was not reusable: {e}"),
        }
    }
}
