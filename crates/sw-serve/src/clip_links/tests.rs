//! A whole server with a recording, a stand-in for our service that opens what it is sent, and one for the encoder.
mod sound;

use super::*;
use crate::{
    Playable, PlayableError,
    removal::OpenLocation,
    tunnel::tests::{Home, Reply, start},
};
use axum::{
    Json,
    http::{Method, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::Write,
    os::unix::fs::PermissionsExt,
};
use sw_api::{PutGrant, PutUser, Role};
use sw_control::{Condition, Credential};
use sw_media::{AccessUnit, Codec, Parameters, Recorded, SoundTrack, UnitSink};

const PATH: &str = "/v0/clip-links";
const CAMERA: &str = "00000000-0000-4000-8000-00000000000a";
const S: i64 = 1_000_000;
const TOKEN: &str = "upload-upload-upload-upload-upload-upload-1";

/// Our service as the contract has it, for one clip after another.
#[derive(Default)]
pub(crate) struct Clips {
    offered: bool,
    /// What a new clip is refused with.
    limit: Option<&'static str>,
    used: u64,
    opened: u64,
    /// What the next pieces are answered with instead of being taken.
    refuse: VecDeque<u16>,
    /// Pieces that get lost although they were taken.
    lose: Vec<String>,
    /// No piece of this file is taken.
    shut_at: Option<&'static str>,
    /// What happens as soon as a clip has been announced.
    on_new: Option<Box<dyn FnOnce() + Send>>,
    there: BTreeMap<String, There>,
    /// Everything asked, in order: the new clips, the pieces taken and the files done.
    log: Vec<String>,
}

#[derive(Default, Clone)]
struct There {
    sizes: BTreeMap<String, u64>,
    pieces: BTreeMap<String, Vec<u8>>,
    done: Vec<String>,
}

impl There {
    fn file(&self, name: &str) -> Vec<u8> {
        let count = self.pieces.keys().filter(|k| k.starts_with(name)).count();
        let pieces = (0..count).map(|n| self.pieces[&format!("{name}/{n}")].clone());
        pieces.collect::<Vec<_>>().concat()
    }
}

impl Clips {
    pub(crate) fn piece(&mut self, parts: &Parts, data: &[u8]) -> Response {
        let path: Vec<&str> = parts.uri.path().split('/').skip(2).collect();
        let [clip, file, number] = path[..] else {
            panic!("{}", parts.uri);
        };
        assert_eq!(parts.headers["authorization"], format!("Bearer {TOKEN}"));
        assert_eq!(parts.headers["content-length"], data.len().to_string());
        let piece = format!("{file}/{number}");
        if let Some(status) = self.refuse.pop_front() {
            return StatusCode::from_u16(status).unwrap().into_response();
        }
        if self.shut_at == Some(file) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let Some(there) = self.there.get_mut(clip) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let left = there.sizes[file] - number.parse::<u64>().unwrap() * PIECE;
        assert_eq!(data.len() as u64, left.min(PIECE), "{piece}");
        self.log.push(piece.clone());
        if let Some(at) = self.lose.iter().position(|lost| *lost == piece) {
            self.lose.remove(at);
        } else {
            there.pieces.insert(piece, data.to_vec());
        }
        StatusCode::NO_CONTENT.into_response()
    }

    pub(crate) fn answer(
        &mut self,
        covered: bool,
        method: &Method,
        rest: &str,
        body: &Value,
    ) -> Response {
        // Ending a link is always possible.
        if method == Method::DELETE {
            self.there.remove(&rest[1..]);
            return StatusCode::NO_CONTENT.into_response();
        }
        if !self.offered {
            return StatusCode::NOT_FOUND.into_response();
        }
        if !covered {
            return StatusCode::PAYMENT_REQUIRED.into_response();
        }
        let stops_at = now() + 7 * DAY;
        match (method.as_str(), rest) {
            ("GET", "") => {
                let whole = |t: &There, file: &str| t.done.iter().any(|d| d == file);
                let clips = self.there.iter().map(|(clip, t)| {
                    json!({
                        "clip": clip, "made_at": now(), "stops_at": stops_at, "play": whole(t, "play"),
                        "original": whole(t, "original"), "opened": self.opened,
                        "last_opened_at": (self.opened > 0).then(now),
                    })
                });
                let clips: Vec<Value> = clips.collect();
                Json(json!({
                    "used": { "clips": self.used + clips.len() as u64, "bytes": 0, "today": 1 }, "clips": clips,
                    "limits": { "clips": 50, "bytes": 10_737_418_240_u64, "clip_bytes": 1_073_741_824, "a_day": 20 },
                }))
                .into_response()
            }
            ("POST", "") => {
                if let Some(why) = self.limit {
                    return (StatusCode::CONFLICT, Json(json!({ "why": why }))).into_response();
                }
                let clip = format!("clip-clip-clip-clip-{:02}", self.log.len());
                let sizes = body["files"].as_object().unwrap().iter();
                let sizes = sizes.map(|(k, v)| (k.clone(), v.as_u64().unwrap()));
                let sizes: BTreeMap<String, u64> = sizes.collect();
                assert!(sizes.contains_key("about") && sizes.contains_key("original"));
                let there = There {
                    sizes,
                    ..There::default()
                };
                self.there.insert(clip.clone(), there);
                self.log.push(format!("new for {}", body["days"]));
                if let Some(then) = self.on_new.take() {
                    then();
                }
                Json(json!({ "clip": clip, "upload": TOKEN, "stops_at": stops_at })).into_response()
            }
            ("POST", rest) => {
                let clip = rest.split('/').nth(1).unwrap();
                let file = body["file"].as_str().unwrap();
                let Some(there) = self.there.get_mut(clip) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let count = pieces(there.sizes[file]);
                let here = |n: &u32| there.pieces.contains_key(&format!("{file}/{n}"));
                let missing: Vec<u32> = (0..count).filter(|n| !here(n)).collect();
                if !missing.is_empty() {
                    let missing = Json(json!({ "missing": missing }));
                    return (StatusCode::CONFLICT, missing).into_response();
                }
                there.done.push(file.to_owned());
                self.log.push(format!("{file} done"));
                StatusCode::NO_CONTENT.into_response()
            }
            _ => panic!("{method} {rest}"),
        }
    }
}

/// Opens a locked file as the page does.
fn open(key: &str, file: File, locked: &[u8]) -> Vec<u8> {
    let key = URL_SAFE_NO_PAD.decode(key).unwrap();
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap());
    let chunks: Vec<&[u8]> = locked.chunks((1 << 20) + 16).collect();
    let mut plain = Vec::new();
    for (n, chunk) in chunks.iter().enumerate() {
        let mut nonce = [0; 12];
        nonce[3] = file as u8;
        nonce[4..].copy_from_slice(&(n as u64).to_be_bytes());
        let with = [
            &b"spywake shared clip\n"[..],
            &[u8::from(n + 1 == chunks.len())],
        ]
        .concat();
        let mut data = chunk.to_vec();
        let nonce = Nonce::assume_unique_for_key(nonce);
        let opened = key.open_in_place(nonce, Aad::from(with), &mut data);
        plain.extend_from_slice(opened.expect("a chunk that opens"));
    }
    plain
}

/// Writes the pictures' sizes, and how much sound there is where it should have any. It can be made to wait.
#[derive(Default)]
struct Maker {
    hold: Arc<std::sync::atomic::AtomicBool>,
    fails: bool,
}

impl PlayableMaker for Maker {
    fn available(&self) -> bool {
        true
    }
    fn make(
        &self,
        recording: &mut dyn Iterator<Item = std::io::Result<Recorded>>,
        sound: Option<&SoundTrack>,
        out: &mut dyn Write,
        cancel: &CancellationToken,
    ) -> Result<Playable, PlayableError> {
        let (mut count, mut heard) = (0, 0);
        for recorded in recording {
            let picture = match recorded? {
                Recorded::Begins => continue,
                Recorded::Picture(picture) => picture,
                Recorded::Sound(run) => {
                    heard += run.samples.len();
                    continue;
                }
            };
            assert!(count > 0 || picture.key);
            writeln!(out, "{}", picture.data.len())?;
            count += 1;
            if self.fails {
                return Err(PlayableError::Failed("a picture it can't read".into()));
            }
            while self.hold.load(Ordering::Relaxed) {
                if cancel.is_cancelled() {
                    return Err(PlayableError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if let Some(track) = sound {
            writeln!(out, "{heard} of {}", track.codec)?;
        }
        Ok(Playable {
            width: 1920,
            height: 1080,
            codec: "avc1.640028".into(),
            duration_us: count * 100_000,
        })
    }
}

/// What Kim may do from now on.
async fn allow_kim(shared: Arc<Shared>, may_send_links: bool, sound: bool, condition: Condition) {
    let grant = PutGrant {
        camera_id: id(CAMERA),
        live: true,
        playback: true,
        sound,
        talk: false,
    };
    let user = PutUser {
        name: "Kim".into(),
        email: None,
        role: Role::Viewer,
        grants: vec![grant],
        can_switch_mode: None,
        may_send_links: Some(may_send_links),
    };
    let kim = id("00000000-0000-4000-8000-0000000000bb");
    let save = move |c: &mut sw_control::Control| {
        c.authorized(Credential::Owner, "unix", |a| {
            a.put_user(&kim, condition, user)
        })
    };
    shared.database(save).await.unwrap();
    shared.recorder.changed();
}

/// Ten pictures a second with a whole one each second, `wide` pixels wide, in a location of its own.
fn record(dir: &Path, base: i64, seconds: i64, wide: u16, size: usize) -> sw_store::Archive {
    let fixture = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
    let at = fixture.windows(4).rposition(|b| b == b"avc1").unwrap() - 4;
    let length = u32::from_be_bytes(fixture[at..at + 4].try_into().unwrap()) as usize;
    let mut entry = fixture[at..at + length].to_vec();
    entry[32..34].copy_from_slice(&wide.to_be_bytes());
    let parameters = Arc::new(Parameters {
        codec: Codec::H264,
        width: wide,
        height: 360,
        sample_entry: entry.into(),
    });
    let root = dir.join("footage");
    std::fs::create_dir(&root).unwrap();
    let mut archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: dir.join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let writer = archive.writer(&key, false).unwrap();
    for i in 0..seconds * 10 {
        let at = i * 100_000;
        let whole = at % S == 0;
        let mut data = (size as u32).to_be_bytes().to_vec();
        data.resize(4 + size, 7);
        data[4] = if whole { 0x65 } else { 0x41 };
        let picture = AccessUnit {
            parameters: parameters.clone(),
            key: whole,
            wall_us: base + at,
            arrival_us: base + at,
            sequence: i as u64,
            camera_tick: at * 9 / 100,
            nominal_ticks: 9000,
            data: data.into(),
        };
        // The writer's queue is as long as a camera needs, not a test.
        while writer.push(picture.clone()).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    drop(writer);
    archive.close_writer(&key).unwrap();
    archive
}

struct Place {
    home: Home,
    archive: sw_store::Archive,
    base: i64,
}

impl Place {
    /// A server with Spywake+ and a camera that recorded ten seconds.
    async fn new(wide: u16, size: usize) -> Self {
        let home = Home::new().await;
        let works = now() + 30 * DAY;
        let key = json!({ "status": "active", "until": works, "works_until": works });
        {
            let mut names = home.names.lock().unwrap();
            names.plus = Some(false);
            names.key = Some((200, key));
            names.clips.offered = true;
        }
        let base = (now() - 3600) * S;
        let archive = record(home.dir.path(), base, 10, wide, size);
        let place = Self {
            home,
            archive,
            base,
        };
        place.publish();
        let camera = json!({
            "name": "Driveway", "enabled": true, "credential_id": null, "template_id": null,
            "endpoints": { "main": "rtsp://127.0.0.1:554/main", "sub": null },
            "settings": { "main": [], "sub": [] },
        });
        let add = move |c: &mut sw_control::Control| {
            c.authorized(Credential::Owner, "unix", |a| {
                let kind = sw_control::ResourceKind::Camera;
                a.put_resource(kind, &id(CAMERA), Condition::Create, camera)
            })?;
            Ok(())
        };
        place.home.server.shared().database(add).await.unwrap();
        let index = place.home.dir.path().join("config.db");
        assert!(index.exists());
        rusqlite::Connection::open(index)
            .unwrap()
            .execute("UPDATE control_archives SET stream_name='gate'", [])
            .unwrap();
        let remember = json!({ "key": "SPYWAKE-PLUS-KEY" });
        let extra = "If-Match: \"1\"\r\n";
        let entered = (place.home).at_home("PUT", "/v0/plus", &place.home.owner, extra, remember);
        assert_eq!(entered.await.status, 200);
        place.offered(true).await;
        place
    }

    fn publish(&self) {
        let recorder = self.home.server.recorder();
        recorder.publish(BTreeMap::new(), vec![self.archive.reader()]);
        recorder.publish_locations(vec![OpenLocation {
            id: id("00000000-0000-4000-8000-0000000000ff"),
            reader: self.archive.reader(),
            status: None,
        }]);
    }

    fn clips<T>(&self, change: impl FnOnce(&mut Clips) -> T) -> T {
        change(&mut self.home.names.lock().unwrap().clips)
    }

    async fn ask(&self, method: &str, path: &str, token: &str, body: Value) -> Reply {
        let extra = format!("Idempotency-Key: {}\r\n", uuid::Uuid::new_v4());
        self.home.at_home(method, path, token, &extra, body).await
    }

    fn clip(&self) -> Value {
        let (start, end) = (self.base + 2 * S, self.base + 8 * S);
        json!({ "camera_id": CAMERA, "start_us": start, "end_us": end, "days": 7 })
    }

    async fn make(&self) -> String {
        let made = (self.ask("POST", PATH, &self.home.owner, self.clip())).await;
        assert_eq!(made.status, 202, "{}", made.body);
        assert_ne!(made.body["state"], "failed", "{}", made.body);
        made.body["id"].as_str().unwrap().to_owned()
    }

    async fn list(&self, token: &str) -> Vec<Value> {
        let listed = self.ask("GET", PATH, token, Value::Null).await;
        assert_eq!(listed.status, 200, "{}", listed.body);
        listed.body["links"].as_array().unwrap().clone()
    }

    async fn until(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..400 {
            last = self.list(&self.home.owner).await[0].clone();
            if done(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("not in time: {what}: {last}");
    }

    async fn offered(&self, offered: bool) {
        for _ in 0..200 {
            let info = (self.ask("GET", "/v0/info", &self.home.owner, Value::Null)).await;
            let all = info.body["capabilities"].as_array().unwrap();
            if all.iter().any(|c| c == sw_api::SERVER_CLIP_LINKS_V1) == offered {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("offered isn't {offered}");
    }

    /// Kim, with the right given, and Kim's phone.
    async fn kim(&self, may_send_links: bool) -> String {
        let kim = id("00000000-0000-4000-8000-0000000000bb");
        self.allow(may_send_links, Condition::Create).await;
        self.home.pair("Kim", Some(kim)).await.0
    }

    async fn allow(&self, may_send_links: bool, condition: Condition) {
        self.allow_hearing(may_send_links, false, condition).await;
    }

    async fn allow_hearing(&self, may_send_links: bool, sound: bool, condition: Condition) {
        let shared = self.home.server.shared().clone();
        allow_kim(shared, may_send_links, sound, condition).await;
    }

    /// What was waiting to be sent is deleted right after the last of it has arrived.
    async fn cleared(&self) {
        for _ in 0..200 {
            if self.beside().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("left behind: {:?}", self.beside());
    }

    fn beside(&self) -> Vec<String> {
        self.archive.reader().names_beside().unwrap()
    }
}

fn id(raw: &str) -> Id {
    raw.to_owned().try_into().unwrap()
}

fn state(link: &Value) -> &str {
    link["state"].as_str().unwrap()
}

/// The two halves of a link.
fn halves(link: &Value) -> (String, String) {
    let link = url::Url::parse(link["link"].as_str().expect("a link")).unwrap();
    let key = link.fragment().unwrap().to_owned();
    (link.path()[1..].to_owned(), key)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_that_plays_as_it_is_is_sent_once_and_only_its_people_get_the_link() {
    let place = Place::new(640, 900).await;
    place.home.server.set_timezone("America/Chicago".into());
    let (kim, clip) = (place.kim(false).await, place.clip());
    assert_eq!(
        place.ask("POST", PATH, &kim, clip.clone()).await.status,
        403
    );
    place.allow(true, Condition::Match(1)).await;
    let session = place.ask("GET", "/v0/session", &kim, Value::Null).await;
    assert_eq!(session.body["may_send_links"], true);

    // The same request twice is one link.
    let extra = format!("Idempotency-Key: {}\r\n", uuid::Uuid::new_v4());
    let post = || (place.home).at_home("POST", PATH, &kim, &extra, clip.clone());
    let (first, again) = (post().await, post().await);
    assert_eq!((first.status, again.status), (202, 202), "{}", first.body);
    assert_eq!(first.body["id"], again.body["id"]);
    assert_eq!(first.body["plays_everywhere"], true);

    let link = place.until("ready", |l| state(l) == "ready").await;
    assert_eq!(
        (&link["made_by"], &link["mine"]),
        (&json!("Kim"), &json!(false))
    );
    assert_eq!(link["original_ready"], true);
    let log = place.clips(|c| c.log.clone());
    assert_eq!(
        log,
        [
            "new for 7",
            "about/0",
            "about done",
            "original/0",
            "original done"
        ]
    );
    let (number, key) = halves(&link);
    let there = place.clips(|c| c.there[&number].clone());
    let about = open(&key, File::About, &there.file("about"));
    let about: Value = serde_json::from_slice(&about).unwrap();
    let video = open(&key, File::Original, &there.file("original"));
    assert_eq!(&video[4..8], b"ftyp");
    assert_eq!(about["original"]["bytes"], video.len());
    assert_eq!(about["original"]["duration_us"], 6 * S);
    assert_eq!(about["play"], Value::Null);
    assert_eq!(
        (&about["camera"], &about["zone"]),
        (&json!("Driveway"), &json!("America/Chicago"))
    );
    assert_eq!(about["start_us"], place.base + 2 * S);

    // Nothing that was waiting is left, and the key is for the owner's eyes only.
    place.cleared().await;
    let file = place.home.dir.path().join("clip-links.json");
    assert!(std::fs::read_to_string(&file).unwrap().contains(&key));
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let database = std::fs::read(place.home.dir.path().join("config.db")).unwrap();
    let found = |text: &str| database.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(!found(&key) && !found(&number));
    let shown = format!(
        "{:?}",
        serde_json::from_value::<ClipLink>(link.clone()).unwrap()
    );
    assert!(shown.contains("[redacted]") && !shown.contains(&key));

    // Somebody else, who may send links too, sees nothing of it.
    place.make().await;
    place.until("both", |l| state(l) == "ready").await;
    let (all, kims) = (place.list(&place.home.owner).await, place.list(&kim).await);
    assert_eq!((all.len(), kims.len()), (2, 1));
    assert_eq!(
        (&kims[0]["id"], &kims[0]["mine"]),
        (&first.body["id"], &json!(true))
    );
    assert_ne!(halves(&all[0]).1, key);
    let owners = format!("{PATH}/{}", all[0]["id"].as_str().unwrap());
    for method in ["GET", "DELETE"] {
        assert_eq!(
            place.ask(method, &owners, &kim, Value::Null).await.status,
            404
        );
    }
    // Who may no longer play the camera back gets no link of it, and can still end it.
    let shared = place.home.server.shared();
    let revoke = move |c: &mut sw_control::Control| {
        c.authorized(Credential::Owner, "unix", |a| {
            let user = a.user(&id("00000000-0000-4000-8000-0000000000bb"))?;
            let mut put = serde_json::to_value(user.value)?;
            put["grants"] = json!([]);
            let version = Condition::Match(user.version.into());
            a.put_user(&user.id, version, serde_json::from_value(put)?)
        })
    };
    shared.database(revoke).await.unwrap();
    let kims = place.list(&kim).await;
    assert!(state(&kims[0]) == "ready" && kims[0].get("link").is_none());
    let own = format!("{PATH}/{}", first.body["id"].as_str().unwrap());
    assert_eq!(
        place.ask("DELETE", &own, &kim, Value::Null).await.status,
        204
    );
    assert!(!place.clips(|c| c.there.contains_key(&number)));
    assert!(!std::fs::read_to_string(&file).unwrap().contains(&key));
}

#[tokio::test(flavor = "multi_thread")]
async fn both_versions_go_up_in_pieces_and_a_lost_one_is_sent_again() {
    // 60 pictures of 300 KB: a piece and a bit.
    let place = Place::new(3840, 300_000).await;
    (place.home.server).set_playable_maker(Arc::new(Maker::default()));
    place.clips(|c| {
        c.refuse.extend([503, 500]);
        c.lose.push("original/0".into());
        c.opened = 3;
    });
    place.make().await;
    let link = place.until("whole", |l| l["original_ready"] == true).await;
    assert_eq!(
        (state(&link), &link["plays_everywhere"]),
        ("ready", &json!(true))
    );
    assert_eq!(link["sent_bytes"], link["total_bytes"]);
    assert!(link.get("problem").is_none(), "{link}");
    let log = place.clips(|c| c.log.clone());
    let expected = [
        "new for 7",
        "about/0",
        "about done",
        "play/0",
        "play done",
        "original/0",
        "original/1",
        "original/0",
        "original done",
    ];
    assert_eq!(log, expected);
    let (number, key) = halves(&link);
    let there = place.clips(|c| c.there[&number].clone());
    let play = open(&key, File::Play, &there.file("play"));
    assert_eq!(play, "300004\n".repeat(60).into_bytes());
    let original = open(&key, File::Original, &there.file("original"));
    let about = open(&key, File::About, &there.file("about"));
    let about: Value = serde_json::from_slice(&about).unwrap();
    assert_eq!(about["original"]["bytes"], original.len());
    assert_eq!(about["original"]["width"], 3840);
    assert_eq!(about["play"]["codec"], "avc1.640028");
    assert!(original.len() > 18_000_000);
    place.cleared().await;

    // How often it was opened, as the service says it. One that the service ended has stopped.
    place.home.server.shared().clip_links.state().asked = None;
    let link = place.until("opened", |l| l["opened"] == 3).await;
    assert!(link["last_opened_at_us"].is_i64());
    place.clips(|c| c.there.clear());
    place.home.server.shared().clip_links.state().asked = None;
    let link = place.until("stopped", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["code"], "stopped");
    assert!(link.get("link").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_goes_on_with_what_was_sent_and_with_what_was_made() {
    let mut place = Place::new(3840, 20_000).await;
    let maker = Arc::new(Maker::default());
    place.home.server.set_playable_maker(maker.clone());
    place.clips(|c| c.shut_at = Some("original"));
    let first = place.make().await;
    // The link works meanwhile, and says what the recording waits for.
    let held = place.until("held up", |l| l.get("problem").is_some()).await;
    assert_eq!(
        (state(&held), &held["problem"]["code"]),
        ("ready", &json!("unreachable"))
    );
    assert_eq!(held["original_ready"], false);
    assert_eq!(place.beside().len(), 3);
    // Nothing else is made while nothing can be sent.
    let second = place.make().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(place.beside().len(), 3);
    let stray = place.archive.reader();
    stray.create_beside("left-over.play").unwrap();

    place.home.job.abort();
    let _ = (&mut place.home.job).await;
    place.clips(|c| c.shut_at = None);
    (place.home.server, place.home.job) = start(place.home.dir.path()).await;
    place.publish();
    // The second one waited to be made, for somebody whose sign-in is no longer known. They still may.
    let mut whole = false;
    for _ in 0..200 {
        let links = place.list(&place.home.owner).await;
        whole = links[1]["id"] == first && links[1]["original_ready"] == true;
        if whole && place.beside().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(whole, "the first one went on");
    let made = place.until("made", |l| l["original_ready"] == true).await;
    assert_eq!(made["id"], second);
    let (number, key) = halves(&place.list(&place.home.owner).await[1]);
    assert_eq!(halves(&held), (number.clone(), key.clone()));
    let there = place.clips(|c| c.there[&number].clone());
    assert_eq!(
        &open(&key, File::Original, &there.file("original"))[4..8],
        b"ftyp"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_right_that_is_taken_away_or_a_link_that_is_ended_stops_the_making() {
    let place = Place::new(3840, 900).await;
    let maker = Maker::default();
    let hold = maker.hold.clone();
    hold.store(true, Ordering::Relaxed);
    place.home.server.set_playable_maker(Arc::new(maker));
    let kim = place.kim(true).await;
    let made = place.ask("POST", PATH, &kim, place.clip()).await;
    assert_eq!(made.status, 202);
    let making = async || {
        for _ in 0..200 {
            if !place.beside().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("nothing is being made");
    };
    making().await;
    place.allow(false, Condition::Match(1)).await;
    let link = place.until("refused", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["code"], "not_allowed");
    place.cleared().await;

    let id = place.make().await;
    making().await;
    let path = format!("{PATH}/{id}");
    let ended = place
        .ask("DELETE", &path, &place.home.owner, Value::Null)
        .await;
    assert_eq!(ended.status, 204);
    place.cleared().await;
    assert_eq!(place.list(&place.home.owner).await.len(), 1);
    assert!(place.clips(|c| c.log.is_empty()), "nothing was announced");

    // A maker that gives up leaves the recording, which is worth sending.
    let maker = Maker {
        fails: true,
        ..Maker::default()
    };
    place.home.server.set_playable_maker(Arc::new(maker));
    place.make().await;
    let link = place.until("ready", |l| state(l) == "ready").await;
    assert_eq!(link["plays_everywhere"], false);
    let sizes = place.clips(|c| c.there[&halves(&link).0].sizes.clone());
    assert_eq!(sizes.keys().collect::<Vec<_>>(), ["about", "original"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_are_said_in_words() {
    let place = Place::new(640, 900).await;
    let owner = &place.home.owner;
    let post = async |change: Value| {
        let mut clip = place.clip();
        for (name, value) in change.as_object().unwrap() {
            clip[name] = value.clone();
        }
        let answer = place.ask("POST", PATH, owner, clip).await;
        let code = answer.body["code"].as_str().unwrap_or_default().to_owned();
        (answer.status, code, answer.body)
    };
    let base = place.base;
    for (change, status, code) in [
        (json!({ "days": 2 }), 422, "invalid_value"),
        (json!({ "end_us": base }), 422, "invalid_value"),
        (json!({ "end_us": base + 603 * S }), 413, "too_large"),
        (
            json!({ "start_us": base - 90 * S, "end_us": base - 60 * S }),
            409,
            "range_gap",
        ),
        (
            json!({ "camera_id": "00000000-0000-4000-8000-00000000000c" }),
            404,
            "not_found",
        ),
    ] {
        let (answered, said, _) = post(change.clone()).await;
        assert_eq!((answered, &*said), (status, code), "{change}");
    }
    // A limit that is known before anything is made.
    place.clips(|c| c.used = 50);
    let (status, code, body) = post(json!({})).await;
    assert_eq!((status, &*code), (409, "share_limit"));
    assert_eq!(body["reason"], "clips");
    assert!(body["message"].as_str().unwrap().contains("50 links"));
    place.clips(|c| c.used = 0);

    // One that only the service knows, when the clip is ready.
    place.clips(|c| c.limit = Some("held"));
    assert_eq!(post(json!({})).await.0, 202);
    let link = place.until("refused", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["code"], "share_limit");
    assert!(
        link["problem"]["message"]
            .as_str()
            .unwrap()
            .contains("reported")
    );
    place.cleared().await;
    place.clips(|c| c.limit = None);

    // A link works on until the service has stopped it, and nobody is told otherwise.
    let made = place.make().await;
    let ready = place.until("ready", |l| state(l) == "ready").await;
    let path = format!("{PATH}/{made}");
    place.home.names.lock().unwrap().down = true;
    let kept = place.ask("DELETE", &path, owner, Value::Null).await;
    assert_eq!(
        (kept.status, &kept.body["code"]),
        (503, &json!("unavailable"))
    );
    assert!(!kept.body.to_string().contains(&halves(&ready).1));
    assert!(place.ask("GET", &path, owner, Value::Null).await.body["link"].is_string());
    place.home.names.lock().unwrap().down = false;

    // Once Spywake+ has ended, or the service no longer offers it, there is nothing to offer here.
    place.home.names.lock().unwrap().clips.offered = false;
    let (status, code, _) = {
        place.home.server.shared().clip_links.offer(false);
        post(json!({})).await
    };
    assert_eq!((status, &*code), (409, "links_not_offered"));
    place.offered(false).await;
    // The link that is out works on, and can still be seen and ended.
    let can = async || {
        let info = place.ask("GET", "/v0/info", owner, Value::Null).await;
        info.body["capabilities"]
            .to_string()
            .contains(sw_api::SERVER_CLIP_LINKS_LIST_V1)
    };
    assert!(can().await);
    let ended = place.ask("DELETE", &path, owner, Value::Null).await;
    assert_eq!(ended.status, 204);
    assert!(!can().await);
}

impl Place {
    fn links(&self) -> Arc<Shared> {
        self.home.server.shared()
    }

    /// Changes a clip in the middle of things.
    fn set(&self, id: &str, change: impl FnOnce(&mut Entry)) {
        let id: Id = id.to_owned().try_into().unwrap();
        self.links().clip_links.update(&id, change).unwrap();
    }

    fn down(&self, down: bool) {
        self.home.names.lock().unwrap().down = down;
    }

    fn at_once(&self) {
        let shared = self.links();
        for live in shared.clip_links.state().live.values_mut() {
            live.next = None;
        }
        shared.clip_links.wake.notify_one();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_cannot_be_written_down_is_ended_before_it_works() {
    let place = Place::new(640, 900).await;
    let file = place.home.dir.path().join("clip-links.json");
    let in_the_way = file.clone();
    place.clips(|c| {
        c.on_new = Some(Box::new(move || {
            std::fs::remove_file(&in_the_way).unwrap();
            std::fs::create_dir(&in_the_way).unwrap();
        }));
    });
    place.make().await;
    let link = place.until("given up", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["message"], NOT_SAVED);
    place.cleared().await;
    for _ in 0..200 {
        if place.clips(|c| c.there.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(place.clips(|c| c.there.is_empty()), "it is still there");
    assert_eq!(place.clips(|c| c.log.clone()), ["new for 7"]);
    // What couldn't be written is written once it can be.
    std::fs::remove_dir(&file).unwrap();
    for _ in 0..200 {
        if file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved: Saved = private_load(&file).unwrap();
    assert!(saved.links[0].stage == Stage::Failed && saved.links[0].key.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_that_is_announced_while_it_is_ended_is_ended_there_too() {
    let place = Place::new(640, 900).await;
    place.make().await;
    place.until("ready", |l| state(l) == "ready").await;
    let shared = place.links();
    let links = &shared.clip_links;
    let ready = links.state().saved.links.remove(0);
    let on = std::sync::atomic::AtomicBool::new(true);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while on.load(Ordering::Relaxed) {
                for entry in &mut links.state().saved.links {
                    let announced = entry.clip.is_none();
                    (entry.clip, entry.number) = match announced {
                        true => (ready.clip.clone(), ready.number.clone()),
                        false => (None, None),
                    };
                }
                std::thread::yield_now();
            }
        });
        let ended: Vec<_> = (0..300)
            .map(|_| {
                let mut entry = ready.clone();
                (entry.clip, entry.number) = (None, None);
                let id = entry.id.clone();
                links.state().saved.links.push(entry);
                let end = links.end(&shared, None, &id);
                let ended = tokio::runtime::Handle::current();
                let ended = tokio::task::block_in_place(|| ended.block_on(end));
                links.state().saved.links.clear();
                ended.map_err(|e| e.to_string())
            })
            .collect();
        on.store(false, Ordering::Relaxed);
        assert!(
            ended.iter().all(Result::is_ok),
            "{:?}",
            ended.iter().find(|e| e.is_err())
        );
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn rights_are_looked_at_again_before_a_clip_is_announced() {
    let place = Place::new(640, 900).await;
    let kim = place.kim(true).await;
    place.down(true);
    let made = place.ask("POST", PATH, &kim, place.clip()).await;
    assert_eq!(made.status, 202, "{}", made.body);
    place.until("held up", |l| l.get("problem").is_some()).await;
    place.allow(false, Condition::Match(1)).await;
    place.down(false);
    place.at_once();
    let link = place.until("refused", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["code"], "not_allowed");
    assert!(place.clips(|c| c.log.is_empty()), "nothing was announced");
    place.cleared().await;

    // The link of a camera that is switched off plays nothing back here either.
    place.make().await;
    place.until("ready", |l| l["link"].is_string()).await;
    let owner = &place.home.owner;
    let camera = format!("/v0/cameras/{CAMERA}");
    let version = place.ask("GET", &camera, owner, Value::Null).await.body["version"].clone();
    let (path, extra) = (
        format!("{camera}/state"),
        format!("If-Match: \"{version}\"\r\n"),
    );
    let off = json!({ "state": "disabled" });
    let off = place.home.at_home("PUT", &path, owner, &extra, off).await;
    assert_eq!(off.status, 200, "{}", off.body);
    let link = place.list(owner).await.remove(0);
    assert!(
        state(&link) == "ready" && link.get("link").is_none(),
        "{link}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_stands_for_one_request_as_long_as_its_link_works() {
    let place = Place::new(640, 900).await;
    let extra = format!("Idempotency-Key: {}\r\n", uuid::Uuid::new_v4());
    let post = async |days: u8| {
        let mut clip = place.clip();
        clip["days"] = days.into();
        (place.home)
            .at_home("POST", PATH, &place.home.owner, &extra, clip)
            .await
    };
    let first = post(7).await.body["id"].clone();
    // The clip has times of its own by then, and it is the same request all the same.
    place.until("ready", |l| state(l) == "ready").await;
    assert_eq!(post(7).await.body["id"], first);
    let other = post(1).await;
    assert_eq!(
        (other.status, &other.body["code"]),
        (409, &json!("idempotency_mismatch"))
    );
    place.down(true);
    place.set(first.as_str().unwrap(), |entry| {
        entry.stops_at = Some(now() - 1)
    });
    let next = post(7).await;
    assert_eq!(next.status, 202, "{}", next.body);
    assert_ne!(next.body["id"], first);
    let listed = place.list(&place.home.owner).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], next.body["id"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_that_can_never_be_made_says_so() {
    let place = Place::new(3840, 900).await;
    let maker = Maker::default();
    let hold = maker.hold.clone();
    hold.store(true, Ordering::Relaxed);
    place.home.server.set_playable_maker(Arc::new(maker));
    place.make().await;
    let (old, large) = (place.make().await, place.make().await);
    place.set(&old, |entry| entry.made_at -= 2 * DAY);
    (place.links().clip_links.state().room.as_mut())
        .unwrap()
        .0
        .clip_bytes = 10;
    hold.store(false, Ordering::Relaxed);
    let link = place
        .until("the last one", |l| l.get("problem").is_some())
        .await;
    assert_eq!((&link["id"], state(&link)), (&json!(large), "failed"));
    assert_eq!(link["problem"]["code"], "share_limit");
    let links = place.list(&place.home.owner).await;
    assert_eq!(links[1]["problem"]["code"], "too_late");
    assert_eq!(state(&links[2]), "ready");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_arrives_after_the_service_stopped_a_clip_changes_nothing() {
    let place = Place::new(640, 900).await;
    place.clips(|c| c.shut_at = Some("original"));
    let made = place.make().await;
    place.until("held up", |l| l.get("problem").is_some()).await;
    assert!(!place.beside().is_empty());
    let shared = place.links();
    let links = &shared.clip_links;
    place.clips(|c| c.there.clear());
    links.state().asked = None;
    let link = place.until("stopped", |l| state(l) == "failed").await;
    assert_eq!(link["problem"]["code"], "stopped");
    place.cleared().await;
    links.took(&shared, &id(&made), Step::On).await;
    links
        .took(&shared, &id(&made), Step::Later("unreachable", None))
        .await;
    let link = place.list(&place.home.owner).await.remove(0);
    assert_eq!(link["problem"]["code"], "stopped");
    assert!(!links.state().live.contains_key(&id(&made)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_works_is_neither_lost_nor_called_broken() {
    let place = Place::new(3840, 900).await;
    (place.home.server).set_playable_maker(Arc::new(Maker::default()));
    place.clips(|c| c.shut_at = Some("original"));
    let made = place.make().await;
    place.until("held up", |l| l.get("problem").is_some()).await;
    // The service's time for it is up.
    place.clips(|c| (c.shut_at, c.refuse) = (None, [401].into()));
    place.at_once();
    let given_up = |l: &Value| l["problem"]["code"] == "too_late";
    let link = place.until("the original given up", given_up).await;
    assert_eq!(link["problem"]["message"], NO_ORIGINAL);
    assert!(state(&link) == "ready" && link["link"].is_string());
    place.cleared().await;

    // All of it had arrived when the server went off. Nobody has to be reached to see that, days later.
    place.down(true);
    place.set(&made, |entry| {
        (entry.stage, entry.problem) = (Stage::Sending, None);
        entry.made_at -= 2 * DAY;
        entry.files.iter_mut().for_each(|f| f.done = true);
    });
    place.at_once();
    let whole = || place.links().clip_links.state().saved.links[0].stage == Stage::Done;
    for _ in 0..200 {
        if whole() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(whole());
    let link = place.list(&place.home.owner).await.remove(0);
    assert!(link.get("problem").is_none(), "{link}");

    // A clock that was ahead for a while hides the link, and loses nothing.
    let mut stops = None;
    place.set(&made, |entry| stops = entry.stops_at.replace(now() - 60));
    assert!(place.list(&place.home.owner).await.is_empty());
    place.set(&made, |entry| entry.stops_at = stops);
    let back = place.list(&place.home.owner).await.remove(0);
    assert_eq!(back["link"], link["link"]);

    // It goes when the service doesn't know it any more either, or after a day without an answer.
    let out = |since: i64| {
        place.set(&made, |entry| {
            (entry.stops_at, entry.over_since) = (Some(now() - 60), Some(since));
        });
        place.links().clip_links.forget_old();
        place.links().clip_links.state().saved.links.len()
    };
    assert_eq!(out(now() - 3600), 1);
    place.clips(|c| c.there.clear());
    place.down(false);
    place.links().clip_links.ask(&place.links()).await.unwrap();
    assert!(place.links().clip_links.state().saved.links.is_empty());
}
