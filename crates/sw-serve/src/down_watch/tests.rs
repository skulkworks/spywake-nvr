//! A whole server with a stand-in for the names service.
use super::*;
use crate::tunnel::tests::{Home, ID, Reply, start};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

const PATH: &str = "/v0/down-watch";

/// A home whose server has Spywake+, at a service that can send these emails.
async fn home() -> Home {
    let home = Home::new().await;
    {
        let mut names = home.names.lock().unwrap();
        names.mails = true;
        names.plus = Some(false);
        let works = now() + 30 * 86_400;
        names.key = Some((
            200,
            json!({ "status": "active", "until": works, "works_until": works }),
        ));
    }
    home
}

async fn read(home: &Home) -> Value {
    home.at_home("GET", PATH, &home.owner, "", Value::Null)
        .await
        .body
}

async fn put(home: &Home, body: Value) -> Reply {
    let extra = format!("If-Match: \"{}\"\r\n", read(home).await["version"]);
    home.at_home("PUT", PATH, &home.owner, &extra, body).await
}

/// The signs of life so far.
fn signs(home: &Home) -> Vec<Value> {
    let path = format!("POST /v1/names/{ID}/alive");
    let asked = home.asked().into_iter();
    asked
        .filter(|(what, _)| *what == path)
        .map(|(_, body)| body)
        .collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("not in time: {what}");
}

/// One sign of life now, and what it was answered with is taken in.
async fn beat(home: &Home) {
    let watcher = &home.server.shared().down_watch;
    watcher.beat_now();
    until("a sign of life", || watcher.state().next != 0).await;
}

#[test]
fn names_and_addresses_are_plain() {
    assert_eq!(plain_name(" Attic\r\nMac\u{202e} "), "AtticMac");
    assert_eq!(plain_name("\u{200b}"), "Your Spywake server");
    assert_eq!(plain_name(&"é".repeat(60)).chars().count(), 48);
    assert_eq!(
        plain_address(" Anna.B+x@Example.COM ").as_deref(),
        Some("Anna.B+x@example.com")
    );
    for bad in [
        "anna",
        "a@localhost",
        "a b@example.com",
        "a@example.com, b@example.com",
        "Anna <a@example.com>",
        "a..b@example.com",
        "a@-x.example",
        "a@example.com\r\nBcc: b@example.com",
    ] {
        assert!(plain_address(bad).is_none(), "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_switched_on_for_addresses_and_off_again() {
    let home = home().await;
    assert_eq!(read(&home).await["offered"], true);
    assert!(signs(&home).is_empty());

    let bad = put(&home, json!({ "enabled": true, "addresses": ["anna"] })).await;
    assert_eq!((bad.status, &bad.body["field"]), (422, &json!("addresses")));
    let key = home.names.lock().unwrap().key.take();
    let on = json!({ "enabled": true, "addresses": [" anna@Example.com "] });
    let refused = put(&home, on.clone()).await;
    assert_eq!(
        (refused.status, &refused.body["code"]),
        (409, &json!("needs_plus"))
    );
    assert_eq!(read(&home).await["enabled"], false);
    home.names.lock().unwrap().key = key;

    let answer = put(&home, on).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(
        answer.body["addresses"],
        json!([{ "address": "anna@example.com", "state": "waiting" }])
    );
    let (_, asked) = home.asked().last().unwrap().clone();
    assert_eq!(asked["addresses"], json!(["anna@example.com"]));
    assert_eq!(asked["zone"], "Etc/UTC");
    let file = home.dir.path().join("down-watch.json");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // Nothing but that it is there, and what is new about it.
    beat(&home).await;
    assert_eq!(signs(&home), [json!({})]);
    home.server.set_computer_name(Some("Attic".into()));
    home.server.set_timezone("Europe/Paris".into());
    beat(&home).await;
    beat(&home).await;
    let news = json!({ "name": "Attic", "zone": "Europe/Paris" });
    assert_eq!(signs(&home)[1..], [news, json!({})]);

    let stale = "If-Match: \"1\"\r\n";
    let off = json!({ "enabled": false });
    let late = home.at_home("PUT", PATH, &home.owner, stale, off.clone());
    assert_eq!(late.await.status, 412);
    // Off means deleted, so it isn't off while that can't be done.
    home.names.lock().unwrap().down = true;
    assert_eq!(put(&home, off.clone()).await.status, 503);
    assert_eq!(read(&home).await["enabled"], true);
    home.names.lock().unwrap().down = false;
    let answer = put(&home, off).await;
    assert_eq!(answer.body["addresses"], json!([]));
    assert!(home.names.lock().unwrap().watched.is_none());
    assert!(!std::fs::read_to_string(&file).unwrap().contains("anna"));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_says_goodbye_and_is_there_again_after_a_restart() {
    let mut home = home().await;
    let on = json!({ "enabled": true, "addresses": ["anna@example.com"] });
    assert_eq!(put(&home, on).await.status, 200);
    home.server.stop_outside_access().await;
    home.job.abort();
    assert_eq!(signs(&home), [json!({ "leaving": true })]);
    (home.server, home.job) = start(home.dir.path()).await;
    until("a sign of life", || signs(&home).len() == 2).await;
    assert_eq!(signs(&home)[1], json!({}));

    // A service that doesn't answer doesn't hold the end up.
    home.names.lock().unwrap().slow = Duration::from_secs(5);
    let stopping = Instant::now();
    home.server.stop_outside_access().await;
    assert!(stopping.elapsed() < Duration::from_millis(1500));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_goes_off_only_when_the_service_has_it_no_more() {
    let home = home().await;
    let on = json!({ "enabled": true, "addresses": ["anna@example.com"] });
    assert_eq!(put(&home, on).await.status, 200);

    // Without a key, and without an answer, it stays on and says so.
    let key = home.names.lock().unwrap().key.take();
    beat(&home).await;
    let status = read(&home).await;
    assert_eq!(
        (&status["enabled"], &status["problem"]),
        (&json!(true), &json!("needs_plus"))
    );
    home.names.lock().unwrap().key = key;
    home.names.lock().unwrap().down = true;
    beat(&home).await;
    assert_eq!(read(&home).await["problem"], "unreachable");

    // The service can't send emails for now: no reason to forget whom to send them to.
    home.names.lock().unwrap().down = false;
    home.names.lock().unwrap().mails = false;
    beat(&home).await;
    assert_eq!(read(&home).await["enabled"], true);

    // The one address stopped the emails.
    home.names.lock().unwrap().mails = true;
    home.names.lock().unwrap().watched = None;
    home.server.shared().down_watch.beat_now();
    until("it is off", || {
        !home.server.shared().down_watch.state().settings.enabled
    })
    .await;
    let status = read(&home).await;
    assert_eq!(status["problem"], "switched_off");
    assert_eq!(
        status["addresses"],
        json!([{ "address": "anna@example.com" }])
    );
    let signs_so_far = signs(&home).len();
    home.server.shared().down_watch.beat_now();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(signs(&home).len(), signs_so_far);
}

/// A name that came from another computer brings its number, and the emails for that are this server's to keep from going
/// out, also before the key is entered here.
#[tokio::test(flavor = "multi_thread")]
async fn a_setting_that_came_with_the_name_goes_on_here() {
    let mut home = home().await;
    let there = json!({ "address": "anna@example.com", "confirmed": true });
    home.names.lock().unwrap().watched = Some(vec![there]);
    // As on a computer that has just been given the name.
    let remote = &home.server.shared().remote;
    assert!(remote.tunnel_registration().await.is_ok());
    home.server.stop_outside_access().await;
    home.job.abort();
    let _ = std::fs::remove_file(home.dir.path().join("down-watch.json"));
    (home.server, home.job) = start(home.dir.path()).await;
    until("a sign of life", || !signs(&home).is_empty()).await;
    let status = read(&home).await;
    assert_eq!(status["enabled"], true);
    assert_eq!(
        status["addresses"],
        json!([{ "address": "anna@example.com", "state": "confirmed" }])
    );
}
