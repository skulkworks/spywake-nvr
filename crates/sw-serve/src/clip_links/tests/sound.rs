//! Recorded sound in what is handed out: who gets it, and what is said of it.
use super::*;
use sw_media::{SoundCodec, SoundFormat, SoundUnit};

impl Place {
    /// Blocks of 64 ms beside the camera's ten seconds of pictures, from `from` to `to` seconds.
    fn hears(&self, from: i64, to: i64) {
        let format = Arc::new(SoundFormat {
            codec: SoundCodec::Aac,
            rate: 16_000,
            channels: 1,
            config: vec![0x14, 0x08].into(),
        });
        let block = |n: i64| SoundUnit {
            data: vec![9; 100].into(),
            format: format.clone(),
            wall_us: self.base + from * S + n * 64_000,
            duration_us: 64_000,
            sequence: n as u64,
        };
        let units = (0..(to - from) * S / 64_000).map(block).collect();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let root = self.home.dir.path().join("footage");
        sw_store::fake_sound(&root, &key, units, vec![]);
    }

    async fn export(&self, token: &str, more: &str) -> Reply {
        let (start, end) = (self.base + 2 * S, self.base + 8 * S);
        let path =
            format!("/v0/cameras/{CAMERA}/export?stream=main&start_us={start}&end_us={end}{more}");
        self.home
            .at_home("GET", &path, token, "", Value::Null)
            .await
    }
}

fn has(reply: &Reply, name: &[u8]) -> bool {
    reply.raw[reply.head..].windows(4).any(|w| w == name)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_export_has_sound_when_it_is_asked_for_and_may_be_heard_and_says_so() {
    let place = Place::new(640, 900).await;
    let owner = place.home.owner.clone();
    let kim = place.kim(false).await;
    let said = |reply: &Reply| {
        assert_eq!(reply.status, 200, "{}", reply.body);
        let size = (reply.raw.len() - reply.head).to_string();
        assert_eq!(reply.header("Content-Length"), Some(size));
        reply.header("X-Sound")
    };
    // None was recorded.
    let plain = place.export(&owner, "").await;
    assert_eq!(said(&plain), None);
    let none = place.export(&owner, "&sound=1").await;
    assert_eq!(said(&none).as_deref(), Some("none"));
    assert!(none.raw[none.head..] == plain.raw[plain.head..]);

    place.hears(0, 10);
    let again = place.export(&owner, "").await;
    assert_eq!(said(&again), None);
    assert!(again.raw[again.head..] == plain.raw[plain.head..]);
    let sound = place.export(&owner, "&sound=1").await;
    assert_eq!(said(&sound).as_deref(), Some("included"));
    assert!(has(&sound, b"mp4a") && !has(&plain, b"mp4a"));
    assert_eq!(said(&place.export(&owner, "&sound=0").await), None);
    assert_eq!(place.export(&owner, "&sound=2").await.status, 422);

    // Somebody who may play it back and not hear it gets the pictures.
    let without = place.export(&kim, "&sound=1").await;
    assert_eq!(said(&without).as_deref(), Some("withheld"));
    assert!(without.raw[without.head..] == plain.raw[plain.head..]);
    place.allow_hearing(false, true, Condition::Match(1)).await;
    let with = place.export(&kim, "&sound=1").await;
    assert_eq!(said(&with).as_deref(), Some("included"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_has_sound_only_when_it_was_asked_for_by_somebody_who_may_hear_it() {
    let place = Place::new(3840, 900).await;
    (place.home.server).set_playable_maker(Arc::new(Maker::default()));
    place.hears(0, 10);
    let kim = place.kim(true).await;
    let mut wanted = place.clip();
    wanted["sound"] = json!(true);
    let refused = place.ask("POST", PATH, &kim, wanted.clone()).await;
    assert_eq!(
        (refused.status, &refused.body["code"]),
        (403, &json!("forbidden"))
    );
    place.allow_hearing(true, true, Condition::Match(1)).await;
    let made = place.ask("POST", PATH, &kim, wanted).await;
    assert_eq!((made.status, &made.body["sound"]), (202, &json!(true)));

    let whole = |l: &Value| l["original_ready"] == true;
    let link = place.until("whole", whole).await;
    assert_eq!(link["sound"], true);
    let (number, key) = halves(&link);
    let there = place.clips(|c| c.there[&number].clone());
    let about: Value =
        serde_json::from_slice(&open(&key, File::About, &there.file("about"))).unwrap();
    assert_eq!(about["play"]["codec"], "avc1.640028,mp4a.40.2");
    let codec = about["original"]["codec"].as_str().unwrap();
    assert!(codec.starts_with("avc1.") && codec.ends_with(",mp4a.40.2"));
    // Six seconds of it in both.
    let play = open(&key, File::Play, &there.file("play"));
    assert!(
        play.ends_with(b"\n94 of mp4a.40.2\n"),
        "{}",
        String::from_utf8_lossy(&play)
    );
    let original = open(&key, File::Original, &there.file("original"));
    assert!(original.windows(4).any(|w| w == b"mp4a"));
    assert_eq!(about["original"]["bytes"], original.len());

    // Nobody asked for it, as no older client does.
    place.make().await;
    let silent = place.until("whole", whole).await;
    assert!(silent.get("sound").is_none(), "{silent}");
    let (number, key) = halves(&silent);
    let there = place.clips(|c| c.there[&number].clone());
    let about: Value =
        serde_json::from_slice(&open(&key, File::About, &there.file("about"))).unwrap();
    assert_eq!(about["play"]["codec"], "avc1.640028");
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_may_no_longer_hear_gets_no_link_and_the_sending_stops() {
    let place = Place::new(640, 900).await;
    place.hears(0, 10);
    let kim = place.kim(true).await;
    place.allow_hearing(true, true, Condition::Match(1)).await;
    let mut wanted = place.clip();
    wanted["sound"] = json!(true);
    place.ask("POST", PATH, &kim, wanted.clone()).await;
    let whole = |l: &Value| l["original_ready"] == true;
    place.until("whole", whole).await;
    let links = async || place.ask("GET", PATH, &kim, Value::Null).await.body["links"].clone();
    assert!(links().await[0]["link"].is_string());
    place.allow_hearing(true, false, Condition::Match(2)).await;
    let link = links().await;
    assert!(link[0]["sound"] == true && link[0].get("link").is_none());

    // Another one, whose right goes when it has just been announced.
    place.allow_hearing(true, true, Condition::Match(3)).await;
    let shared = place.home.server.shared().clone();
    place.clips(|c| {
        c.log.clear();
        c.on_new = Some(Box::new(move || {
            let withdraw = move || {
                let alone = tokio::runtime::Runtime::new().unwrap();
                alone.block_on(allow_kim(shared, true, false, Condition::Match(4)));
            };
            std::thread::spawn(withdraw).join().unwrap();
        }));
    });
    place.ask("POST", PATH, &kim, wanted).await;
    let link = place.until("refused", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["code"], "not_allowed");
    assert_eq!(place.clips(|c| c.log.clone()), ["new for 7"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_of_a_stretch_without_sound_says_that_it_has_none() {
    let place = Place::new(640, 900).await;
    place.hears(9, 10);
    let mut wanted = place.clip();
    wanted["sound"] = json!(true);
    let extra = format!("Idempotency-Key: {}\r\n", uuid::Uuid::new_v4());
    let owner = &place.home.owner;
    let post = || (place.home).at_home("POST", PATH, owner, &extra, wanted.clone());
    let (made, again) = (post().await, post().await);
    assert_eq!(made.status, 202, "{}", made.body);
    assert!(made.body.get("sound").is_none());
    // The same request is the same link all the same.
    assert_eq!(made.body["id"], again.body["id"]);
}

#[test]
fn a_link_from_before_there_was_sound_has_none() {
    let entry = json!({
        "id": CAMERA, "request": CAMERA, "user": CAMERA, "camera": CAMERA, "camera_name": "Driveway",
        "start_us": 1, "end_us": 2, "made_at": 0, "days": 7, "plays_everywhere": true, "stage": "done",
        "problem": null, "failed_at": null, "key": null, "clip": null, "upload": null, "number": null,
        "stops_at": null, "place": null, "files": [], "opened": 0, "last_opened_at": null,
    });
    let entry: Entry = serde_json::from_value(entry).unwrap();
    assert!(!entry.sound && !entry.silent);
}
