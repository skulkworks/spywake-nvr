//! A source that dies is offline in health once it has sent nothing for 10 s while a reconnect has failed, with the
//! reason the ingest gives; before that it is stalled (capability health.offline).
use super::Service;
use super::api::Simulator;
use super::review1::recording;
use serde_json::Value;
use std::time::{Duration, Instant};

fn main_health(s: &Service, owner: &str, id: &str) -> Option<Value> {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{id}/health"),
        &[("Authorization", owner)],
        None,
    );
    (r.status == 200).then(|| r.json["value"]["streams"]["main"].clone())
}

#[test]
fn a_stopped_source_is_stalled_then_offline_with_its_reason_from_ten_seconds_after_its_last_picture()
 {
    let sim = Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    recording(&mut s, &sim);
    let h = [("Authorization", owner.as_str())];
    let id = s.request("GET", "/v0/cameras", &h, None).json["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let info = s.request("GET", "/v0/info", &h, None);
    assert!(
        info.json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "health.offline"),
        "{}",
        info.json
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let main = main_health(&s, &owner, &id);
        if main.as_ref().is_some_and(|m| m["state"] == "live") {
            // The key is there while live, as null: what tells a client this server judges offline itself.
            let main = main.unwrap();
            assert!(
                main.as_object()
                    .is_some_and(|m| m.contains_key("offline_reason")),
                "{main}"
            );
            assert!(main["offline_reason"].is_null(), "{main}");
            break;
        }
        assert!(Instant::now() < deadline, "never live: {main:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    drop(sim);
    let stopped = Instant::now();
    // Sampled every 200 ms: what the stream says, and when.
    let mut seen: Vec<(Duration, String)> = vec![];
    let offline = loop {
        let main = main_health(&s, &owner, &id).unwrap();
        let state = main["state"].as_str().unwrap().to_owned();
        if seen.last().is_none_or(|(_, last)| *last != state) {
            seen.push((stopped.elapsed(), state.clone()));
        }
        if state == "offline" {
            break main;
        }
        assert!(
            stopped.elapsed() < Duration::from_secs(30),
            "never offline: {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    // Stalled first, a brief gap, and offline no sooner than 10 s after the last picture.
    assert!(seen.iter().any(|(_, s)| s == "stalled"), "{seen:?}");
    let last = offline["last_picture_us"].as_i64().unwrap();
    let since = offline["since_us"].as_i64().unwrap();
    assert!(since - last >= 9_500_000, "{since} {last} {seen:?}");
    // The simulator's port is closed: nothing listens there now, so each reconnect is refused.
    assert_eq!(offline["offline_reason"], "refused", "{offline}");
    // It stays offline, with the same start, through the reconnects after it (one every few seconds).
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until {
        let main = main_health(&s, &owner, &id).unwrap();
        assert_eq!(main["state"], "offline", "{main} after {seen:?}");
        assert_eq!(main["since_us"].as_i64(), Some(since), "{main}");
        std::thread::sleep(Duration::from_millis(250));
    }
}
