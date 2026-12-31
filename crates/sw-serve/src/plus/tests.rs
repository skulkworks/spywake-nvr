//! A whole server with a stand-in for the names service.
use super::*;
use crate::tunnel::tests::{Home, ID, Reply, start};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

const PATH: &str = "/v0/plus";
const KEY: &str = "sw-2345-6789-abcd-EFGH";

async fn read(home: &Home) -> Value {
    home.at_home("GET", PATH, &home.owner, "", Value::Null)
        .await
        .body
}

async fn send(home: &Home, method: &str, body: Value) -> Reply {
    let extra = format!("If-Match: \"{}\"\r\n", read(home).await["version"]);
    home.at_home(method, PATH, &home.owner, &extra, body).await
}

fn standing(status: &str, until: i64, works_until: i64) -> Option<(u16, Value)> {
    let answer = json!({ "status": status, "until": until, "works_until": works_until });
    Some((200, answer))
}

fn active() -> Option<(u16, Value)> {
    standing("active", now() + 300 * DAY, now() + 30 * DAY)
}

fn plus(home: &Home) -> Arc<Plus> {
    home.server.shared().plus.clone()
}

/// How often the service was asked about the key.
fn checks(home: &Home) -> usize {
    let asked = home.asked();
    let post = format!("POST /v1/names/{ID}/plus");
    asked.iter().filter(|(what, _)| *what == post).count()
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

#[test]
fn the_check_comes_once_a_day_at_the_servers_own_time() {
    let mut settings = Settings {
        at: Some(3600),
        asked: 10 * DAY + 3500,
        ..Settings::default()
    };
    assert!(!settings.due(10 * DAY + 3599));
    assert!(settings.due(10 * DAY + 3600));
    // Asked late, because the server was off: the next one is at its time again.
    settings.asked = 10 * DAY + 7200;
    assert!(!settings.due(11 * DAY + 3599));
    assert!(settings.due(11 * DAY + 3600));
    // The clock was days ahead.
    settings.asked = 20 * DAY;
    assert!(settings.due(11 * DAY));
}

/// Nothing is shown before the service can take keys, a wrong key isn't kept, and a right one is shown by its last four
/// characters only.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_is_entered_and_given_back() {
    let home = Home::new().await;
    assert_eq!(read(&home).await["offered"], false);
    let off = send(&home, "PUT", json!({ "key": KEY })).await;
    assert_eq!(
        (off.status, off.body["code"].as_str()),
        (422, Some("invalid_value"))
    );

    plus(&home).state().looked = None;
    home.names.lock().unwrap().plus = Some(false);
    let before = read(&home).await;
    assert_eq!(before["offered"], true);
    assert_eq!(before.get("key_ending"), None);
    assert!(!home.dir.path().join("spywake-plus.json").exists() || !saved(&home).contains("2345"));

    home.names.lock().unwrap().key = Some((409, json!({ "server": "zzzzzzzz23" })));
    let elsewhere = send(&home, "PUT", json!({ "key": KEY })).await;
    assert_eq!(
        (elsewhere.status, elsewhere.body["code"].as_str()),
        (409, Some("plus_in_use"))
    );
    assert!(
        elsewhere.body["message"]
            .as_str()
            .unwrap()
            .contains("zzzzzzzz23.spywake.me")
    );
    assert!(!saved(&home).contains("2345"));

    home.names.lock().unwrap().key = active();
    let entered = send(
        &home,
        "PUT",
        json!({ "key": format!(" {KEY} "), "move": true }),
    )
    .await;
    assert_eq!(entered.status, 200, "{}", entered.body);
    assert_eq!(
        home.asked().last().unwrap().1,
        json!({ "key": KEY, "move": true })
    );
    assert_eq!(entered.body["key_ending"], "EFGH");
    assert_eq!(
        (&entered.body["active"], &entered.body["status"]),
        (&json!(true), &json!("active"))
    );
    for answer in [&entered.body, &read(&home).await] {
        assert!(!answer.to_string().to_lowercase().contains("2345"));
    }
    let mode = std::fs::metadata(home.dir.path().join("spywake-plus.json"))
        .unwrap()
        .permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);

    // The version guards it, as elsewhere.
    let stale = "If-Match: \"1\"\r\n";
    assert_eq!(
        home.at_home("DELETE", PATH, &home.owner, stale, Value::Null)
            .await
            .status,
        412
    );
    home.names.lock().unwrap().down = true;
    let kept = send(&home, "DELETE", Value::Null).await;
    assert_eq!(kept.status, 503);
    assert_eq!(read(&home).await["key_ending"], "EFGH");
    home.names.lock().unwrap().down = false;
    let gone = send(&home, "DELETE", Value::Null).await;
    assert_eq!(gone.status, 200, "{}", gone.body);
    assert_eq!(
        (&gone.body["active"], gone.body.get("key_ending")),
        (&json!(false), None)
    );
    assert_eq!(
        home.asked().last().unwrap().0,
        format!("DELETE /v1/names/{ID}/plus")
    );
    assert!(!saved(&home).contains("2345"));
}

fn saved(home: &Home) -> String {
    std::fs::read_to_string(home.dir.path().join("spywake-plus.json")).unwrap_or_default()
}

/// What the daily check finds, and that a service that doesn't answer changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_daily_check_follows_the_shop() {
    let home = Home::new().await;
    home.names.lock().unwrap().plus = Some(true);
    home.names.lock().unwrap().key = active();
    assert_eq!(send(&home, "PUT", json!({ "key": KEY })).await.status, 200);
    let plus = plus(&home);
    let again = async |what: &str| {
        let before = plus.state().settings.asked;
        plus.state().settings.asked = 0;
        plus.wake.notify_one();
        until(what, || plus.state().settings.asked >= before.max(1)).await;
        read(&home).await
    };

    home.names.lock().unwrap().key = standing("expired", now() - DAY, now() + 13 * DAY);
    let ended = again("the ended key").await;
    assert_eq!(
        (&ended["status"], &ended["active"]),
        (&json!("expired"), &json!(true))
    );

    home.names.lock().unwrap().key = Some((422, Value::Null));
    let unknown = again("the unknown key").await;
    assert_eq!(
        (&unknown["problem"], &unknown["active"]),
        (&json!("unknown_key"), &json!(true))
    );

    home.names.lock().unwrap().key = Some((409, json!({ "server": null })));
    let elsewhere = again("the key elsewhere").await;
    assert_eq!(
        (&elsewhere["problem"], &elsewhere["active"]),
        (&json!("another_server"), &json!(false))
    );
    // Taken back with the key this server has.
    home.names.lock().unwrap().key = active();
    let back = send(&home, "PUT", json!({ "move": true })).await;
    assert_eq!(
        (&back.body["active"], back.body.get("problem")),
        (&json!(true), None)
    );

    home.names.lock().unwrap().down = true;
    plus.state().settings.asked = 0;
    plus.wake.notify_one();
    until("the failed check", || plus.state().failed).await;
    let down = read(&home).await;
    assert_eq!(
        (&down["problem"], &down["active"]),
        (&json!("unreachable"), &json!(true))
    );
}

/// A key the shop has taken back doesn't count for a moment, whatever this computer's clock says.
#[test]
fn a_key_taken_back_is_not_active() {
    let with = |status, works_until| {
        let standing = Standing {
            status,
            until: None,
            works_until,
        };
        Settings {
            key: Some(KEY.into()),
            standing: Some(standing),
            ..Settings::default()
        }
        .active()
    };
    assert!(with(PlusStatus::Active, now() + DAY) && with(PlusStatus::Expired, now() + DAY));
    assert!(!with(PlusStatus::Revoked, now() + DAY) && !with(PlusStatus::Suspended, now() + DAY));
    assert!(!with(PlusStatus::Expired, 0));
}

#[test]
fn it_waits_as_long_as_the_service_asks() {
    let (mut retry, now) = (Retry::default(), Instant::now());
    retry.failed_by(&Fault::RateLimited(1800), now);
    assert!(
        !retry.due(now + Duration::from_secs(1799)) && retry.due(now + Duration::from_secs(1800))
    );
}

/// The name, and the key's seat with it, went to another computer: known at once, and not from the next daily check. Other
/// changes to the name ask nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_number_that_goes_away_is_noticed_at_once() {
    let mut home = Home::new().await;
    home.names.lock().unwrap().key = active();
    assert_eq!(send(&home, "PUT", json!({ "key": KEY })).await.status, 200);
    home.job.abort();
    let path = home.dir.path().join("remote-access.json");
    let mut settings: Value = private_load(&path).unwrap();
    settings["id"] = json!(ID);
    private_save(&path, &settings).unwrap();
    (home.server, home.job) = start(home.dir.path()).await;
    let remote = home.server.remote_for_test();
    remote.tell_settings_changed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(checks(&home), 1);

    // The name was brought back here, and its number took the place of the one the key was entered with.
    plus(&home).state().settings.number = Some("zzzzzzzz23".into());
    remote.tell_settings_changed();
    until("the check with the other number", || checks(&home) == 2).await;

    assert!(remote.tunnel_number_gone().await.unwrap());
    until("the key elsewhere", || {
        plus(&home).state().settings.elsewhere
    })
    .await;
    let gone = read(&home).await;
    assert_eq!(
        (&gone["active"], &gone["problem"]),
        (&json!(false), &json!("another_server"))
    );
    assert_eq!(gone["server"], format!("{ID}.spywake.me"));
    assert_eq!(checks(&home), 2);
}

/// Watching from away says what it needs, and starts by itself once the key is there.
#[tokio::test(flavor = "multi_thread")]
async fn passes_wait_for_a_key() {
    let home = Home::new().await;
    home.names.lock().unwrap().plus = Some(true);
    home.switch(true).await;
    home.until("unreachable").await;
    assert_eq!(home.status().await["problem"], "needs_plus");
    let test = home
        .at_home(
            "POST",
            "/v0/remote-access/peer/test",
            &home.owner,
            "",
            Value::Null,
        )
        .await;
    assert_eq!(
        (test.status, test.body["code"].as_str()),
        (409, Some("needs_plus"))
    );
    // Without a key there is nothing to ask about.
    assert_eq!(checks(&home), 0);
    let (tunnel, plus) = (home.server.shared().tunnel.clone(), plus(&home));

    // A key that has ended is no reason to ask for passes sooner.
    home.names.lock().unwrap().key = standing("revoked", now(), 0);
    let ended = send(&home, "PUT", json!({ "key": KEY })).await;
    assert_eq!(
        (ended.status, ended.body.get("works_until_us")),
        (200, None)
    );
    assert!(!tunnel.plus_came(&plus));

    home.names.lock().unwrap().key = active();
    assert_eq!(send(&home, "PUT", json!({ "key": KEY })).await.status, 200);
    home.until("ready").await;
}

/// A refusal although there is a key makes the server ask once more, and only once an hour.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_asks_once_more() {
    let home = Home::new().await;
    home.names.lock().unwrap().key = active();
    assert_eq!(send(&home, "PUT", json!({ "key": KEY })).await.status, 200);
    let plus = plus(&home);
    plus.refused();
    until("the second check", || checks(&home) == 2).await;
    plus.refused();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(checks(&home), 2);
    assert!(plus.ready());
}

/// A phone that registers for alerts is always kept, and told whether they will come.
#[tokio::test(flavor = "multi_thread")]
async fn relay_ready_says_whether_alerts_will_come() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut home = Home::new().await;
    // A name, which alerts are sent under.
    home.server
        .shared()
        .remote
        .tunnel_registration()
        .await
        .unwrap();
    home.job.abort();
    let path = home.dir.path().join("remote-access.json");
    let mut settings: Value = private_load(&path).unwrap();
    settings["id"] = json!(ID);
    private_save(&path, &settings).unwrap();
    (home.server, home.job) = start(home.dir.path()).await;

    let mut public = [0; 32];
    public[0] = 9;
    let register = async || {
        let body = json!({
            "topic": "com.spywake.app", "token": "ab".repeat(32),
            "key_id": "00000000-0000-4000-8000-0000000000aa", "public_key": STANDARD.encode(public),
        });
        let reply = home
            .at_home("PUT", "/v0/apple-push/development", &home.owner, "", body)
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        (
            reply.body["relay_ready"].clone(),
            reply.body["generation"].clone(),
        )
    };
    // Nothing needs it yet.
    let (ready, generation) = register().await;
    assert_eq!(ready, true);
    home.names.lock().unwrap().plus = Some(true);
    plus(&home).state().looked = None;
    assert_eq!(register().await, (json!(false), generation.clone()));
    home.names.lock().unwrap().key = active();
    assert_eq!(send(&home, "PUT", json!({ "key": KEY })).await.status, 200);
    assert_eq!(register().await, (json!(true), generation));
}
