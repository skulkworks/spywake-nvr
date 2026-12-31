//! Notification delivery tests with fake channels and loopback email receivers.
mod email;
use super::policy::{self, Picture, Policy};
use super::send::{self, Connect, SendFuture, Sender};
use super::*;
use std::collections::VecDeque;
use std::time::Duration;
use sw_api::{ChannelSettings, ChannelType, DeliveriesQuery, DeliveryState, NotificationRule};
use sw_control::notifications::{ChannelWrite, channel_view};
use sw_control::{Condition, Credential};
use sw_notify::{Delivered, Reason, SendError};
use sw_rules::{IncidentNotice, NoticeImage, NoticePhase};

const ONE: &str = "00000000-0000-4000-8000-0000000000e1";
const TWO: &str = "00000000-0000-4000-8000-0000000000e2";
const RULE_ONE: &str = "00000000-0000-4000-8000-0000000000f1";
const RULE_TWO: &str = "00000000-0000-4000-8000-0000000000f2";
const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";

/// What a fake channel does with one attempt.
#[derive(Clone)]
enum Step {
    Answer(Result<u16, SendError>),
    /// Waits this long, then answers 200.
    Slow(Duration),
    /// Waits this long, then answers this.
    Later(Duration, Result<u16, SendError>),
}

/// Fake channels, told apart by their webhook URL. Every attempt is recorded when it starts.
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<(String, Notification)>>,
    scripts: Mutex<HashMap<String, VecDeque<Step>>>,
    /// The step used when a channel's script is empty.
    otherwise: Mutex<HashMap<String, Step>>,
    /// Senders made, and those not yet dropped.
    made: Arc<std::sync::atomic::AtomicUsize>,
    live: Arc<std::sync::atomic::AtomicUsize>,
    /// How long making a sender takes.
    connect_delay: Mutex<Duration>,
    /// Requests started and not yet answered or dropped.
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    /// The time format of the sender each message went out through.
    formats: Mutex<Vec<sw_api::TimeFormat>>,
}

/// Counts a fake sender as live until it is dropped.
struct Live(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Fake {
    fn script(&self, url: &str, steps: Vec<Step>) {
        self.scripts
            .lock()
            .unwrap()
            .insert(url.into(), steps.into());
    }

    fn otherwise(&self, url: &str, step: Step) {
        self.otherwise.lock().unwrap().insert(url.into(), step);
    }

    fn sent(&self, url: &str) -> Vec<Notification> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter(|(u, _)| u == url)
            .map(|(_, n)| n.clone())
            .collect()
    }

    fn connect(self: &Arc<Self>) -> Connect {
        let fake = self.clone();
        Arc::new(move |channel_type, text, time_format| {
            let settings: ChannelSettings = serde_json::from_str(text).unwrap();
            let url = if channel_type == ChannelType::Email {
                "email".to_owned()
            } else {
                assert_eq!(channel_type, ChannelType::Webhook);
                settings.url.unwrap().expose().to_owned()
            };
            let fake = fake.clone();
            std::thread::sleep(*fake.connect_delay.lock().unwrap());
            fake.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            fake.live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let live = Live(fake.live.clone());
            Ok(Arc::new(move |message: Message| -> SendFuture {
                let Message::Notification(n) = message else {
                    panic!("an account email went to a fake channel");
                };
                let _live = &live;
                let fake = fake.clone();
                let url = url.clone();
                Box::pin(async move {
                    // The format of the sender that sent it, not of one made and let go.
                    fake.formats.lock().unwrap().push(time_format);
                    fake.sent.lock().unwrap().push((url.clone(), n));
                    fake.in_flight
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _flight = Live(fake.in_flight.clone());
                    let step = fake
                        .scripts
                        .lock()
                        .unwrap()
                        .get_mut(&url)
                        .and_then(VecDeque::pop_front)
                        .or_else(|| fake.otherwise.lock().unwrap().get(&url).cloned())
                        .unwrap_or(Step::Answer(Ok(200)));
                    match step {
                        Step::Answer(answer) => answer.map(|status| Delivered { status }),
                        Step::Slow(wait) => {
                            tokio::time::sleep(wait).await;
                            Ok(Delivered { status: 200 })
                        }
                        Step::Later(wait, answer) => {
                            tokio::time::sleep(wait).await;
                            answer.map(|status| Delivered { status })
                        }
                    }
                })
            }) as Sender)
        })
    }
}

fn url(channel: &str) -> String {
    format!("http://127.0.0.1:9/{channel}")
}

fn id(raw: &str) -> sw_api::Id {
    raw.to_owned().try_into().unwrap()
}

fn fast() -> Policy {
    Policy {
        first_retry_us: 20_000,
        max_retry_us: 100_000,
        max_attempts: 3,
        expiry_us: 3_600_000_000,
        send_timeout: Duration::from_secs(10),
        prune_every: Duration::from_secs(3600),
        idle_after: Duration::from_millis(50),
    }
}

/// A server data directory with channels and rules written as the API writes them.
struct Bench {
    dir: tempfile::TempDir,
    fake: Arc<Fake>,
    policy: Policy,
}

impl Bench {
    fn new() -> Bench {
        Bench {
            dir: tempfile::tempdir().unwrap(),
            fake: Arc::default(),
            policy: fast(),
        }
    }

    fn control(&self) -> Control {
        Control::open(self.dir.path()).unwrap()
    }

    /// Creates a webhook channel; returns its version.
    fn channel(&self, channel: &str) -> u64 {
        let settings = ChannelSettings {
            url: Some(url(channel).into()),
            ..Default::default()
        };
        self.configured_channel(channel, ChannelType::Webhook, settings)
    }

    fn configured_channel(
        &self,
        channel: &str,
        kind: ChannelType,
        settings: ChannelSettings,
    ) -> u64 {
        let view = channel_view(kind, &settings).unwrap();
        let reference = FileSecrets::open(self.dir.path())
            .unwrap()
            .put_channel(&serde_json::to_string(&settings).unwrap())
            .unwrap();
        self.control()
            .authorized(Credential::Owner, "local", |a| {
                a.put_channel(
                    &id(channel),
                    Condition::Create,
                    ChannelWrite {
                        name: "Hooks",
                        channel_type: kind,
                        settings: Some((&reference, view)),
                        same_email_login_as: None,
                    },
                )
            })
            .unwrap()
            .0
            .version
            .into()
    }

    /// Edits a channel: renames it and, given a URL, points it there (new settings).
    fn edit(&self, channel: &str, to: Option<&str>) {
        let version = self
            .control()
            .notification_channel(channel)
            .unwrap()
            .unwrap()
            .version;
        let settings = to.map(|to| {
            let settings = ChannelSettings {
                url: Some(to.to_owned().into()),
                ..Default::default()
            };
            let view = channel_view(ChannelType::Webhook, &settings).unwrap();
            let reference = FileSecrets::open(self.dir.path())
                .unwrap()
                .put_channel(&serde_json::to_string(&settings).unwrap())
                .unwrap();
            (reference, view)
        });
        self.control()
            .authorized(Credential::Owner, "local", |a| {
                a.put_channel(
                    &id(channel),
                    Condition::Match(version),
                    ChannelWrite {
                        name: "Renamed",
                        channel_type: ChannelType::Webhook,
                        settings: settings.as_ref().map(|(r, v)| (r.as_str(), v.clone())),
                        same_email_login_as: None,
                    },
                )
            })
            .unwrap();
    }

    /// Creates a rule; returns its version.
    fn rule(&self, rule: &str, channel: &str, cooldown_us: u64) -> u64 {
        self.rule_to(rule, &[channel], cooldown_us)
    }

    /// A rule that also sends the end.
    fn rule_to(&self, rule: &str, channels: &[&str], cooldown_us: u64) -> u64 {
        let rule_value: NotificationRule = serde_json::from_value(serde_json::json!({
            "name": "Anyone",
            "enabled": true,
            "channel_ids": channels,
            "send_end": true,
            "cameras": [],
            "classes": [],
            "zones": [],
            "kinds": [],
            "cooldown_us": cooldown_us,
        }))
        .unwrap();
        self.control()
            .authorized(Credential::Owner, "local", |a| {
                a.put_rule(&id(rule), Condition::Create, rule_value)
            })
            .unwrap()
            .version
            .into()
    }

    fn delivery(&self) -> Delivery {
        Delivery::with(
            self.dir.path(),
            url::Url::parse("https://server.example.test:8765/").unwrap(),
            self.fake.connect(),
            self.policy.clone(),
        )
        .unwrap()
    }

    fn deliveries(&self) -> Vec<sw_api::NotificationDelivery> {
        let mut items = self
            .control()
            .authorized(Credential::Owner, "local", |a| {
                a.deliveries(
                    &DeliveriesQuery {
                        channel_id: None,
                        rule_id: None,
                        limit: Some(500),
                    },
                    sw_control::now_us()?,
                )
            })
            .unwrap()
            .items;
        items.reverse();
        items
    }
}

/// An alert goes by the mode at the event's moment, not by the mode when it is told: one that began at Home stays quiet
/// after a switch to Away, and one that began while Away was still waiting to start does too.
#[tokio::test]
async fn a_rule_for_away_goes_by_the_mode_when_the_event_began() {
    use sw_api::HouseMode::{Away, Home};
    let bench = Bench::new();
    bench.channel(ONE);
    let version = bench.rule(RULE_ONE, ONE, 0);
    let switch = |mode, now| {
        let put = sw_api::PutMode { mode, now };
        bench
            .control()
            .authorized(Credential::Owner, "local", |a| a.put_mode(&put))
            .unwrap()
            .value
    };
    let modes = |version, modes| {
        bench
            .control()
            .authorized(Credential::Owner, "local", |a| {
                let rule = id(RULE_ONE);
                let mut value = a
                    .resource(sw_control::ResourceKind::NotificationRule, &rule)?
                    .value;
                value["modes"] = modes;
                a.put_rule(
                    &rule,
                    Condition::Match(version),
                    serde_json::from_value(value).unwrap(),
                )
            })
            .unwrap()
            .version
            .into()
    };
    let version: u64 = modes(version, serde_json::json!(["away"]));
    let delivery = bench.delivery();
    let asked = |incident, start_us| {
        !delivery
            .inner
            .accept(&notice(NoticePhase::Start, incident, start_us))
            .is_empty()
    };
    let before = sw_control::now_us().unwrap();
    assert!(asked(1, before), "nobody has switched: Away");
    let home: i64 = switch(Home, false).from_us.unwrap().into();
    assert!(!asked(6, home), "quiet at Home");
    let version = modes(version, serde_json::json!([]));
    assert!(asked(7, home), "also when home");
    modes(version, serde_json::json!(["away"]));
    let from: i64 = switch(Away, false).from_us.unwrap().into();
    assert!(!asked(2, home), "it began at Home");
    assert!(!asked(3, from - 1), "Away hasn't started yet");
    assert!(asked(4, from), "Away has started");
    let from: i64 = switch(Away, true).from_us.unwrap().into();
    assert!(asked(5, from + 1), "started now");
    delivery.stop();
}

fn notice(phase: NoticePhase, incident: u128, start_us: i64) -> IncidentNotice {
    IncidentNotice {
        phase,
        incident: uuid::Uuid::from_u128(incident),
        kind: "object".into(),
        camera_id: CAMERA.into(),
        camera_name: "Driveway".into(),
        classes: vec![1],
        class_names: vec!["person".into()],
        zone_ids: vec![],
        zone_names: vec![],
        entered: vec![],
        reached_us: None,
        start_us,
        activity_start_us: start_us,
        end_us: (phase == NoticePhase::End).then_some(start_us + 5_000_000),
        snapshot: None,
        with_person: None,
    }
}

fn with_picture(mut n: IncidentNotice) -> IncidentNotice {
    n.snapshot = Some(NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: vec![0xff, 0xd8, 0xff, 0xd9].into(),
        media_type: "image/jpeg".into(),
        width: 4,
        height: 3,
    });
    n
}

/// Waits up to ten seconds for `done`.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

fn finished(bench: &Bench, n: usize) -> bool {
    let items = bench.deliveries();
    items.len() == n && items.iter().all(|d| d.state != DeliveryState::Pending)
}

#[test]
fn policy_backs_off_honours_retry_after_and_gives_up() {
    let p = Policy::default();
    let retry = |retry_after| -> Result<Delivered, SendError> {
        Err(SendError::Retryable {
            reason: Reason::Status(503),
            retry_after,
        })
    };
    let at = |attempts, result: &Result<Delivered, SendError>| match policy::outcome(
        &p,
        attempts,
        0,
        1_000_000,
        result,
        Picture::None,
    ) {
        sw_control::notifications::Outcome::Retry { at_us, .. } => Some(at_us - 1_000_000),
        _ => None,
    };
    assert_eq!(at(1, &retry(None)), Some(10_000_000));
    assert_eq!(at(2, &retry(None)), Some(20_000_000));
    assert_eq!(at(5, &retry(None)), Some(160_000_000));
    assert_eq!(at(6, &retry(None)), None, "six attempts at most");
    assert_eq!(at(1, &retry(Some(60))), Some(60_000_000));
    assert_eq!(
        at(1, &retry(Some(100_000))),
        Some(300_000_000),
        "Retry-After is capped"
    );
    // Past the expiry the next attempt is not made.
    let late = policy::outcome(&p, 1, 0, 3_595_000_000, &retry(None), Picture::None);
    assert!(matches!(
        late,
        sw_control::notifications::Outcome::Failed { status: Some(503), ref error } if error == "status"
    ));
    let permanent = Err(SendError::Permanent {
        reason: Reason::Auth,
    });
    assert_eq!(
        policy::outcome(&p, 1, 0, 0, &permanent, Picture::None),
        sw_control::notifications::Outcome::Failed {
            status: None,
            error: "auth".into()
        }
    );
    assert_eq!(
        policy::outcome(
            &p,
            1,
            0,
            0,
            &Err(SendError::Invalid("title")),
            Picture::None
        ),
        sw_control::notifications::Outcome::Failed {
            status: None,
            error: "invalid".into()
        }
    );
    assert_eq!(
        policy::outcome(
            &p,
            2,
            0,
            0,
            &Ok(Delivered { status: 204 }),
            Picture::Dropped
        ),
        sw_control::notifications::Outcome::Delivered {
            status: 204,
            picture: "dropped"
        }
    );
    assert!(matches!(
        policy::outcome(&p, 2, 0, 0, &retry(None), Picture::Dropped),
        sw_control::notifications::Outcome::Retry {
            drop_image: true,
            ..
        }
    ));
    for (reason, large) in [
        (Reason::TooLarge, true),
        (Reason::Status(413), true),
        (Reason::Status(400), false),
    ] {
        assert_eq!(
            policy::too_large(&Err(SendError::Permanent { reason })),
            large
        );
    }
    assert!(!policy::too_large(&Err(SendError::Retryable {
        reason: Reason::Status(413),
        retry_after: None
    })));
}

#[test]
fn queued_notifications_read_back_with_their_picture() {
    let base = url::Url::parse("https://server.example.test/").unwrap();
    let n = sw_rules::notification(&with_picture(notice(NoticePhase::Start, 7, 1_000)), &base);
    assert!(n.image.is_some());
    let (text, image) = send::store(&n);
    assert!(!text.contains("ffd8"), "the picture is not in the text");
    assert_eq!(send::load(&text, image.as_ref()), Some(n.clone()));
    let mut bare = n;
    bare.image = None;
    assert_eq!(send::load(&text, None), Some(bare));
    assert_eq!(send::load("not json", None), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn left_objects_deliver_only_for_rules_that_opt_in() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let opted_in: NotificationRule = serde_json::from_value(serde_json::json!({
        "name": "Left objects",
        "enabled": true,
        "channel_ids": [ONE],
        "send_end": true,
        "cameras": [],
        "classes": [1],
        "zones": [],
        "kinds": ["object"],
        "left_objects": true,
        "cooldown_us": 0,
    }))
    .unwrap();
    bench
        .control()
        .authorized(Credential::Owner, "local", |a| {
            a.put_rule(&id(RULE_TWO), Condition::Create, opted_in)
        })
        .unwrap();

    let delivery = bench.delivery();
    let notices = delivery.notices();
    let t = 1_000_000_000_000;
    let crop = NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: vec![0xff, 0xd8, 0xff, 0xd9].into(),
        media_type: "image/jpeg".into(),
        width: 120,
        height: 90,
    };
    let make = |phase, incident, kind: &str, with_person| {
        let mut n = notice(phase, incident, t);
        n.kind = kind.into();
        n.classes = vec![];
        n.class_names = vec![];
        n.zone_ids = vec!["00000000-0000-4000-8000-0000000000d1".into()];
        n.zone_names = vec!["Porch".into()];
        n.with_person = Some(with_person);
        n.snapshot = Some(crop.clone());
        n
    };
    for n in [
        make(NoticePhase::Start, 11, "left_object", true),
        make(NoticePhase::End, 11, "left_object", true),
        make(NoticePhase::Start, 12, "object_removed", false),
        make(NoticePhase::End, 12, "object_removed", false),
    ] {
        notices.send(n).await.unwrap();
    }
    until("four deliveries sent for opted-in rule", || {
        bench
            .deliveries()
            .iter()
            .filter(|d| d.state == DeliveryState::Delivered)
            .count()
            == 4
    })
    .await;
    let delivered = bench.deliveries();
    assert_eq!(delivered.len(), 4);
    assert!(delivered.iter().all(|d| d.rule_id.as_str() == RULE_TWO));
    assert!(delivered.iter().all(|d| d.picture == "sent"));

    let sent = bench.fake.sent(&url(ONE));
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].title, "Left object");
    assert_eq!(sent[0].body, "Porch · Driveway · with a person");
    assert_eq!(
        sent[0].image.as_ref().map(|i| (i.width, i.height)),
        Some((120, 90))
    );
    assert_eq!(sent[1].title, "Left object ended");
    assert_eq!(sent[2].title, "Object removed");
    assert_eq!(sent[2].body, "Porch · Driveway");
    assert_eq!(
        sent[2].image.as_ref().map(|i| (i.width, i.height)),
        Some((120, 90))
    );
    assert_eq!(sent[3].title, "Object removed ended");
    delivery.stop();
}

#[tokio::test]
async fn email_queue_sends_camera_zone_and_webp_after_temporary_smtp_refusal() {
    let bench = Bench::new();
    let settings = serde_json::from_value(serde_json::json!({
        "email": {"method": "smtp", "host": "127.0.0.1", "port": 465, "security": "tls",
                  "account": "sender@example.invalid", "app_password": "fixture"}
    }))
    .unwrap();
    bench.configured_channel(ONE, ChannelType::Email, settings);
    bench.channel(TWO);
    bench.rule(RULE_ONE, ONE, 0);
    bench.rule(RULE_TWO, TWO, 0);
    bench.fake.script(
        "email",
        vec![
            Step::Answer(Err(SendError::Retryable {
                reason: Reason::Status(450),
                retry_after: None,
            })),
            Step::Answer(Ok(250)),
        ],
    );

    let mut incident = with_picture(notice(NoticePhase::Start, 1, 1_000_000));
    incident.zone_names.push("Gate".into());
    incident.snapshot = Some(NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: b"RIFF-test-WEBP".to_vec().into(),
        media_type: "image/webp".into(),
        width: 4,
        height: 3,
    });
    let delivery = bench.delivery();
    delivery.notices().send(incident).await.unwrap();
    until("the email retry and webhook delivery", || {
        finished(&bench, 2)
    })
    .await;

    let email = bench.fake.sent("email");
    assert_eq!(email.len(), 2);
    assert_eq!(email[0], email[1]);
    // What the email's facts are written from.
    assert_eq!(email[0].event["camera_name"], "Driveway");
    assert_eq!(email[0].event["zone_names"], serde_json::json!(["Gate"]));
    assert_eq!(email[0].time_us, 1_000_000);
    assert_eq!(
        email[0].image.as_ref().unwrap().media_type,
        sw_notify::ImageType::Webp
    );
    assert_eq!(email[0].link.as_ref().unwrap().path(), "/events");
    assert_eq!(bench.fake.sent(&url(TWO))[0].title, "person on Driveway");
    assert!(
        bench
            .deliveries()
            .iter()
            .all(|item| item.state == DeliveryState::Delivered)
    );
    delivery.stop();
}

#[tokio::test]
async fn a_message_is_sent_with_the_time_format_set_when_it_goes_out() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    for (n, format) in [
        (1, sw_api::TimeFormat::H24),
        (2, sw_api::TimeFormat::H12),
        (3, sw_api::TimeFormat::H24),
    ] {
        bench
            .control()
            .authorized(Credential::Owner, "local", |a| {
                let version = a.viewing()?.version.into();
                a.put_viewing(
                    Condition::Match(version),
                    sw_api::PutViewing {
                        time_format: Some(format),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        delivery
            .notices()
            .send(notice(NoticePhase::Start, n as u128, 1_000_000))
            .await
            .unwrap();
        until("the delivery", || finished(&bench, n)).await;
        assert_eq!(bench.fake.formats.lock().unwrap().last(), Some(&format));
    }
    // One message each, so each format above is that message's own.
    assert_eq!(bench.fake.formats.lock().unwrap().len(), 3);
    delivery.stop();
}

/// The chosen address goes into a link only while it works. A link sent without it leads to the usual one.
#[tokio::test]
async fn a_link_leads_to_the_chosen_address_while_that_works() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let own = works.clone();
    delivery.set_own_origin(Arc::new(move || {
        own.load(std::sync::atomic::Ordering::Relaxed)
            .then(|| "https://birchwood.example.test:8765/".parse().unwrap())
    }));
    let hosts = [
        (false, "server.example.test"),
        (true, "birchwood.example.test"),
        (false, "server.example.test"),
    ];
    for (n, (working, host)) in hosts.into_iter().enumerate() {
        works.store(working, std::sync::atomic::Ordering::Relaxed);
        let start = notice(NoticePhase::Start, n as u128 + 1, 1_000_000);
        delivery.notices().send(start).await.unwrap();
        until("the delivery", || finished(&bench, n + 1)).await;
        let sent = bench.fake.sent(&url(ONE));
        let link = sent[n].link.as_ref().unwrap();
        assert_eq!((link.host_str(), link.port()), (Some(host), Some(8765)));
    }
    delivery.stop();
}

#[test]
fn channels_connect_from_what_the_api_accepts() {
    let made = send::connect(jiff::tz::TimeZone::UTC, None);
    let connect = |kind, text: &str| made(kind, text, sw_api::TimeFormat::H24);
    let webhook = ChannelSettings {
        url: Some("http://127.0.0.1:9/in".to_owned().into()),
        headers: Some(vec![sw_api::ChannelHeader {
            name: "Authorization".into(),
            value: "Bearer x".to_owned().into(),
        }]),
        signing_secret: Some("s".to_owned().into()),
        ..Default::default()
    };
    let ntfy = ChannelSettings {
        server: Some("http://127.0.0.1:9/".to_owned().into()),
        topic: Some("alerts_1".to_owned().into()),
        token: Some("tk_x".to_owned().into()),
        ..Default::default()
    };
    let pushover = ChannelSettings {
        application_token: Some("app_x".to_owned().into()),
        user_key: Some("user_y".to_owned().into()),
        device: Some("iphone_1".to_owned().into()),
        priority: Some(1),
        ..Default::default()
    };
    let smtp = serde_json::from_value(serde_json::json!({
        "email": {"method":"smtp", "host":"127.0.0.1", "port":465, "security":"tls",
                  "account":"from@example.invalid", "app_password":"fixture-password"}
    }))
    .unwrap();
    let service = serde_json::from_value(serde_json::json!({
        "email": {"method":"resend", "api_key":"fixture-key",
                  "from":"from@example.invalid", "to":"to@example.invalid"}
    }))
    .unwrap();
    let mqtt = serde_json::from_value(serde_json::json!({
        "mqtt": {"host":"127.0.0.1", "port":1883, "tls":false, "username":"cameras",
                 "password":"fixture-password", "topic":"cameras/alerts"}
    }))
    .unwrap();
    for (kind, settings) in [
        (ChannelType::Webhook, webhook),
        (ChannelType::Ntfy, ntfy),
        (ChannelType::Pushover, pushover),
        (ChannelType::Email, smtp),
        (ChannelType::Email, service),
        (ChannelType::Mqtt, mqtt),
    ] {
        channel_view(kind, &settings).unwrap();
        assert!(connect(kind, &serde_json::to_string(&settings).unwrap()).is_ok());
    }
    assert_eq!(
        connect(ChannelType::Ntfy, "{}").err(),
        Some("channel_invalid")
    );
    assert_eq!(
        connect(ChannelType::Pushover, "{}").err(),
        Some("channel_invalid")
    );
    assert_eq!(
        connect(ChannelType::Mqtt, "{}").err(),
        Some("channel_invalid")
    );
    assert_eq!(
        connect(
            ChannelType::Pushover,
            r#"{"application_token":"app_x","user_key":"user_y","priority":3}"#,
        )
        .err(),
        Some("channel_invalid")
    );
    assert_eq!(
        connect(ChannelType::Webhook, "not json").err(),
        Some("channel_invalid")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_incident_sends_one_start_and_one_end_and_the_cooldown_holds_back_the_next() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 60_000_000);
    let delivery = bench.delivery();
    let notices = delivery.notices();
    let t = 1_000_000_000_000;
    for n in [
        notice(NoticePhase::Start, 1, t),
        notice(NoticePhase::End, 1, t),
        // Within the cooldown: neither its start nor its end is sent.
        notice(NoticePhase::Start, 2, t + 10_000_000),
        notice(NoticePhase::End, 2, t + 10_000_000),
    ] {
        notices.send(n).await.unwrap();
    }
    until("four notices", || delivery.received() == 4).await;
    until("two deliveries", || finished(&bench, 2)).await;
    let sent = bench.fake.sent(&url(ONE));
    let ids: Vec<&str> = sent.iter().map(|n| n.id.as_str()).collect();
    let incident = uuid::Uuid::from_u128(1);
    assert_eq!(
        ids,
        [format!("{incident}-start"), format!("{incident}-end")]
    );
    assert_eq!(
        sent[0].link.as_ref().map(url::Url::as_str),
        Some(format!("https://server.example.test:8765/events?incident={incident}").as_str())
    );
    let items = bench.deliveries();
    assert!(items.iter().all(|d| d.state == DeliveryState::Delivered
        && d.attempts == 1
        && d.rule_id.as_str() == RULE_ONE));
    assert_eq!(items[0].phase, "start");
    assert_eq!(items[1].phase, "end");
    delivery.stop();
}

/// Starts held for an end still to come.
fn held(bench: &Bench) -> i64 {
    rusqlite::Connection::open(bench.dir.path().join("config.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM control_delivery_holds", [], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Two notifications for every event: a rule that doesn't ask for the end sends only the start, through every channel,
/// and lets the start go when the event ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rule_sends_the_end_only_when_it_asks_for_it() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.channel(TWO);
    let rule = |channels: &[&str], send_end: Option<bool>| -> NotificationRule {
        let mut value = serde_json::json!({
            "name": "Anyone", "enabled": true, "channel_ids": channels, "cooldown_us": 0,
        });
        if let Some(on) = send_end {
            value["send_end"] = on.into();
        }
        serde_json::from_value(value).unwrap()
    };
    let put = |condition, rule| {
        bench
            .control()
            .authorized(Credential::Owner, "local", |a| {
                a.put_rule(&id(RULE_ONE), condition, rule)
            })
            .unwrap();
    };
    let ids = |channel: &str| -> Vec<String> {
        let sent = bench.fake.sent(&url(channel));
        sent.iter().map(|n| n.id.clone()).collect()
    };
    let name = |n: u128, phase: &str| format!("{}-{phase}", uuid::Uuid::from_u128(n));
    put(Condition::Create, rule(&[ONE, TWO], None));
    // The first start is still waiting to be tried again when the event ends: it goes all the same.
    bench.fake.script(
        &url(ONE),
        vec![Step::Answer(Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        }))],
    );
    let delivery = bench.delivery();
    let notices = delivery.notices();
    notices
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    notices
        .send(notice(NoticePhase::End, 1, 1_000))
        .await
        .unwrap();
    until("the end notice", || delivery.received() == 2).await;
    until("both starts and no hold", || {
        finished(&bench, 2) && held(&bench) == 0
    })
    .await;
    assert_eq!(ids(ONE), [name(1, "start"), name(1, "start")]);
    assert_eq!(ids(TWO), [name(1, "start")]);
    // Nothing keeps the finished starts from the prune.
    let later = sw_control::now_us().unwrap() + sw_control::notifications::FINISHED_KEPT_US + 1;
    bench.control().prune_deliveries(later).unwrap();
    assert_eq!(recorded(&bench), 0);

    // The rule as it is when the event ends decides: turned on in between, the end goes behind its start.
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    until("the second starts", || finished(&bench, 2)).await;
    assert_eq!(held(&bench), 2);
    put(Condition::Match(1), rule(&[ONE, TWO], Some(true)));
    notices
        .send(notice(NoticePhase::End, 2, 2_000))
        .await
        .unwrap();
    until("the second ends", || finished(&bench, 4)).await;
    assert_eq!(ids(TWO)[1..], [name(2, "start"), name(2, "end")]);
    // Turned off in between, it does not.
    notices
        .send(notice(NoticePhase::Start, 3, 3_000))
        .await
        .unwrap();
    until("the third starts", || finished(&bench, 6)).await;
    put(Condition::Match(2), rule(&[ONE, TWO], Some(false)));
    notices
        .send(notice(NoticePhase::End, 3, 3_000))
        .await
        .unwrap();
    until("the third end is let go", || held(&bench) == 0).await;
    assert_eq!(bench.deliveries().len(), 6);
    assert_eq!(ids(TWO)[3..], [name(3, "start")]);
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retryable_failure_is_tried_again_until_it_is_delivered_or_the_bound() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let retry = |reason| {
        Step::Answer(Err(SendError::Retryable {
            reason,
            retry_after: None,
        }))
    };
    bench.fake.script(
        &url(ONE),
        vec![retry(Reason::Connect), retry(Reason::Status(503))],
    );
    let delivery = bench.delivery();
    let notices = delivery.notices();
    notices
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the delivery", || finished(&bench, 1)).await;
    let d = &bench.deliveries()[0];
    assert_eq!(d.state, DeliveryState::Delivered);
    assert_eq!(d.attempts, 3);
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 3);

    // A channel that keeps failing gets `max_attempts` attempts and no more.
    bench.fake.otherwise(&url(ONE), retry(Reason::Timeout));
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    until("the failure", || finished(&bench, 2)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let d = &bench.deliveries()[1];
    assert_eq!(d.state, DeliveryState::Failed);
    assert_eq!(d.attempts, 3);
    assert_eq!(d.error.as_deref(), Some("timeout"));
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 6);
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permanent_failure_is_recorded_and_not_tried_again() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    bench.fake.script(
        &url(ONE),
        vec![Step::Answer(Err(SendError::Permanent {
            reason: Reason::Status(401),
        }))],
    );
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the failure", || finished(&bench, 1)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let d = &bench.deliveries()[0];
    assert_eq!(d.state, DeliveryState::Failed);
    assert_eq!(
        (d.attempts, d.status, d.error.as_deref()),
        (1, Some(401), Some("status"))
    );
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1);
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_picture_refused_as_too_large_is_sent_again_without_it() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let too_large = || {
        Step::Answer(Err(SendError::Permanent {
            reason: Reason::TooLarge,
        }))
    };
    bench.fake.script(&url(ONE), vec![too_large()]);
    let delivery = bench.delivery();
    let notices = delivery.notices();
    notices
        .send(with_picture(notice(NoticePhase::Start, 1, 1_000)))
        .await
        .unwrap();
    until("the delivery", || finished(&bench, 1)).await;
    let sent = bench.fake.sent(&url(ONE));
    assert_eq!(sent.len(), 2);
    assert!(sent[0].image.is_some());
    assert!(sent[1].image.is_none());
    assert_eq!(sent[0].id, sent[1].id);
    let d = &bench.deliveries()[0];
    assert_eq!(d.state, DeliveryState::Delivered);
    assert_eq!((d.attempts, d.picture.as_str()), (2, "dropped"));

    // Without a picture the same refusal is a failure.
    bench.fake.script(&url(ONE), vec![too_large()]);
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    until("the failure", || finished(&bench, 2)).await;
    let d = &bench.deliveries()[1];
    assert_eq!(d.state, DeliveryState::Failed);
    assert_eq!((d.attempts, d.error.as_deref()), (1, Some("too_large")));
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 3);

    // A picture dropped once stays dropped when a later attempt is retried.
    bench.fake.script(
        &url(ONE),
        vec![
            too_large(),
            Step::Answer(Err(SendError::Retryable {
                reason: Reason::Connect,
                retry_after: None,
            })),
        ],
    );
    notices
        .send(with_picture(notice(NoticePhase::Start, 3, 3_000)))
        .await
        .unwrap();
    until("the third delivery", || finished(&bench, 3)).await;
    let sent = bench.fake.sent(&url(ONE));
    assert_eq!(sent.len(), 6);
    assert!(sent[3].image.is_some());
    assert!(sent[4].image.is_none() && sent[5].image.is_none());
    let d = &bench.deliveries()[2];
    assert_eq!(
        (d.state, d.attempts, d.picture.as_str()),
        (DeliveryState::Delivered, 3, "dropped")
    );
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_rule_sends_each_admitted_incident_to_both_channels() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.channel(TWO);
    bench.rule_to(RULE_ONE, &[ONE, TWO], 60_000_000);
    bench.fake.script(
        &url(ONE),
        vec![Step::Answer(Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        }))],
    );
    let delivery = bench.delivery();
    let notices = delivery.notices();
    for (phase, incident, start_us) in [
        (NoticePhase::Start, 1, 1_000),
        (NoticePhase::End, 1, 1_000),
        (NoticePhase::Start, 2, 2_000),
        (NoticePhase::End, 2, 2_000),
        (NoticePhase::Start, 3, 61_000_000),
    ] {
        notices
            .send(notice(phase, incident, start_us))
            .await
            .unwrap();
    }
    // Incident 3 is outside the cooldown, so its delivery also confirms that incident 2 was already checked.
    until("both channels' deliveries", || finished(&bench, 6)).await;
    let rows = bench.deliveries();
    for (channel, first_attempts) in [(ONE, 2), (TWO, 1)] {
        let rows: Vec<_> = rows
            .iter()
            .filter(|d| d.channel_id.as_str() == channel)
            .collect();
        assert_eq!(rows.len(), 3);
        for (row, (phase, incident, attempts)) in
            rows.iter()
                .zip([("start", 1, first_attempts), ("end", 1, 1), ("start", 3, 1)])
        {
            assert_eq!(row.phase, phase);
            assert_eq!(
                row.incident_id.as_str(),
                uuid::Uuid::from_u128(incident).to_string()
            );
            assert_eq!(row.state, DeliveryState::Delivered);
            assert_eq!(row.attempts, attempts);
        }
        assert_eq!(
            bench.fake.sent(&url(channel)).len(),
            2 + first_attempts as usize
        );
    }
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_channel_does_not_hold_up_another() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.channel(TWO);
    bench.rule_to(RULE_ONE, &[ONE, TWO], 0);
    bench
        .fake
        .otherwise(&url(ONE), Step::Slow(Duration::from_secs(5)));
    let delivery = bench.delivery();
    let notices = delivery.notices();
    notices
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    // Both of the second channel's deliveries finish while the first channel is still on its first.
    until("the fast channel", || {
        bench
            .deliveries()
            .iter()
            .filter(|d| d.channel_id.as_str() == TWO && d.state == DeliveryState::Delivered)
            .count()
            == 2
    })
    .await;
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1);
    assert!(
        bench
            .deliveries()
            .iter()
            .filter(|d| d.channel_id.as_str() == ONE)
            .all(|d| d.state == DeliveryState::Pending)
    );
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_in_flight_at_a_stop_is_sent_again_at_the_next_start() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    bench
        .fake
        .script(&url(ONE), vec![Step::Slow(Duration::from_secs(60))]);
    let first = bench.delivery();
    first
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the first attempt", || {
        bench.fake.sent(&url(ONE)).len() == 1
    })
    .await;
    first.stop();
    drop(first);
    assert_eq!(bench.deliveries()[0].state, DeliveryState::Pending);
    // The next start finds the pending delivery and sends it, without a new notice.
    let second = bench.delivery();
    until("the delivery", || finished(&bench, 1)).await;
    let sent = bench.fake.sent(&url(ONE));
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].id, sent[1].id);
    assert_eq!(bench.deliveries()[0].state, DeliveryState::Delivered);
    second.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_rule_sends_no_end_and_a_removed_channel_fails_its_queue() {
    let mut bench = Bench::new();
    // A retry waits long enough for the channel to be removed in between.
    bench.policy.first_retry_us = 1_000_000;
    bench.policy.max_retry_us = 1_000_000;
    let channel = bench.channel(ONE);
    let rule = bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    let notices = delivery.notices();
    notices
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the start", || finished(&bench, 1)).await;
    bench
        .control()
        .authorized(Credential::Owner, "local", |a| {
            a.delete_rule(&id(RULE_ONE), Condition::Match(rule))
        })
        .unwrap();
    notices
        .send(notice(NoticePhase::End, 1, 1_000))
        .await
        .unwrap();
    until("the end notice", || delivery.received() == 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(bench.deliveries().len(), 1, "no end for a removed rule");

    // A delivery waiting for its retry when its channel is removed fails with `channel_removed`.
    let rule = bench.rule(RULE_TWO, ONE, 0);
    bench.fake.otherwise(
        &url(ONE),
        Step::Answer(Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        })),
    );
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    until("the first attempt", || {
        bench.fake.sent(&url(ONE)).len() == 2
    })
    .await;
    bench
        .control()
        .authorized(Credential::Owner, "local", |a| {
            a.delete_rule(&id(RULE_TWO), Condition::Match(rule))?;
            a.delete_channel(&id(ONE), Condition::Match(channel))
        })
        .unwrap();
    until("the failure", || finished(&bench, 2)).await;
    let d = &bench.deliveries()[1];
    assert_eq!(
        (d.state, d.error.as_deref()),
        (DeliveryState::Failed, Some("channel_removed"))
    );
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 2);
    delivery.stop();
}

/// A channel removed while its task waits to retry. The task wakes at once, its delivery fails as
/// `channel_removed`, and the task ends with its sender now, not at the retry or after an idle wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_removed_during_a_retry_wait_lets_its_sender_go_at_once() {
    let mut bench = Bench::new();
    bench.policy.first_retry_us = 30_000_000;
    bench.policy.max_retry_us = 30_000_000;
    bench.policy.idle_after = Duration::from_secs(30);
    let channel = bench.channel(ONE);
    let rule = bench.rule(RULE_ONE, ONE, 0);
    bench.fake.otherwise(
        &url(ONE),
        Step::Answer(Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        })),
    );
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    // The first attempt's outcome is saved, so the task is in its wait for the retry.
    until("the retry to be saved", || {
        bench.deliveries().first().is_some_and(|d| {
            d.state == DeliveryState::Pending && d.attempts == 1 && d.next_attempt_us.is_some()
        })
    })
    .await;
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1);
    let live = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(live(&bench.fake.live), 1);
    remove(&bench, &delivery, (RULE_ONE, rule), (ONE, channel)).await;
    let removed_at = std::time::Instant::now();
    until("the task to end", || workers(&delivery) == 0).await;
    until("the sender to go", || live(&bench.fake.live) == 0).await;
    assert!(removed_at.elapsed() < Duration::from_secs(5));
    let d = &bench.deliveries()[0];
    assert_eq!(
        (d.state, d.error.as_deref()),
        (DeliveryState::Failed, Some("channel_removed"))
    );
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1);
    delivery.stop();
}

/// Removes `rule`, then `channel`, as the API does: the channel's removal guard is taken before the commit and told
/// once the removal is committed.
async fn remove(bench: &Bench, delivery: &Delivery, rule: (&str, u64), channel: (&str, u64)) {
    let guard = delivery.removal_hook()(id(channel.0)).await;
    let dir = bench.dir.path().to_owned();
    let (rule, channel) = ((id(rule.0), rule.1), (id(channel.0), channel.1));
    tokio::task::spawn_blocking(move || {
        Control::open(&dir)
            .unwrap()
            .authorized(Credential::Owner, "local", |a| {
                a.delete_rule(&rule.0, Condition::Match(rule.1))?;
                a.delete_channel(&channel.0, Condition::Match(channel.1))
            })
            .unwrap();
    })
    .await
    .unwrap();
    guard.removed();
}

fn count(n: &std::sync::atomic::AtomicUsize) -> usize {
    n.load(std::sync::atomic::Ordering::SeqCst)
}

/// First order: the delivery's last checks pass, then the channel's removal begins before the
/// request starts. The removal waits for the gate, the request gives way to it, and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_that_begins_after_the_last_checks_lets_no_request_start() {
    let mut bench = Bench::new();
    bench.policy.idle_after = Duration::from_secs(30);
    let channel = bench.channel(ONE);
    let rule = bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    let (reached, at_pause) = tokio::sync::oneshot::channel();
    let (go, going) = tokio::sync::oneshot::channel();
    *delivery.inner.pause.lock().unwrap() = Some(super::Pause { reached, go: going });
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    at_pause.await.unwrap();
    let removing = {
        let (bench_dir, delivery) = (bench.dir.path().to_owned(), delivery.clone());
        tokio::spawn(async move {
            let guard = delivery.removal_hook()(id(ONE)).await;
            tokio::task::spawn_blocking(move || {
                Control::open(&bench_dir)
                    .unwrap()
                    .authorized(Credential::Owner, "local", |a| {
                        a.delete_rule(&id(RULE_ONE), Condition::Match(rule))?;
                        a.delete_channel(&id(ONE), Condition::Match(channel))
                    })
                    .unwrap();
            })
            .await
            .unwrap();
            guard.removed();
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!removing.is_finished(), "the removal waits for the gate");
    go.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), removing)
        .await
        .unwrap()
        .unwrap();
    until("the task to end", || workers(&delivery) == 0).await;
    until("the sender to go", || count(&bench.fake.live) == 0).await;
    assert!(bench.fake.sent(&url(ONE)).is_empty(), "no request started");
    let d = &bench.deliveries()[0];
    assert_eq!(
        (d.state, d.error.as_deref(), d.attempts),
        (DeliveryState::Failed, Some("channel_removed"), 0)
    );
    delivery.stop();
}

/// Second order: the channel is removed while its request waits for the receiver. The request
/// is dropped when the removal commits, the sender goes, and nothing is sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_during_a_request_drops_it_and_sends_nothing_more() {
    let mut bench = Bench::new();
    bench.policy.idle_after = Duration::from_secs(30);
    bench.policy.send_timeout = Duration::from_secs(60);
    let channel = bench.channel(ONE);
    let rule = bench.rule(RULE_ONE, ONE, 0);
    bench
        .fake
        .otherwise(&url(ONE), Step::Slow(Duration::from_secs(60)));
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the request to be in flight", || {
        count(&bench.fake.in_flight) == 1
    })
    .await;
    let started = std::time::Instant::now();
    remove(&bench, &delivery, (RULE_ONE, rule), (ONE, channel)).await;
    until("the request to be dropped", || {
        count(&bench.fake.in_flight) == 0
    })
    .await;
    until("the task to end", || workers(&delivery) == 0).await;
    until("the sender to go", || count(&bench.fake.live) == 0).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1, "nothing is sent again");
    let d = &bench.deliveries()[0];
    assert_eq!(
        (d.state, d.error.as_deref()),
        (DeliveryState::Failed, Some("channel_removed"))
    );
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_channel_test_sends_one_attempt_and_queues_nothing() {
    let bench = Bench::new();
    bench.channel(ONE);
    let delivery = bench.delivery();
    let test = delivery.test_hook();
    let run = test(id(ONE)).await.unwrap();
    assert!(run.attempted);
    let result = run.result;
    assert!(result.delivered);
    assert_eq!(result.status, Some(200));
    let sent = bench.fake.sent(&url(ONE));
    assert_eq!(sent.len(), 1);
    assert!(sent[0].id.starts_with("test-"));
    assert!(sent[0].link.is_none() && sent[0].image.is_none());

    bench.fake.script(
        &url(ONE),
        vec![Step::Answer(Err(SendError::Retryable {
            reason: Reason::Status(503),
            retry_after: None,
        }))],
    );
    let run = test(id(ONE)).await.unwrap();
    // A send that the receiver refused was still attempted: its key keeps the outcome.
    assert!(run.attempted);
    let result = run.result;
    assert!(!result.delivered);
    assert_eq!(
        (result.status, result.error.as_deref()),
        (Some(503), Some("status"))
    );
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 2, "a test is not retried");
    assert!(bench.deliveries().is_empty());
    assert!(matches!(
        test(id(TWO)).await,
        Err(sw_control::Error::Rule("not_found"))
    ));
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_receiver_cancels_the_waiting_work_and_a_rename_keeps_it() {
    let mut bench = Bench::new();
    // A retry waits long enough for the edit to land in between.
    bench.policy.first_retry_us = 1_000_000;
    bench.policy.max_retry_us = 1_000_000;
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let fail_once = || {
        vec![Step::Answer(Err(SendError::Retryable {
            reason: Reason::Status(503),
            retry_after: None,
        }))]
    };
    let elsewhere = "http://127.0.0.1:9/elsewhere";
    let delivery = bench.delivery();
    let notices = delivery.notices();

    // A rename waits out the retry and delivers to the same receiver.
    bench.fake.script(&url(ONE), fail_once());
    notices
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the first attempt", || {
        bench.fake.sent(&url(ONE)).len() == 1
    })
    .await;
    bench.edit(ONE, None);
    until("the delivery", || finished(&bench, 1)).await;
    assert_eq!(bench.deliveries()[0].state, DeliveryState::Delivered);
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 2);

    // A new receiver: the waiting delivery is cancelled and never reaches it.
    bench.fake.script(&url(ONE), fail_once());
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    until("the second attempt", || {
        bench.fake.sent(&url(ONE)).len() == 3
    })
    .await;
    bench.edit(ONE, Some(elsewhere));
    until("the cancellation", || finished(&bench, 2)).await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let d = &bench.deliveries()[1];
    assert_eq!(
        (d.state, d.error.as_deref()),
        (DeliveryState::Failed, Some("receiver_changed"))
    );
    assert!(
        bench.fake.sent(elsewhere).is_empty(),
        "old work reached the new receiver"
    );

    // New work goes to the new receiver.
    notices
        .send(notice(NoticePhase::Start, 3, 3_000))
        .await
        .unwrap();
    until("the third delivery", || finished(&bench, 3)).await;
    assert_eq!(bench.fake.sent(elsewhere).len(), 1);
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_end_goes_only_after_its_start_was_delivered_to_the_same_receiver() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.channel(TWO);
    let rule = bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    let notices = delivery.notices();
    let phases =
        |url: &str| -> Vec<String> { bench.fake.sent(url).iter().map(|n| n.id.clone()).collect() };
    let incident = |n: u128| uuid::Uuid::from_u128(n).to_string();

    // A Start the receiver refuses: its End is not sent, and says why.
    bench.fake.script(
        &url(ONE),
        vec![Step::Answer(Err(SendError::Permanent {
            reason: Reason::Status(401),
        }))],
    );
    notices
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    notices
        .send(notice(NoticePhase::End, 1, 1_000))
        .await
        .unwrap();
    until("both", || finished(&bench, 2)).await;
    let items = bench.deliveries();
    assert_eq!(items[1].phase, "end");
    assert_eq!(
        (items[1].state, items[1].error.as_deref()),
        (DeliveryState::Failed, Some("start_not_delivered"))
    );
    assert_eq!(phases(&url(ONE)), [format!("{}-start", incident(1))]);

    // An End queued while its Start is still being retried waits for it.
    bench.fake.script(
        &url(ONE),
        vec![Step::Answer(Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        }))],
    );
    notices
        .send(notice(NoticePhase::Start, 2, 2_000))
        .await
        .unwrap();
    notices
        .send(notice(NoticePhase::End, 2, 2_000))
        .await
        .unwrap();
    until("both", || finished(&bench, 4)).await;
    assert_eq!(
        phases(&url(ONE))[1..],
        [
            format!("{}-start", incident(2)),
            format!("{}-start", incident(2)),
            format!("{}-end", incident(2))
        ]
    );

    // The rule moved to another channel between Start and End: the End goes nowhere.
    notices
        .send(notice(NoticePhase::Start, 3, 3_000))
        .await
        .unwrap();
    until("the start", || finished(&bench, 5)).await;
    let mut moved: NotificationRule = serde_json::from_value(serde_json::json!({
        "name": "Anyone", "enabled": true, "channel_ids": [TWO], "send_end": true, "cameras": [], "classes": [],
        "zones": [], "kinds": [], "cooldown_us": 0,
    }))
    .unwrap();
    moved.name = "Moved".into();
    bench
        .control()
        .authorized(Credential::Owner, "local", |a| {
            a.put_rule(&id(RULE_ONE), Condition::Match(rule), moved)
        })
        .unwrap();
    notices
        .send(notice(NoticePhase::End, 3, 3_000))
        .await
        .unwrap();
    until("the end notice", || delivery.received() == 6).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        bench.fake.sent(&url(TWO)).is_empty(),
        "the End went to the new channel"
    );
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stuck_channel_filling_its_share_does_not_keep_another_from_the_queue() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.channel(TWO);
    bench.rule(RULE_ONE, ONE, 0);
    bench.rule(RULE_TWO, TWO, 0);
    bench
        .fake
        .otherwise(&url(ONE), Step::Slow(Duration::from_secs(60)));
    let delivery = bench.delivery();
    let notices = delivery.notices();
    let count = sw_control::notifications::MAX_CHANNEL_PENDING as u128 + 10;
    for n in 1..=count {
        notices
            .send(notice(NoticePhase::Start, n, n as i64 * 1_000))
            .await
            .unwrap();
    }
    until("every notice", || delivery.received() == count as u64).await;
    until("the healthy channel's deliveries", || {
        bench
            .deliveries()
            .iter()
            .filter(|d| d.channel_id.as_str() == TWO && d.state == DeliveryState::Delivered)
            .count()
            == count as usize
    })
    .await;
    let full = bench
        .deliveries()
        .iter()
        .filter(|d| d.channel_id.as_str() == ONE && d.error.as_deref() == Some("queue_full"))
        .count();
    assert_eq!(full, 10);
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_resend_without_a_picture_keeps_to_the_attempt_bound() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let retry = || {
        Step::Answer(Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        }))
    };
    // Two retryable failures, then the third and last attempt refuses the picture.
    bench.fake.script(
        &url(ONE),
        vec![
            retry(),
            retry(),
            Step::Answer(Err(SendError::Permanent {
                reason: Reason::TooLarge,
            })),
        ],
    );
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(with_picture(notice(NoticePhase::Start, 1, 1_000)))
        .await
        .unwrap();
    until("the failure", || finished(&bench, 1)).await;
    let d = &bench.deliveries()[0];
    assert_eq!(
        (d.state, d.attempts, d.error.as_deref()),
        (DeliveryState::Failed, 3, Some("too_large"))
    );
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 3, "no fourth send");
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outcome_that_could_not_be_saved_is_saved_before_any_new_send() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    // Outcomes cannot be saved for a while.
    let blocker = rusqlite::Connection::open(bench.dir.path().join("config.db")).unwrap();
    blocker
        .execute_batch(
            "CREATE TRIGGER block_outcomes BEFORE UPDATE ON control_deliveries BEGIN SELECT RAISE(ABORT,'blocked'); END;",
        )
        .unwrap();
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the first send", || bench.fake.sent(&url(ONE)).len() == 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    blocker
        .execute_batch("DROP TRIGGER block_outcomes;")
        .unwrap();
    until("the delivery", || finished(&bench, 1)).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(
        bench.fake.sent(&url(ONE)).len(),
        1,
        "sent again before its outcome was saved"
    );
    assert_eq!(bench.deliveries()[0].state, DeliveryState::Delivered);
    delivery.stop();
}

#[test]
fn only_the_listed_failures_are_retried() {
    let p = Policy::default();
    let retryable = |reason| -> Result<Delivered, SendError> {
        Err(SendError::Retryable {
            reason,
            retry_after: None,
        })
    };
    for (reason, retried) in [
        (Reason::Connect, true),
        (Reason::Timeout, true),
        (Reason::Protocol, true),
        (Reason::Status(408), true),
        (Reason::Status(429), true),
        (Reason::Status(503), true),
        (Reason::Status(450), true),
        (Reason::Tls, false),
        (Reason::Auth, false),
    ] {
        let outcome = policy::outcome(&p, 1, 0, 0, &retryable(reason), Picture::None);
        assert_eq!(
            matches!(outcome, sw_control::notifications::Outcome::Retry { .. }),
            retried,
            "{reason:?}"
        );
    }
}

/// Rows in the delivery record, finished or not.
fn recorded(bench: &Bench) -> i64 {
    rusqlite::Connection::open(bench.dir.path().join("config.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM control_deliveries", [], |r| r.get(0))
        .unwrap()
}

/// Records a Start that finished eight days ago and whose End is decided.
/// A Start that failed eight days ago. `ended`: its End came (its hold is let go), so its age alone governs it;
/// otherwise its End is still to come, as for an incident open when the server stopped.
fn finish_a_week_ago(bench: &Bench, ended: bool) {
    let now = sw_control::now_us().unwrap();
    let c = bench.control();
    let seq = match c
        .queue_delivery(&sw_control::notifications::NewDelivery {
            rule_id: RULE_ONE,
            channel_id: ONE,
            incident_id: "00000000-0000-4000-8000-000000000b01",
            phase: "start",
            created_us: now - 9 * 86_400_000_000,
            notification: "{\"title\":\"t\"}",
            image: None,
        })
        .unwrap()
    {
        Admission::Queued(seq) => seq,
        Admission::Refused(reason) => panic!("refused: {reason}"),
    };
    if ended {
        c.release_open_starts().unwrap();
    }
    let mut c = c;
    c.record_delivery(
        seq,
        1,
        now - 8 * 86_400_000_000,
        &Outcome::Failed {
            status: None,
            error: "connect".into(),
        },
        None,
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_record_is_pruned_at_the_start_and_then_on_a_timer() {
    let mut bench = Bench::new();
    bench.policy.prune_every = Duration::from_millis(200);
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    // Held for an End that will never come: the matcher starts empty, so starting lets it go, and it is pruned.
    finish_a_week_ago(&bench, false);
    assert_eq!(recorded(&bench), 1);
    let delivery = bench.delivery();
    assert_eq!(recorded(&bench), 0, "pruned at the start");
    finish_a_week_ago(&bench, true);
    assert_eq!(recorded(&bench), 1);
    until("the timed prune", || recorded(&bench) == 0).await;
    delivery.stop();
}

fn workers(delivery: &Delivery) -> usize {
    delivery.inner.lock_workers().len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tasks_of_short_lived_channels_end_when_they_are_idle_or_removed() {
    let bench = Bench::new();
    let delivery = bench.delivery();
    let notices = delivery.notices();
    let t = 1_000_000_000_000;
    for round in 0..4u128 {
        let ids: Vec<(String, String)> = (0..10u128)
            .map(|n| {
                let k = round * 10 + n;
                (
                    format!("00000000-0000-4000-8000-{:012x}", 0xe100 + k),
                    format!("00000000-0000-4000-8000-{:012x}", 0xf100 + k),
                )
            })
            .collect();
        let versions: Vec<(u64, u64)> = ids
            .iter()
            .map(|(channel, rule)| (bench.channel(channel), bench.rule(rule, channel, 0)))
            .collect();
        notices
            .send(notice(NoticePhase::Start, round + 1, t))
            .await
            .unwrap();
        until("one delivery per channel", || {
            let items = bench.deliveries();
            items.len() == 10 * (round as usize + 1)
                && items.iter().all(|d| d.state == DeliveryState::Delivered)
        })
        .await;
        // The channels go: their rules first, then them.
        let mut c = bench.control();
        for ((channel, rule), (channel_version, rule_version)) in ids.iter().zip(versions) {
            c.authorized(Credential::Owner, "local", |a| {
                a.delete_rule(&id(rule), Condition::Match(rule_version))?;
                a.delete_channel(&id(channel), Condition::Match(channel_version))
            })
            .unwrap();
        }
        until("every channel's task to end", || workers(&delivery) == 0).await;
    }
    let count = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(count(&bench.fake.made), 40, "one sender per channel");
    assert_eq!(count(&bench.fake.live), 0, "no sender is kept");
    delivery.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_queued_while_its_channel_task_ends_is_still_sent() {
    let mut bench = Bench::new();
    // The task ends the moment its queue is empty, so each new delivery meets one ending or just gone.
    bench.policy.idle_after = Duration::ZERO;
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    let notices = delivery.notices();
    let t = 1_000_000_000_000;
    for n in 1..=40u128 {
        notices
            .send(notice(NoticePhase::Start, n, t + n as i64))
            .await
            .unwrap();
        if n % 4 == 0 {
            until("the deliveries so far", || finished(&bench, n as usize)).await;
        }
    }
    until("all forty", || finished(&bench, 40)).await;
    assert!(
        bench
            .deliveries()
            .iter()
            .all(|d| d.state == DeliveryState::Delivered && d.attempts == 1)
    );
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 40, "each sent once");
    until("the task to end", || workers(&delivery) == 0).await;
    delivery.stop();
}

/// The race a stress test cannot hit at will: a delivery queued, and its wake given to the old task, just before that
/// task leaves the map. Leaving reads the queue again and starts a new task for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_that_ends_with_a_delivery_just_queued_hands_it_to_a_new_one() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    // The ending task, as the map holds it, and its wake-up already given.
    let wake = Arc::new(Notify::new());
    delivery.inner.lock_workers().insert(
        ONE.to_owned(),
        Worker {
            wake: wake.clone(),
            task: tokio::spawn(async {}),
        },
    );
    let now = sw_control::now_us().unwrap();
    let queued = bench
        .control()
        .queue_delivery(&sw_control::notifications::NewDelivery {
            rule_id: RULE_ONE,
            channel_id: ONE,
            incident_id: "00000000-0000-4000-8000-000000000b01",
            phase: "start",
            created_us: now,
            notification: &send::store(&sw_rules::notification(
                &notice(NoticePhase::Start, 1, now),
                &url::Url::parse("https://server.example.test/").unwrap(),
            ))
            .0,
            image: None,
        })
        .unwrap();
    assert!(matches!(queued, Admission::Queued(_)));
    delivery.inner.wake(ONE);
    delivery.inner.retire(ONE, &wake).await;
    until("the delivery", || finished(&bench, 1)).await;
    assert_eq!(bench.deliveries()[0].state, DeliveryState::Delivered);
    delivery.stop();
}

/// Receiver A holds its answer to a request with a picture, the channel is pointed at B, then A
/// refuses the picture as too large. The delivery was cancelled by the edit, so A gets no second request without the
/// picture, and B gets nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_cancelled_mid_request_sends_nothing_more() {
    let bench = Bench::new();
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    bench.fake.script(
        &url(ONE),
        vec![Step::Later(
            Duration::from_millis(600),
            Err(SendError::Permanent {
                reason: Reason::TooLarge,
            }),
        )],
    );
    let elsewhere = "http://127.0.0.1:9/elsewhere";
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(with_picture(notice(NoticePhase::Start, 1, 1_000)))
        .await
        .unwrap();
    until("the request with the picture", || {
        bench.fake.sent(&url(ONE)).len() == 1
    })
    .await;
    bench.edit(ONE, Some(elsewhere));
    until("the cancellation", || finished(&bench, 1)).await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1, "a second request to A");
    assert!(bench.fake.sent(elsewhere).is_empty());
    let d = &bench.deliveries()[0];
    assert_eq!(
        (d.state, d.error.as_deref()),
        (DeliveryState::Failed, Some("receiver_changed"))
    );
    delivery.stop();
}

/// Deliveries of one channel go through the sender made for the first of them, until the channel's settings change.
#[tokio::test(flavor = "multi_thread")]
async fn a_channels_sender_is_made_once_for_its_settings() {
    let mut bench = Bench::new();
    bench.policy.idle_after = Duration::from_secs(30);
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let delivery = bench.delivery();
    let t = sw_control::now_us().unwrap();
    for (n, made) in [(1, 1), (2, 1), (3, 2)] {
        if n == 3 {
            bench.edit(ONE, Some(&url(TWO)));
        }
        delivery
            .notices()
            .send(notice(NoticePhase::Start, n, t + n as i64))
            .await
            .unwrap();
        until("the delivery", || {
            let items = bench.deliveries();
            items.len() == n as usize && items.iter().all(|d| d.state == DeliveryState::Delivered)
        })
        .await;
        assert_eq!(count(&bench.fake.made), made, "after {n} deliveries");
    }
    assert_eq!(bench.fake.sent(&url(TWO)).len(), 1);
    delivery.stop();
}

/// A due delivery that passes its age limit while its sender is being made is not sent: the limits are checked
/// immediately before the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_that_ages_out_while_its_sender_is_made_is_not_sent() {
    let mut bench = Bench::new();
    bench.policy.expiry_us = 300_000;
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    *bench.fake.connect_delay.lock().unwrap() = Duration::from_millis(600);
    let delivery = bench.delivery();
    let now = sw_control::now_us().unwrap();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, now))
        .await
        .unwrap();
    until("the delivery to finish", || finished(&bench, 1)).await;
    let d = &bench.deliveries()[0];
    assert_eq!(
        (d.state, d.error.as_deref()),
        (DeliveryState::Failed, Some("expired"))
    );
    assert!(bench.fake.sent(&url(ONE)).is_empty(), "sent past its age");
    delivery.stop();
}

/// Configures `CAMERA` (no streams) so it can be removed; returns its version.
fn add_camera(bench: &Bench) -> u64 {
    bench
        .control()
        .authorized(Credential::Owner, "local", |a| {
            let item = a.put_resource(
                sw_control::ResourceKind::Camera,
                &id(CAMERA),
                Condition::Create,
                serde_json::json!({"name":"Driveway","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
            )?;
            Ok(u64::from(item.version))
        })
        .unwrap()
}

/// Removes `CAMERA` as POST /cameras/{id}/remove does: every channel's gate is taken before the commit and let go
/// after it.
async fn remove_camera(bench: &Bench, delivery: &Delivery, version: u64) {
    let guard = delivery.camera_removal_hook()().await;
    let dir = bench.dir.path().to_owned();
    tokio::task::spawn_blocking(move || {
        Control::open(&dir)
            .unwrap()
            .authorized(Credential::Owner, "local", |a| {
                a.remove_camera(
                    &id(CAMERA),
                    Condition::Match(version),
                    None,
                    sw_serve::removal::footage_left(&[])?,
                )
            })
            .unwrap();
    })
    .await
    .unwrap();
    guard.removed();
}

/// The handoff, first order: a request is paused after its last checks when the camera's
/// removal begins. The removal waits for the gate, the request gives way to it, the removal deletes the delivery,
/// and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_paused_after_its_last_checks_gives_way_to_a_camera_removal_and_sends_nothing() {
    let mut bench = Bench::new();
    bench.policy.idle_after = Duration::from_secs(30);
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    let version = add_camera(&bench);
    let delivery = bench.delivery();
    let (reached, at_pause) = tokio::sync::oneshot::channel();
    let (go, going) = tokio::sync::oneshot::channel();
    *delivery.inner.pause.lock().unwrap() = Some(super::Pause { reached, go: going });
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    at_pause.await.unwrap();
    assert_eq!(bench.deliveries().len(), 1);
    let removing = {
        let delivery = delivery.clone();
        let dir = bench.dir.path().to_owned();
        tokio::spawn(async move {
            let guard = delivery.camera_removal_hook()().await;
            tokio::task::spawn_blocking(move || {
                Control::open(&dir)
                    .unwrap()
                    .authorized(Credential::Owner, "local", |a| {
                        a.remove_camera(
                            &id(CAMERA),
                            Condition::Match(version),
                            None,
                            sw_serve::removal::footage_left(&[])?,
                        )
                    })
                    .unwrap();
            })
            .await
            .unwrap();
            guard.removed();
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!removing.is_finished(), "the removal waits for the gate");
    go.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), removing)
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(bench.fake.sent(&url(ONE)).is_empty(), "no request started");
    assert!(
        bench.deliveries().is_empty(),
        "the removal deleted the camera's delivery"
    );
    delivery.stop();
}

/// The handoff, second order: a request already started when the camera's removal commits
/// may finish, and its outcome writes no row back; the removal does not wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_in_flight_when_a_camera_is_removed_finishes_and_its_outcome_writes_no_row() {
    let mut bench = Bench::new();
    bench.policy.idle_after = Duration::from_secs(30);
    bench.channel(ONE);
    bench.rule(RULE_ONE, ONE, 0);
    bench
        .fake
        .otherwise(&url(ONE), Step::Slow(Duration::from_millis(1_500)));
    let version = add_camera(&bench);
    let delivery = bench.delivery();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000))
        .await
        .unwrap();
    until("the request to start", || {
        bench.fake.sent(&url(ONE)).len() == 1
    })
    .await;
    let started = std::time::Instant::now();
    remove_camera(&bench, &delivery, version).await;
    assert!(
        started.elapsed() < Duration::from_millis(1_000),
        "the removal does not wait for a request in flight"
    );
    assert!(bench.deliveries().is_empty());
    // The request finishes; its outcome finds no row, and nothing is written back or sent again.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert!(bench.deliveries().is_empty(), "{:?}", bench.deliveries());
    assert_eq!(bench.fake.sent(&url(ONE)).len(), 1);
    delivery.stop();
}

#[tokio::test]
async fn apple_rules_apply_cooldown_and_share_a_signed_fixture_relay_delivery() {
    apple_relay_fixture(Relay::Sends).await;
}

#[tokio::test]
async fn apple_revocation_before_handoff_sends_nothing() {
    apple_relay_fixture(Relay::Revoked).await;
}

/// The relay refuses it because the server has no Spywake+: said once, never tried again, the phone stays registered, and
/// the channel gets its own.
#[tokio::test]
async fn an_apple_alert_without_plus_is_let_go_and_everything_else_goes_on() {
    apple_relay_fixture(Relay::NeedsPlus).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Relay {
    Sends,
    /// Never asked: the device is revoked before that.
    Revoked,
    NeedsPlus,
}

async fn apple_relay_fixture(case: Relay) {
    use axum::{Json, Router, routing::post};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    use sw_api::{Delivery as TokenDelivery, Redeem, RegisterApplePush};
    use sw_control::apple_push::{Environment, Keys};

    let bench = Bench::new();
    let mut control = bench.control();
    let (code, _) = control.authorized(Credential::Owner, "fixture", |a| {
        a.put_resource(
            sw_control::ResourceKind::Camera, &id(CAMERA), Condition::Create,
            json!({"name":"Driveway","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}}),
        )?;
        a.bootstrap()
    }).unwrap();
    let device = control
        .redeem(
            Redeem {
                code,
                name: "Apple fixture".into(),
                delivery: TokenDelivery::Bearer,
            },
            sw_control::Receipt {
                key: &id(ONE),
                method: "POST",
                target: "/v0/pairings/redeem",
                content_type: "application/json",
                body: b"fixture",
            },
            "fixture",
        )
        .unwrap()
        .response;
    let keys = Keys::open(bench.dir.path()).unwrap();
    let mut public = [0; 32];
    public[0] = 9; // X25519 base point, used only as a synthetic public key.
    let registration = control
        .authorized(
            Credential::Token {
                value: device.token.as_ref().unwrap().expose(),
                cookie: false,
            },
            "fixture",
            |a| {
                a.register_apple(
                    &keys,
                    Environment::Development,
                    RegisterApplePush {
                        token: "0123456789abcdef".repeat(4).into(),
                        topic: "com.spywake.app".into(),
                        key_id: id(TWO),
                        public_key: STANDARD.encode(public),
                    },
                    true,
                )
            },
        )
        .unwrap();

    bench.channel(ONE);
    // The first rule also sends to a channel; its switch and the Apple devices' are separate.
    let put = |rule: &str, condition, channel_end: bool, apple_end: bool| {
        let channels = if rule == RULE_ONE { vec![ONE] } else { vec![] };
        bench
            .control()
            .authorized(Credential::Owner, "fixture", |a| {
                a.put_rule(&id(rule), condition, serde_json::from_value(json!({
                "name": "Apple fixture",
                "enabled": true,
                "channel_ids": channels,
                "send_end": channel_end,
                "apple_devices": {"account_ids": [device.item.value.user_id], "send_end": apple_end},
                "cooldown_us": 60_000_000,
            })).unwrap())
            })
            .unwrap();
    };
    for rule in [RULE_ONE, RULE_TWO] {
        put(rule, Condition::Create, false, true);
    }
    let channel_sent = || -> Vec<String> {
        let sent = bench.fake.sent(&url(ONE));
        sent.iter().map(|n| n.id.clone()).collect()
    };
    let name = |n: u128, phase: &str| format!("{}-{phase}", uuid::Uuid::from_u128(n));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    assert_ne!(address.port(), 8765);
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    for (file, value) in [
        (
            "remote-access.json",
            json!({"id":"abcdefghij","name_service_url":format!("http://{address}/")}),
        ),
        ("names-install-key.json", json!(key.serialize_pem())),
    ] {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(bench.dir.path().join(file))
            .unwrap();
        file.write_all(value.to_string().as_bytes()).unwrap();
    }
    let (sent, mut received) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/v1/push",
        post(
            move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                let sent = sent.clone();
                async move {
                    assert!(headers.contains_key("x-sw-signature"));
                    sent.send(body).unwrap();
                    let status = match case {
                        Relay::NeedsPlus => axum::http::StatusCode::PAYMENT_REQUIRED,
                        _ => axum::http::StatusCode::OK,
                    };
                    (status, Json(json!({"outcome":"accepted"})))
                }
            },
        ),
    );
    let relay = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let delivery = bench.delivery();
    let notices = delivery.notices();
    if case == Relay::NeedsPlus {
        let told = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tell = told.clone();
        delivery.set_plus_refused(Arc::new(move || {
            tell.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        notices
            .send(notice(NoticePhase::Start, 1, sw_control::now_us().unwrap()))
            .await
            .unwrap();
        until("the channel's start", || finished(&bench, 1)).await;
        until("the refusal", || {
            told.load(std::sync::atomic::Ordering::SeqCst) == 1
        })
        .await;
        until("nothing left to send", || {
            control.apple_due_at().unwrap().is_none()
        })
        .await;
        assert!(received.try_recv().is_ok());
        assert!(received.try_recv().is_err());
        assert_eq!(channel_sent(), [name(1, "start")]);
        // The same registration as before, so nothing has to be done on the phone.
        let ticket =
            |delivery: &str| keys.picture_ticket(delivery, registration.generation.as_str());
        assert!(ticket("00000000-0000-4000-8000-000000000001").is_ok());
        delivery.stop();
        relay.abort();
        return;
    }
    if case == Relay::Revoked {
        let (reached, paused) = oneshot::channel();
        let (go, resume) = oneshot::channel();
        *delivery.inner.pause.lock().unwrap() = Some(Pause {
            reached,
            go: resume,
        });
        notices
            .send(notice(NoticePhase::Start, 1, sw_control::now_us().unwrap()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), paused)
            .await
            .unwrap()
            .unwrap();
        control
            .authorized(Credential::Owner, "fixture", |a| {
                a.revoke(sw_control::Collection::Devices, &device.item.id)
            })
            .unwrap();
        go.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(400), received.recv())
                .await
                .is_err()
        );
        assert_eq!(control.apple_due_at().unwrap(), None);
        delivery.stop();
        relay.abort();
        return;
    }
    let started = sw_control::now_us().unwrap();
    // The longest names, in four-byte characters, with a picture.
    let longest = |phase| {
        let mut n = with_picture(notice(phase, 1, started));
        n.camera_name = "\u{1f98a}".repeat(100);
        n.class_names = vec!["\u{1f98a}".repeat(100)];
        n
    };
    for item in [
        longest(NoticePhase::Start),
        notice(NoticePhase::Start, 2, started + 500_000),
        notice(NoticePhase::End, 2, started + 500_000),
        longest(NoticePhase::End),
    ] {
        notices.send(item).await.unwrap();
    }
    let receive = |body: Value| {
        assert_eq!(body["payload"]["alert"], "Camera event");
        assert_eq!(body["environment"], "development");
        let blob = STANDARD
            .decode(body["payload"]["blob"].as_str().unwrap())
            .unwrap();
        assert_eq!(blob[0], 1);
        assert_eq!(
            body["delivery_id"],
            uuid::Uuid::from_slice(&blob[25..41]).unwrap().to_string()
        );
        assert!(!body.to_string().contains("Driveway"));
        body["delivery_id"].clone()
    };
    let start = receive(
        tokio::time::timeout(Duration::from_secs(10), received.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let end = receive(
        tokio::time::timeout(Duration::from_secs(10), received.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert_ne!(start, end);
    for delivery in [&start, &end] {
        let delivery = delivery.as_str().unwrap();
        let ticket = keys
            .picture_ticket(delivery, registration.generation.as_str())
            .unwrap();
        let picture = control
            .apple_picture(|| Ok(&keys), delivery, &ticket, "fixture")
            .unwrap();
        assert_eq!(picture.snapshot, uuid::Uuid::from_u128(0xa1));
        assert!(!picture.subject);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), received.recv())
            .await
            .is_err()
    );
    // The Apple devices got the end, and the channel only the start.
    until("the channel's start", || finished(&bench, 1)).await;
    assert_eq!(channel_sent(), [name(1, "start")]);
    // The other way round: the channel gets both, and the Apple devices only the start.
    for rule in [RULE_ONE, RULE_TWO] {
        put(rule, Condition::Match(1), true, false);
    }
    for phase in [NoticePhase::Start, NoticePhase::End] {
        notices
            .send(notice(phase, 3, started + 120_000_000))
            .await
            .unwrap();
    }
    receive(
        tokio::time::timeout(Duration::from_secs(10), received.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    until("the channel's start and end", || finished(&bench, 3)).await;
    assert_eq!(channel_sent()[1..], [name(3, "start"), name(3, "end")]);
    assert!(
        tokio::time::timeout(Duration::from_millis(400), received.recv())
            .await
            .is_err()
    );
    // Its last channel taken off while the event runs: the start is let go although the rule still asks for the end.
    notices
        .send(notice(NoticePhase::Start, 4, started + 240_000_000))
        .await
        .unwrap();
    until("the channel's last start", || finished(&bench, 4)).await;
    assert_eq!(held(&bench), 1);
    bench
        .control()
        .authorized(Credential::Owner, "fixture", |a| {
            let mut rule = a
                .resource(sw_control::ResourceKind::NotificationRule, &id(RULE_ONE))?
                .value;
            rule["channel_ids"] = json!([]);
            a.put_rule(
                &id(RULE_ONE),
                Condition::Match(2),
                serde_json::from_value(rule).unwrap(),
            )
        })
        .unwrap();
    notices
        .send(notice(NoticePhase::End, 4, started + 240_000_000))
        .await
        .unwrap();
    until("the channel's last start is let go", || held(&bench) == 0).await;
    delivery.stop();
    relay.abort();
}

/// MQTT's picture goes out as a PNG, which Home Assistant's phone apps show; one that isn't readable WebP stays as it is.
#[test]
fn an_mqtt_picture_becomes_a_png() {
    use sw_vision::StillEncoder;
    let grey =
        sw_vision::Picture::from_nv12(1, 1, 32, 18, 32.0 / 18.0, vec![90; 576], vec![128; 288]);
    let still = sw_vision::WebpEncoder::new()
        .encode(&grey.unwrap(), 32, 80)
        .unwrap();
    let image = |bytes: Vec<u8>, media_type| {
        let mut n = send::test_notification(1);
        n.image = Some(sw_notify::Image {
            bytes: bytes.into(),
            media_type,
            width: 32,
            height: 18,
        });
        send::picture_as_png(&mut n);
        n.image.unwrap()
    };
    let png = image(still.bytes, sw_notify::ImageType::Webp);
    assert_eq!(png.media_type, sw_notify::ImageType::Png);
    assert!(png.bytes.starts_with(b"\x89PNG"));
    for media_type in [sw_notify::ImageType::Webp, sw_notify::ImageType::Jpeg] {
        let kept = image(b"unreadable".to_vec(), media_type);
        assert_eq!(
            (kept.media_type, &kept.bytes[..]),
            (media_type, &b"unreadable"[..])
        );
    }
}

/// The name the apps and the web give the server; without one, the name in its address, and never a number.
#[test]
fn emails_name_the_server_by_its_computer_or_its_address() {
    let name = |computer: Option<&str>, origin: &str| {
        send::server_name(computer.map(str::to_owned), &origin.parse().unwrap())
    };
    let named = "https://cameras.example:8443";
    assert_eq!(name(Some("Attic Mac"), named).as_deref(), Some("Attic Mac"));
    assert_eq!(name(None, named).as_deref(), Some("cameras.example"));
    assert_eq!(name(None, "https://192.0.2.7:8443"), None);
}
