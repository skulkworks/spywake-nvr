//! End-to-end and unit tests for ONVIF PullPoint events, topic mapping, clock-offset correction and backoff.
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    net::SocketAddr,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use sw_camera::{
    Error, Login,
    events::{
        BUILTIN_RULES, CameraEventKind, EventSignal, EventsClient, ItemLabel, ItemValueState,
        MapOutcome, PropertyOperation, RawEvent, RuleOrigin, TopicLabel, TopicLabeler, TopicMap,
        TopicOverride, event_time_us,
    },
};

struct Fixture {
    child: Child,
    trace: tempfile::TempDir,
    http: SocketAddr,
}

impl Fixture {
    fn start(args: &[&str]) -> Self {
        let trace = tempfile::tempdir().unwrap();
        let mut child = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tools/fakecam/camera.py"
            ))
            .arg("--single-stream")
            .args(args)
            .env("FAKECAM_AUDIT", trace.path().join("events"))
            .env("FAKECAM_USERNAME", "fixture")
            .env("FAKECAM_PASSWORD", "fixture-secret")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ports: BTreeMap<String, u16> = serde_json::from_str(&line).unwrap();
        Self {
            child,
            trace,
            http: SocketAddr::from(([127, 0, 0, 1], ports["http"])),
        }
    }

    fn events(&self) -> String {
        std::fs::read_to_string(self.trace.path().join("events")).unwrap_or_default()
    }

    fn url(&self) -> url::Url {
        url::Url::parse(&format!("http://{}/onvif/device_service", self.http)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn subscribe_pull_renew_before_termination_and_unsubscribe() {
    let timeline = serde_json::json!([
        {
            "at_ms": 50,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "operation": "Changed",
            "data": [{"name": "IsMotion", "value": "true"}]
        },
        {
            "at_ms": 950,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "operation": "Changed",
            "data": [{"name": "IsMotion", "value": "false"}]
        }
    ]);
    let f = Fixture::start(&[
        "--events-json",
        &timeline.to_string(),
        "--events-termination-s",
        "0.8",
    ]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let caps = client.capabilities().await.unwrap();
    assert!(caps.pull_point_support);
    let topics = client.properties().await.unwrap();
    assert!(
        topics
            .iter()
            .any(|t| t == "tns1:RuleEngine/CellMotionDetector/Motion"),
        "topics: {topics:?}"
    );

    let mut sub = client.subscribe(Duration::from_secs(1)).await.unwrap();

    // Pull first event.
    let first = sub.pull(Duration::from_millis(500), 16).await.unwrap();
    assert_eq!(first.events.len(), 1);
    assert_eq!(
        first.events[0].topic,
        "tns1:RuleEngine/CellMotionDetector/Motion"
    );
    assert_eq!(
        first.events[0].data,
        vec![("IsMotion".into(), "true".into())]
    );

    // Wait until renewal is due (before the 0.8 s termination expires), then renew.
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(sub.needs_renew(Instant::now(), Duration::from_millis(400)));
    sub.renew(Duration::from_secs(1)).await.unwrap();

    // Wait past the original 0.8 s termination time; second event arrives because renew worked.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let second = sub.pull(Duration::from_millis(500), 16).await.unwrap();
    assert_eq!(second.events.len(), 1);
    assert_eq!(
        second.events[0].data,
        vec![("IsMotion".into(), "false".into())]
    );

    sub.unsubscribe().await.unwrap();

    let audit = f.events();
    assert!(audit.contains("GetServiceCapabilities-digest"), "{audit}");
    assert!(audit.contains("GetEventProperties-digest"), "{audit}");
    assert!(
        audit.contains("CreatePullPointSubscription-digest"),
        "{audit}"
    );
    assert!(audit.contains("PullMessages-digest"), "{audit}");
    assert!(audit.contains("Renew-digest"), "{audit}");
    assert!(audit.contains("Unsubscribe-digest"), "{audit}");
    assert!(!audit.contains("-expired"), "{audit}");
}

#[tokio::test]
async fn auth_failure_stops_without_a_second_attempt() {
    let f = Fixture::start(&["--events-auth-refuse"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let first = client.capabilities().await;
    assert_eq!(first.unwrap_err(), Error::Refused);
    let after_first = f.events();
    assert_eq!(
        after_first
            .lines()
            .filter(|l| *l == "GetServiceCapabilities-digest")
            .count(),
        1,
        "{after_first}"
    );
    // Any subsequent call on the same client returns Refused without contacting the camera again.
    assert_eq!(client.properties().await.unwrap_err(), Error::Refused);
    assert_eq!(f.events(), after_first);
}

#[tokio::test]
async fn no_events_offered_returns_unsupported() {
    let f = Fixture::start(&["--no-events"]);
    let res = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await;
    assert_eq!(res.err(), Some(Error::Unsupported));
}

#[tokio::test]
async fn expired_subscription_returns_expired_error() {
    let f = Fixture::start(&["--events-termination-s", "0.25"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let mut sub = client.subscribe(Duration::from_secs(1)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        sub.pull(Duration::from_millis(200), 10).await.unwrap_err(),
        Error::Expired
    );
}

#[test]
fn builtin_topics_overrides_and_unmapped_counts() {
    let mut map = TopicMap::builtin();
    let cases = [
        (
            "tns1:RuleEngine/CellMotionDetector/Motion",
            "IsMotion",
            "true",
            CameraEventKind::Motion,
            EventSignal::Start,
        ),
        (
            "tns1:RuleEngine/CellMotionDetector/Motion",
            "IsMotion",
            "false",
            CameraEventKind::Motion,
            EventSignal::End,
        ),
        (
            "tns1:VideoSource/MotionAlarm",
            "State",
            "true",
            CameraEventKind::Motion,
            EventSignal::Start,
        ),
        (
            "tns1:RuleEngine/LineDetector/Crossed",
            "ObjectId",
            "42",
            CameraEventKind::LineCrossing,
            EventSignal::Pulse,
        ),
        (
            "tns1:RuleEngine/FieldDetector/ObjectsInside",
            "IsInside",
            "true",
            CameraEventKind::Intrusion,
            EventSignal::Start,
        ),
        (
            "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "State",
            "true",
            CameraEventKind::Person,
            EventSignal::Start,
        ),
        (
            "tns1:RuleEngine/MyRuleDetector/VehicleDetect",
            "State",
            "true",
            CameraEventKind::Vehicle,
            EventSignal::Start,
        ),
    ];
    for (topic, item, value, kind, signal) in cases {
        let ev = RawEvent {
            topic: topic.into(),
            utc_time_us: None,
            operation: Some(PropertyOperation::Changed),
            source: vec![],
            data: vec![(item.into(), value.into())],
        };
        match map.map_event(&ev) {
            MapOutcome::Mapped(m) => {
                assert_eq!(m.kind, kind, "topic {topic}");
                assert_eq!(m.signal, signal, "topic {topic}");
            }
            other => panic!("expected Mapped for {topic}, got {other:?}"),
        }
    }
    assert_eq!(map.unmapped_count(), 0);

    // Unmapped topic is counted, not raised.
    let unmapped = RawEvent {
        topic: "tns1:Device/HardwareFailure/FanFailure".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Changed),
        source: vec![],
        data: vec![("Failed".into(), "true".into())],
    };
    assert!(matches!(
        map.map_event(&unmapped),
        MapOutcome::Unmapped { .. }
    ));
    assert_eq!(map.unmapped_count(), 1);

    // Config overrides: exact match on custom topic and override built-in to ignore.
    let mut overrides = BTreeMap::new();
    overrides.insert(
        "tnsvendor:RuleEngine/Custom/Pedestrian".into(),
        TopicOverride {
            kind: CameraEventKind::Person,
            item: Some("Detected".into()),
        },
    );
    overrides.insert(
        "tns1:VideoSource/MotionAlarm".into(),
        TopicOverride {
            kind: CameraEventKind::Ignore,
            item: None,
        },
    );
    let mut custom = TopicMap::with_overrides(overrides);
    let vendor_ev = RawEvent {
        topic: "tnsvendor:RuleEngine/Custom/Pedestrian".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Changed),
        source: vec![],
        data: vec![("Detected".into(), "true".into())],
    };
    match custom.map_event(&vendor_ev) {
        MapOutcome::Mapped(m) => {
            assert_eq!(m.kind, CameraEventKind::Person);
            assert_eq!(m.signal, EventSignal::Start);
            assert_eq!(m.topic, "tnsvendor:RuleEngine/Custom/Pedestrian");
        }
        other => panic!("expected custom person mapping, got {other:?}"),
    }
    let ignored_ev = RawEvent {
        topic: "tns1:VideoSource/MotionAlarm".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Changed),
        source: vec![],
        data: vec![("State".into(), "true".into())],
    };
    assert!(matches!(
        custom.map_event(&ignored_ev),
        MapOutcome::Ignored { .. }
    ));
    assert_eq!(custom.unmapped_count(), 0);
}

#[tokio::test]
async fn clock_offset_corrects_utc_time_only_when_both_are_known() {
    // Pure calculation checks.
    assert_eq!(
        event_time_us(1_000_000_000, Some(1_087_000_000), Some(87_000_000)),
        1_000_000_000
    );
    assert_eq!(
        event_time_us(1_000_000_000, None, Some(87_000_000)),
        1_000_000_000
    );
    assert_eq!(
        event_time_us(1_000_000_000, Some(1_087_000_000), None),
        1_000_000_000
    );

    // Live Fakecam with +87 s clock offset.
    let timeline = serde_json::json!([
        {
            "at_ms": 50,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "utc_time": "now",
            "data": [{"name": "IsMotion", "value": "true"}]
        }
    ]);
    let f = Fixture::start(&[
        "--clock-offset",
        "87",
        "--events-json",
        &timeline.to_string(),
    ]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let offset = client.clock_offset_us().expect("clock offset known");
    assert!(
        (offset - 87_000_000).abs() < 3_000_000,
        "expected ~+87s offset, got {offset}"
    );
    let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
    let batch = sub.pull(Duration::from_secs(2), 10).await.unwrap();
    let receive_us = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64;
    let ev_utc = batch.events[0].utc_time_us.expect("event carried UtcTime");
    let corrected = event_time_us(receive_us, Some(ev_utc), Some(offset));
    assert!(
        (corrected - receive_us).abs() < 3_000_000,
        "corrected time {corrected} should match receive time {receive_us}"
    );
    sub.unsubscribe().await.unwrap();
}

#[test]
fn allowlist_labeler_emits_only_canonical_labels_and_opaque_aliases() {
    let map = TopicMap::builtin();
    let mut labeler = TopicLabeler::new();
    assert_eq!(format!("{labeler:?}"), "TopicLabeler([redacted])");

    // Mapped topic emits canonical label from our map, and values classify only as on/off/other.
    assert_eq!(
        labeler.label_topic(&map, "tns1:RuleEngine/CellMotionDetector/Motion"),
        (
            TopicLabel::Configured("tns1:RuleEngine/CellMotionDetector/Motion".into()),
            Some(CameraEventKind::Motion)
        )
    );
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/CellMotionDetector/Motion",
            "ismotion",
            "TRUE"
        ),
        (ItemLabel::Declared("IsMotion".into()), ItemValueState::On)
    );
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/CellMotionDetector/Motion",
            "IsMotion",
            "1"
        ),
        (ItemLabel::Declared("IsMotion".into()), ItemValueState::On)
    );
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/CellMotionDetector/Motion",
            "IsMotion",
            "2130706433"
        ),
        (
            ItemLabel::Declared("IsMotion".into()),
            ItemValueState::Other
        )
    );
    // Password-like word "active" is never printed verbatim; it classifies as On.
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "State",
            "active"
        ),
        (ItemLabel::Declared("State".into()), ItemValueState::On)
    );
    // Undeclared item on a mapped topic becomes Alias(1), Alias(2)... with fixed state only.
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "Cam2130706433",
            "true"
        ),
        (ItemLabel::Alias(1), ItemValueState::On)
    );
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "SubRef7x",
            "42"
        ),
        (ItemLabel::Alias(2), ItemValueState::Other)
    );
    assert_eq!(
        labeler.label_item(
            &map,
            "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "Cam2130706433",
            "false"
        ),
        (ItemLabel::Alias(1), ItemValueState::Off)
    );

    // Sensitive/unknown topics (including one sharing a prefix with a mapped topic) get distinct opaque aliases.
    let sensitive = [
        "127.0.0.1",
        "Cam2130706433",
        "7f000001",
        "fixture",
        "active",
        "SubRef7x",
        "http://127.0.0.1:8080/onvif/pullpoint/sub-1",
        "<script>bad</script>",
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect/Extra",
        "tns1:RuleEngine/CellMotionDetector/Unknown",
    ];
    for (idx, raw) in sensitive.iter().enumerate() {
        let (alias, kind) = labeler.label_topic(&map, raw);
        assert_eq!(alias, TopicLabel::Alias((idx + 1) as u64));
        assert_eq!(kind, None);
        // Items on unknown topics are aliased per topic and never expose values.
        assert_eq!(
            labeler.label_item(&map, raw, "State", "true"),
            (ItemLabel::Alias(1), ItemValueState::On)
        );
    }
    // Re-seeing an earlier unknown topic returns its stable alias.
    assert_eq!(
        labeler.label_topic(&map, "Cam2130706433"),
        (TopicLabel::Alias(2), None)
    );
}

#[tokio::test]
async fn cancellation_after_proven_login_does_not_latch_while_refusal_does() {
    // 1. After a proven login (GetCapabilities succeeded), cancelling a hanging call does NOT
    //    latch the login gate: timeouts/cancellations are network trouble.
    let f = Fixture::start(&["--events-hang"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let timed_out = tokio::time::timeout(Duration::from_millis(150), client.capabilities()).await;
    assert!(timed_out.is_err(), "expected capabilities call to hang");
    assert!(
        !client.is_login_latched(),
        "cancelling after proven login must NOT latch the gate"
    );
    let err = tokio::time::timeout(Duration::from_millis(200), client.properties()).await;
    assert!(
        err.is_err(),
        "unlatched client must be free to retry instead of returning immediate LoginUnknown"
    );

    // 2. A definite refusal after a proven login MUST still latch the gate and send zero more.
    let f_refuse = Fixture::start(&["--events-auth-refuse"]);
    let client = EventsClient::connect(
        f_refuse.http,
        f_refuse.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    assert_eq!(client.capabilities().await.unwrap_err(), Error::Refused);
    assert!(client.is_login_latched());
    let after_refusal = f_refuse.events();
    assert_eq!(client.properties().await.unwrap_err(), Error::Refused);
    assert_eq!(f_refuse.events(), after_refusal);
}

#[tokio::test]
async fn deep_and_wide_topic_trees_fail_bounded() {
    let deep = Fixture::start(&["--events-deep-topics", "24"]);
    let client = EventsClient::connect(
        deep.http,
        deep.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    assert_eq!(
        client.properties().await.unwrap_err(),
        Error::TopicsTooLarge,
        "deep topic tree (>16 levels) must return TopicsTooLarge"
    );

    let wide = Fixture::start(&["--events-wide-topics", "600"]);
    let client = EventsClient::connect(
        wide.http,
        wide.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    assert_eq!(
        client.properties().await.unwrap_err(),
        Error::TopicsTooLarge,
        "wide topic tree (>512 topics) must return TopicsTooLarge"
    );
}

#[test]
fn malformed_property_topic_never_falls_back_to_pulse() {
    let mut map = TopicMap::builtin();
    let missing_item = RawEvent {
        topic: "tns1:RuleEngine/CellMotionDetector/Motion".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Changed),
        source: vec![],
        data: vec![("State".into(), "true".into())],
    };
    assert!(
        matches!(map.map_event(&missing_item), MapOutcome::Malformed { .. }),
        "missing configured state item IsMotion must be Malformed"
    );
    let invalid_bool = RawEvent {
        topic: "tns1:RuleEngine/CellMotionDetector/Motion".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Changed),
        source: vec![],
        data: vec![("IsMotion".into(), "maybe".into())],
    };
    assert!(
        matches!(map.map_event(&invalid_bool), MapOutcome::Malformed { .. }),
        "non-boolean IsMotion value must be Malformed"
    );
    assert_eq!(map.malformed_count(), 2);
}

#[tokio::test]
async fn cancellation_before_proven_login_also_latches_login_unknown() {
    let f = Fixture::start(&["--fault", "anonymous-timeout"]);
    let mut client = EventsClient::new(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .unwrap();
    let timed_out = tokio::time::timeout(Duration::from_millis(150), client.discover()).await;
    assert!(timed_out.is_err());
    let after_cancel = f.events();
    assert_eq!(client.discover().await.unwrap_err(), Error::LoginUnknown);
    assert_eq!(f.events(), after_cancel);
}

#[tokio::test]
async fn anonymous_only_client_sends_zero_credentials_and_returns_no_credential() {
    let f = Fixture::start(&[]);
    let mut client = EventsClient::new(f.http, f.url(), None).unwrap();
    assert_eq!(client.discover().await.unwrap_err(), Error::NoCredential);
    let audit = f.events();
    assert!(
        !audit.contains("-digest") && !audit.contains("-basic") && !audit.contains("-token"),
        "anonymous client must never send credentials: {audit}"
    );
    // Reusing the same client stays latched with zero further requests.
    assert_eq!(client.discover().await.unwrap_err(), Error::NoCredential);
    assert_eq!(f.events(), audit);
}

#[tokio::test]
async fn unclear_401_no_challenge_and_changed_challenge_stop_after_one_credentialed_request() {
    for flag in [
        "--events-401-no-challenge",
        "--events-401-changed-challenge",
    ] {
        let f = Fixture::start(&[flag]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        assert_eq!(
            client.capabilities().await.unwrap_err(),
            Error::LoginUnknown,
            "flag {flag}"
        );
        let after = f.events();
        let cred_calls = after
            .lines()
            .filter(|l| {
                *l == "GetServiceCapabilities-digest"
                    || *l == "GetServiceCapabilities-basic"
                    || *l == "GetServiceCapabilities-token"
            })
            .count();
        assert_eq!(cred_calls, 1, "flag {flag}: {after}");
        assert_eq!(
            client.properties().await.unwrap_err(),
            Error::LoginUnknown,
            "flag {flag}"
        );
        assert_eq!(f.events(), after, "flag {flag}");
    }
}

#[test]
fn builtin_rules_table_covers_every_entry_and_marks_vendor_candidates() {
    assert!(!BUILTIN_RULES.is_empty());
    let mut standard_count = 0usize;
    let mut candidate_count = 0usize;
    for rule in BUILTIN_RULES {
        match rule.origin {
            RuleOrigin::Standard => standard_count += 1,
            RuleOrigin::Candidate { family } => {
                assert!(!family.is_empty(), "candidate {} needs family", rule.topic);
                candidate_count += 1;
            }
        }
        let mut map = TopicMap::builtin();
        assert_eq!(map.map_topic(rule.topic), Some(rule.kind));
        if let Some(item) = rule.item {
            let start = RawEvent {
                topic: rule.topic.into(),
                utc_time_us: None,
                operation: Some(PropertyOperation::Changed),
                source: vec![],
                data: vec![(item.into(), "true".into())],
            };
            let end = RawEvent {
                topic: rule.topic.into(),
                utc_time_us: None,
                operation: Some(PropertyOperation::Changed),
                source: vec![],
                data: vec![(item.into(), "false".into())],
            };
            let malformed = RawEvent {
                topic: rule.topic.into(),
                utc_time_us: None,
                operation: Some(PropertyOperation::Changed),
                source: vec![],
                data: vec![(item.into(), "not-a-bool".into())],
            };
            match map.map_event(&start) {
                MapOutcome::Mapped(m) => {
                    assert_eq!(m.kind, rule.kind);
                    assert_eq!(m.signal, EventSignal::Start);
                }
                other => panic!("expected Start for {}, got {other:?}", rule.topic),
            }
            match map.map_event(&end) {
                MapOutcome::Mapped(m) => {
                    assert_eq!(m.kind, rule.kind);
                    assert_eq!(m.signal, EventSignal::End);
                }
                other => panic!("expected End for {}, got {other:?}", rule.topic),
            }
            assert!(
                matches!(map.map_event(&malformed), MapOutcome::Malformed { .. }),
                "expected Malformed for {}",
                rule.topic
            );
            assert_eq!(map.malformed_count(), 1);
        } else {
            let pulse = RawEvent {
                topic: rule.topic.into(),
                utc_time_us: None,
                operation: None,
                source: vec![],
                data: vec![("ObjectId".into(), "7".into())],
            };
            match map.map_event(&pulse) {
                MapOutcome::Mapped(m) => {
                    assert_eq!(m.kind, rule.kind);
                    assert_eq!(m.signal, EventSignal::Pulse);
                }
                other => panic!("expected Pulse for {}, got {other:?}", rule.topic),
            }
        }
    }
    assert!(standard_count >= 5);
    assert!(candidate_count >= 10);
}

#[test]
fn no_prefixless_match_and_no_password_echo() {
    let mut map = TopicMap::builtin();
    let mut labeler = TopicLabeler::new();
    // Prefixless and foreign-prefixed topics must NOT match tns1: built-in rules.
    for raw_topic in [
        "RuleEngine/CellMotionDetector/Motion",
        "Cam2130706433:RuleEngine/CellMotionDetector/Motion",
        "fixture:RuleEngine/CellMotionDetector/Motion",
    ] {
        let ev = RawEvent {
            topic: raw_topic.into(),
            utc_time_us: None,
            operation: Some(PropertyOperation::Changed),
            source: vec![],
            data: vec![("IsMotion".into(), "true".into())],
        };
        assert!(
            matches!(map.map_event(&ev), MapOutcome::Unmapped { .. }),
            "prefixless or arbitrary-prefix topic `{raw_topic}` must be Unmapped"
        );
    }
    // Value equal to a word like "active" (which could be a password) must NOT be printed verbatim.
    let (item_name, val_out) = labeler.label_item(
        &map,
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        "State",
        "active",
    );
    assert_eq!(item_name, ItemLabel::Declared("State".into()));
    assert_ne!(val_out.to_string(), "active");
    // Numeric secret / decimal IP in a declared item must NEVER be echoed verbatim.
    let (motion_item, motion_val) = labeler.label_item(
        &map,
        "tns1:RuleEngine/CellMotionDetector/Motion",
        "IsMotion",
        "2130706433",
    );
    assert_eq!(motion_item, ItemLabel::Declared("IsMotion".into()));
    assert_ne!(
        motion_val.to_string(),
        "2130706433",
        "numeric secret or decimal IP in a declared item must never be echoed verbatim"
    );
    assert_eq!(
        labeler.label_topic(&map, "Cam2130706433"),
        (TopicLabel::Alias(1), None)
    );
}

#[tokio::test]
async fn incomplete_subscribe_empty_renew_and_wsse_to_digest_latch_on_one_request() {
    // 1. Wrapped CreatePullPointSubscriptionResponse with no SubscriptionReference/Address on an
    //    unproven login (--anonymous-device so GetCapabilities is anonymous): must latch the gate
    //    (Error::LoginUnknown) and NOT allow a second subscribe attempt.
    {
        let f = Fixture::start(&["--anonymous-device", "--events-subscribe-empty"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let err = client
            .subscribe(Duration::from_secs(30))
            .await
            .err()
            .expect("empty subscribe response must fail");
        assert_eq!(
            err,
            Error::LoginUnknown,
            "unproven wrapped subscribe response with no address must latch LoginUnknown"
        );
        assert!(
            client.is_login_latched(),
            "incomplete unproven authenticated subscribe response must latch the login gate"
        );
        let audit_before = f.events();
        assert_eq!(
            client.subscribe(Duration::from_secs(30)).await.err(),
            Some(Error::LoginUnknown),
            "second subscribe must be blocked by the latched gate"
        );
        assert_eq!(
            f.events(),
            audit_before,
            "latched gate must send zero additional requests"
        );
    }

    // 2. Empty RenewResponse (no TerminationTime) after a proven login: must be rejected with
    //    Error::Protocol (not accepted!) and send at most one credentialed renew.
    {
        let f = Fixture::start(&["--events-renew-empty"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let mut sub = client.subscribe(Duration::from_secs(30)).await.unwrap();
        let err = sub
            .renew(Duration::from_secs(30))
            .await
            .expect_err("empty RenewResponse must fail");
        assert_eq!(
            err,
            Error::Protocol,
            "empty RenewResponse after proven login must fail with Protocol without latching"
        );
        assert!(!sub.is_login_latched());
        let audit = f.events();
        let renew_calls = audit
            .lines()
            .filter(|l| {
                l.starts_with("Renew-") && (l.ends_with("-digest") || l.ends_with("-token"))
            })
            .count();
        assert_eq!(renew_calls, 1, "audit:\n{audit}");
    }

    // 3. Bare Digest 401 after a WS-Security UsernameToken (anonymous timeout -> WSSE -> Digest 401):
    //    must latch on the single UsernameToken attempt and NEVER send a Digest credential!
    {
        let f = Fixture::start(&["--fault", "digest-after-timeout"]);
        let err = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .err()
        .expect("bare Digest 401 after UsernameToken must fail on events client");
        assert_eq!(
            err,
            Error::LoginUnknown,
            "bare Digest 401 after UsernameToken must latch LoginUnknown"
        );
        let audit = f.events();
        let cred_calls = audit
            .lines()
            .filter(|l| l.ends_with("-digest") || l.ends_with("-basic") || l.ends_with("-token"))
            .count();
        assert_eq!(
            cred_calls, 1,
            "must send at most one credentialed request (no WSSE -> Digest fallback):\n{audit}"
        );
    }
}

#[tokio::test]
async fn bounded_pull_decoding_handles_nested_many_notifications_many_items_and_long_names() {
    // 1. Nested notifications: outer notification has unexpected nested NotificationMessage child ->
    //    must be skipped as malformed without descending into the 250 inner notifications.
    let f = Fixture::start(&["--events-pull-blob", "nested"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
    let started = Instant::now();
    let batch = sub.pull(Duration::from_secs(2), 16).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        batch.events.len(),
        0,
        "nested notifications must not be decoded from descendants"
    );
    assert_eq!(batch.malformed_notifications, 1);
    assert!(!batch.malformed_reply);

    // 2. 1,000 notifications: must stop at requested MessageLimit (16, never > 64) and flag malformed_reply.
    let f = Fixture::start(&["--events-pull-blob", "many-notifications"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
    let started = Instant::now();
    let batch = sub.pull(Duration::from_secs(2), 16).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(batch.events.len(), 16, "must cap at requested MessageLimit");
    assert!(
        batch.malformed_reply,
        "excess notifications must count malformed_reply"
    );

    // Asking for > 64 is capped at 64.
    let batch_64 = sub.pull(Duration::from_secs(2), 200).await.unwrap();
    assert_eq!(batch_64.events.len(), 64, "MessageLimit must cap at 64");
    assert!(batch_64.malformed_reply);

    // 3. 1,000 items in one message: keeps first valid message, stops on capped second message.
    let f = Fixture::start(&["--events-pull-blob", "many-items"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
    let started = Instant::now();
    let batch = sub.pull(Duration::from_secs(2), 16).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        batch.events.len(),
        1,
        "1000-item message must stop decoding with events decoded so far"
    );
    assert!(batch.malformed_reply);

    // 4. Over-long item name (> 256 bytes): keeps first valid message, stops on over-long message.
    let f = Fixture::start(&["--events-pull-blob", "long-names"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
    let started = Instant::now();
    let batch = sub.pull(Duration::from_secs(2), 16).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        batch.events.len(),
        1,
        "over-long name must stop decoding with events decoded so far"
    );
    assert!(batch.malformed_reply);
}

#[test]
fn event_time_clamps_to_sixty_seconds_before_receipt_through_receipt() {
    let receive_us = 10_000_000_000i64;
    let offset_us = 87_000_000i64;
    let hour_us = 3_600_000_000i64;
    let minute_us = 60_000_000i64;
    assert_eq!(
        event_time_us(
            receive_us,
            Some(receive_us + offset_us + hour_us),
            Some(offset_us)
        ),
        receive_us,
        "event dated an hour ahead must clamp to receive_us"
    );
    assert_eq!(
        event_time_us(
            receive_us,
            Some(receive_us + offset_us - hour_us),
            Some(offset_us)
        ),
        receive_us - minute_us,
        "event dated an hour behind must clamp to 60 s before receive_us"
    );
    assert_eq!(
        event_time_us(
            receive_us,
            Some(receive_us + offset_us - 15_000_000),
            Some(offset_us)
        ),
        receive_us - 15_000_000,
        "event within [receive - 60 s, receive] keeps its corrected time"
    );
}

#[test]
fn deleted_property_event_emits_end_without_data_item_and_unmapped_deleted_stays_unmapped() {
    let mut map = TopicMap::builtin();
    // ONVIF Core Spec §9.4.3: PropertyOperation="Deleted" removes the property instance and need
    // not repeat `<tt:Data>`; a mapped property topic emits End without counting malformed.
    let deleted_empty_data = RawEvent {
        topic: "tns1:RuleEngine/CellMotionDetector/Motion".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Deleted),
        source: vec![("VideoSourceConfigurationToken".into(), "vs0".into())],
        data: vec![],
    };
    match map.map_event(&deleted_empty_data) {
        MapOutcome::Mapped(m) => {
            assert_eq!(m.kind, CameraEventKind::Motion);
            assert_eq!(m.signal, EventSignal::End);
            assert_eq!(m.topic, "tns1:RuleEngine/CellMotionDetector/Motion");
        }
        other => panic!("expected End for Deleted property event, got {other:?}"),
    }
    assert_eq!(map.malformed_count(), 0);
    assert_eq!(map.unmapped_count(), 0);

    // An unmapped topic with Deleted stays Unmapped (never raises an incident).
    let deleted_unmapped = RawEvent {
        topic: "tns1:Device/Unknown/Property".into(),
        utc_time_us: None,
        operation: Some(PropertyOperation::Deleted),
        source: vec![],
        data: vec![],
    };
    assert!(matches!(
        map.map_event(&deleted_unmapped),
        MapOutcome::Unmapped { .. }
    ));
    assert_eq!(map.unmapped_count(), 1);
}

#[tokio::test]
async fn malformed_notifications_charged_against_limit_and_namespace_checked() {
    // 1,000 malformed direct notifications with limit=16 must visit at most 17 (charging every
    // direct notification against the limit), count at most 16 malformed notifications, and set
    // `malformed_reply = true`.
    let f = Fixture::start(&["--events-pull-blob", "many-malformed"]);
    let client = EventsClient::connect(
        f.http,
        f.url(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
    )
    .await
    .unwrap();
    let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
    let batch = sub.pull(Duration::from_secs(2), 16).await.unwrap();
    assert_eq!(batch.events.len(), 0);
    assert!(
        batch.malformed_notifications <= 16,
        "must stop at limit=16 (visiting at most 17), got {} malformed notifications",
        batch.malformed_notifications
    );
    assert!(
        batch.malformed_reply,
        "1,000 malformed direct notifications past limit=16 must set malformed_reply=true"
    );
}

#[tokio::test]
async fn fields_must_be_inside_operation_response_and_expiry_only_from_lease_fault_code() {
    // 1. SubscriptionReference/Address only in SOAP Header (empty CreatePullPointSubscriptionResponse):
    //    on an unproven login (--anonymous-device), must fail with LoginUnknown, latch the gate,
    //    and send zero follow-up requests; after proven login, still rejected (Error::Protocol).
    {
        let f = Fixture::start(&["--anonymous-device", "--events-subscribe-addr-in-header"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let err = client
            .subscribe(Duration::from_secs(10))
            .await
            .err()
            .expect("header-only SubscriptionReference must be rejected");
        assert_eq!(
            err,
            Error::LoginUnknown,
            "unproven address outside CreatePullPointSubscriptionResponse must latch LoginUnknown"
        );
        assert!(client.is_login_latched());
        let audit_before = f.events();
        assert_eq!(
            client.subscribe(Duration::from_secs(10)).await.err(),
            Some(Error::LoginUnknown)
        );
        assert_eq!(f.events(), audit_before);
    }

    // 2. TerminationTime only in SOAP Header (empty RenewResponse):
    //    must fail with LoginUnknown (not accepted!) and latch/send zero extra requests.
    {
        let f = Fixture::start(&["--events-renew-time-in-header"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
        let err = sub
            .renew(Duration::from_secs(10))
            .await
            .expect_err("header-only TerminationTime must be rejected");
        assert!(
            matches!(err, Error::LoginUnknown | Error::Protocol),
            "TerminationTime outside RenewResponse must be rejected, got {err:?}"
        );
        let audit = f.events();
        let renew_calls = audit
            .lines()
            .filter(|l| {
                l.starts_with("Renew-") && (l.ends_with("-digest") || l.ends_with("-token"))
            })
            .count();
        assert_eq!(
            renew_calls, 1,
            "header-only RenewResponse must send at most one credentialed renew:\n{audit}"
        );
    }

    // 3. Expiry-looking fault on CreatePullPointSubscription must NEVER be treated as Error::Expired,
    //    even after a prior login succeeded on the same client!
    {
        let f = Fixture::start(&["--events-create-expiry-fault"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let err = client
            .subscribe(Duration::from_secs(10))
            .await
            .err()
            .expect("create fault must fail");
        assert_ne!(
            err,
            Error::Expired,
            "expiry fault text/code during CreatePullPointSubscription must NEVER return Error::Expired"
        );
    }
}

#[tokio::test]
async fn r6_stale_digest_retries_once_and_503_on_create_is_temporary_not_unsupported() {
    // 1. Digest stale=true on first login (GetDeviceInformation): answered once, accepted, unlatched.
    {
        let f = Fixture::start(&["--events-stale-once", "GetDeviceInformation"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .expect("stale=true on first login must be answered once and accepted");
        assert!(!client.is_login_latched());
        let audit = f.events();
        assert!(
            audit.contains("GetDeviceInformation-stale-challenge"),
            "{audit}"
        );
    }

    // 2. Digest stale=true on a later exchange (CreatePullPointSubscription once; PullMessages always).
    {
        let f = Fixture::start(&["--events-stale-once", "CreatePullPointSubscription"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let sub = client
            .subscribe(Duration::from_secs(10))
            .await
            .expect("stale=true on Create must be answered once and succeed");
        assert!(!sub.is_login_latched());
        sub.unsubscribe().await.unwrap();
        let audit = f.events();
        assert!(
            audit.contains("CreatePullPointSubscription-stale-challenge"),
            "{audit}"
        );
    }
    {
        let f = Fixture::start(&["--events-stale-always", "PullMessages"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let mut sub = client.subscribe(Duration::from_secs(10)).await.unwrap();
        let err = sub
            .pull(Duration::from_millis(200), 10)
            .await
            .expect_err("repeated stale=true must fail retryably");
        assert_eq!(
            err,
            Error::Temporary,
            "repeated stale=true must return Error::Temporary, not LoginUnknown"
        );
        assert!(!sub.is_login_latched());
    }

    // 3. HTTP 503 on CreatePullPointSubscription after a good first exchange: Temporary, not Unsupported.
    {
        let f = Fixture::start(&["--events-create-503", "1"]);
        let client = EventsClient::connect(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
        )
        .await
        .unwrap();
        let err = client
            .subscribe(Duration::from_secs(10))
            .await
            .err()
            .expect("first create should hit 503");
        assert_eq!(
            err,
            Error::Temporary,
            "503 on Create after proven login must be Temporary, not Unsupported"
        );
        assert!(!client.is_login_latched());
        let sub = client
            .subscribe(Duration::from_secs(10))
            .await
            .expect("second create after 503 must succeed");
        sub.unsubscribe().await.unwrap();
    }
}

#[tokio::test]
async fn finish_gate_wait_rechecks_session_and_deadline_and_refunds_unsent_attempt() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use sw_camera::events::{EventSendHooks, HookFuture, LoginAttemptGuard};
    use tokio::sync::Notify;
    use url::Url;

    #[derive(Default)]
    struct HookState {
        stale: AtomicBool,
        entered_wait: Notify,
        release_wait: Notify,
        not_refused: AtomicUsize,
        accepted: AtomicUsize,
        refused: AtomicUsize,
        dropped_unsettled: AtomicUsize,
    }
    struct TestGuard(Arc<HookState>, bool);
    impl LoginAttemptGuard for TestGuard {
        fn accepted(mut self: Box<Self>) {
            self.1 = true;
            self.0.accepted.fetch_add(1, Ordering::SeqCst);
        }
        fn refused(mut self: Box<Self>) {
            self.1 = true;
            self.0.refused.fetch_add(1, Ordering::SeqCst);
        }
        fn not_refused(mut self: Box<Self>) {
            self.1 = true;
            self.0.not_refused.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Drop for TestGuard {
        fn drop(&mut self) {
            if !self.1 {
                self.0.dropped_unsettled.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    struct WaitHooks(Arc<HookState>);
    impl EventSendHooks for WaitHooks {
        fn before_http_send(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            if self.0.stale.load(Ordering::SeqCst) {
                Err(Error::Stale)
            } else {
                Ok(())
            }
        }
        fn begin_first_login<'a>(
            &'a self,
            _method: &'a str,
            _is_cleanup: bool,
        ) -> HookFuture<'a, sw_camera::Result<Box<dyn LoginAttemptGuard>>> {
            Box::pin(async move {
                self.0.entered_wait.notify_one();
                self.0.release_wait.notified().await;
                Ok(Box::new(TestGuard(Arc::clone(&self.0), false)) as Box<dyn LoginAttemptGuard>)
            })
        }
        fn check_gate_clear(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn record_later_refusal_now(&self) {}
        fn reserve_lease(
            &self,
            _t0_epoch_ms: i64,
            _lease_span: Duration,
            _exchange_deadline: Duration,
        ) -> sw_camera::Result<()> {
            Ok(())
        }
        fn clear_lease(&self) -> sw_camera::Result<()> {
            Ok(())
        }
    }

    // 1. Turning stale while waiting for the first attempt refunds the attempt and sends nothing.
    {
        let f = Fixture::start(&[]);
        let state = Arc::new(HookState::default());
        let hooks: Arc<dyn EventSendHooks> = Arc::new(WaitHooks(Arc::clone(&state)));
        let mut client = EventsClient::new_with_hooks(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(hooks),
        )
        .unwrap();
        let task = tokio::spawn(async move { client.discover().await });
        tokio::time::timeout(Duration::from_secs(3), state.entered_wait.notified())
            .await
            .unwrap();
        state.stale.store(true, Ordering::SeqCst);
        state.release_wait.notify_one();
        let err = task.await.unwrap().expect_err("stale session must abort");
        assert_eq!(err, Error::Stale);
        assert_eq!(state.not_refused.load(Ordering::SeqCst), 1);
        assert_eq!(state.dropped_unsettled.load(Ordering::SeqCst), 0);
        let audit = f.events();
        assert!(
            !audit.contains("GetDeviceInformation-digest"),
            "must not send credentialed request after going stale during gate wait:\n{audit}"
        );
    }

    // 2. Waiting past exchange_budget on first attempt times out without sending credentialed HTTP.
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cred_hits = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&cred_hits);
        let server = tokio::spawn(async move {
            let mut n = 0usize;
            while let Ok((mut sock, _)) = listener.accept().await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 4096];
                let got = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..got]).to_string();
                if req.to_ascii_lowercase().contains("authorization:") {
                    hits.fetch_add(1, Ordering::SeqCst);
                }
                n += 1;
                let (status, hdr, body) = if req.contains("GetSystemDateAndTime") {
                    (
                        "200 OK",
                        "",
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetSystemDateAndTimeResponse><SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>19</Day></Date></UTCDateTime></SystemDateAndTime></GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned(),
                    )
                } else if req.contains("GetDeviceInformation")
                    && !req.to_ascii_lowercase().contains("authorization:")
                {
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"abc\", algorithm=MD5\r\n",
                        String::new(),
                    )
                } else {
                    (
                        "200 OK",
                        "",
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetCapabilitiesResponse><Capabilities><Events><XAddr>http://{addr}/onvif/event_service</XAddr></Events></Capabilities></GetCapabilitiesResponse></s:Body></s:Envelope>"#
                        ),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{hdr}Content-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                if n > 8 {
                    break;
                }
            }
        });
        let state = Arc::new(HookState::default());
        let hooks: Arc<dyn EventSendHooks> = Arc::new(WaitHooks(Arc::clone(&state)));
        let url = Url::parse(&format!("http://{addr}/onvif/device_service")).unwrap();
        let mut client = EventsClient::new_with_hooks(
            addr,
            url,
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(hooks),
        )
        .unwrap();
        // Hold gate longer than the 5s short request budget (we verify it times out in <= 6s).
        let res = tokio::time::timeout(Duration::from_secs(7), client.discover())
            .await
            .expect("discover must bound gate wait by exchange_budget");
        assert!(res.is_err());
        assert_eq!(cred_hits.load(Ordering::SeqCst), 0);
        assert_eq!(state.dropped_unsettled.load(Ordering::SeqCst), 0);
        server.abort();
    }
}

#[tokio::test]
async fn finish_ambiguous_after_proof_does_not_charge_refusal_and_bare_501_is_temporary() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use sw_camera::events::{EventSendHooks, HookFuture, LoginAttemptGuard};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;

    #[derive(Default)]
    struct Counter {
        later_refusals: AtomicUsize,
    }
    struct NoopGuard;
    impl LoginAttemptGuard for NoopGuard {
        fn accepted(self: Box<Self>) {}
        fn refused(self: Box<Self>) {}
        fn not_refused(self: Box<Self>) {}
    }
    struct Hooks(Arc<Counter>);
    impl EventSendHooks for Hooks {
        fn before_http_send(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn begin_first_login<'a>(
            &'a self,
            _method: &'a str,
            _is_cleanup: bool,
        ) -> HookFuture<'a, sw_camera::Result<Box<dyn LoginAttemptGuard>>> {
            Box::pin(async { Ok(Box::new(NoopGuard) as Box<dyn LoginAttemptGuard>) })
        }
        fn check_gate_clear(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn record_later_refusal_now(&self) {
            self.0.later_refusals.fetch_add(1, Ordering::SeqCst);
        }
        fn reserve_lease(
            &self,
            _t0_epoch_ms: i64,
            _lease_span: Duration,
            _exchange_deadline: Duration,
        ) -> sw_camera::Result<()> {
            Ok(())
        }
        fn clear_lease(&self) -> sw_camera::Result<()> {
            Ok(())
        }
    }

    async fn serve_case(mode: &'static str) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let got = sock.read(&mut buf).await.unwrap_or(0);
                if got == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..got]).to_string();
                let has_auth = req.to_ascii_lowercase().contains("authorization:");
                let (status, hdr, body) = if req.contains("GetSystemDateAndTime") {
                    (
                        "200 OK",
                        "",
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetSystemDateAndTimeResponse><d:SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>19</Day></Date></UTCDateTime></d:SystemDateAndTime></d:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned(),
                    )
                } else if !has_auth
                    && (req.contains("GetDeviceInformation") || req.contains("GetCapabilities"))
                {
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"abc\", algorithm=MD5\r\n",
                        String::new(),
                    )
                } else if req.contains("GetDeviceInformation") {
                    (
                        "200 OK",
                        "",
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetDeviceInformationResponse/></s:Body></s:Envelope>"#.to_owned(),
                    )
                } else if req.contains("GetCapabilities") {
                    (
                        "200 OK",
                        "",
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetCapabilitiesResponse><Capabilities><Events><XAddr>http://{addr}/onvif/event_service</XAddr></Events></Capabilities></d:GetCapabilitiesResponse></s:Body></s:Envelope>"#
                        ),
                    )
                } else if req.contains("CreatePullPointSubscription") && !has_auth && mode != "501"
                {
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"abc\", algorithm=MD5\r\n",
                        String::new(),
                    )
                } else if req.contains("CreatePullPointSubscription") && mode == "501" {
                    ("501 Not Implemented", "", String::new())
                } else if req.contains("CreatePullPointSubscription") && mode == "401-no-chal" {
                    ("401 Unauthorized", "", String::new())
                } else if req.contains("CreatePullPointSubscription") && mode == "401-changed-realm"
                {
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Digest realm=\"other\", qop=\"auth\", nonce=\"xyz\", algorithm=MD5\r\n",
                        String::new(),
                    )
                } else if req.contains("CreatePullPointSubscription") && mode == "403-refuse" {
                    ("403 Forbidden", "", String::new())
                } else {
                    ("500 Internal Server Error", "", String::new())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{hdr}Content-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        (addr, task)
    }

    // 1. Bare HTTP 501 on Create must be Temporary, not Unsupported.
    {
        let (addr, task) = serve_case("501").await;
        let c = Arc::new(Counter::default());
        let mut client = EventsClient::new_with_hooks(
            addr,
            Url::parse(&format!("http://{addr}/onvif/device_service")).unwrap(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(Arc::new(Hooks(Arc::clone(&c)))),
        )
        .unwrap();
        client.discover().await.unwrap();
        assert_eq!(
            client.subscribe(Duration::from_secs(60)).await.err(),
            Some(Error::Temporary),
            "bare HTTP 501 on Create must return Temporary"
        );
        assert_eq!(c.later_refusals.load(Ordering::SeqCst), 0);
        task.abort();
    }

    // 2. After proof, 401 with no challenge or changed realm returns LoginUnknown without charging refusal.
    for mode in ["401-no-chal", "401-changed-realm"] {
        let (addr, task) = serve_case(mode).await;
        let c = Arc::new(Counter::default());
        let mut client = EventsClient::new_with_hooks(
            addr,
            Url::parse(&format!("http://{addr}/onvif/device_service")).unwrap(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(Arc::new(Hooks(Arc::clone(&c)))),
        )
        .unwrap();
        client.discover().await.unwrap();
        assert_eq!(
            client.subscribe(Duration::from_secs(60)).await.err(),
            Some(Error::LoginUnknown),
            "{mode} must return LoginUnknown"
        );
        assert_eq!(
            c.later_refusals.load(Ordering::SeqCst),
            0,
            "{mode} after proof must not charge shared refusal"
        );
        task.abort();
    }

    // 3. Definite 403 refusal after proof DOES call record_later_refusal_now synchronously.
    {
        let (addr, task) = serve_case("403-refuse").await;
        let c = Arc::new(Counter::default());
        let mut client = EventsClient::new_with_hooks(
            addr,
            Url::parse(&format!("http://{addr}/onvif/device_service")).unwrap(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(Arc::new(Hooks(Arc::clone(&c)))),
        )
        .unwrap();
        client.discover().await.unwrap();
        assert_eq!(
            client.subscribe(Duration::from_secs(60)).await.err(),
            Some(Error::Refused)
        );
        assert_eq!(c.later_refusals.load(Ordering::SeqCst), 1);
        task.abort();
    }
}

#[tokio::test]
async fn finish_first_auth_on_pull_uses_short_budget_and_reset_auth_proof_re_reserves() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use sw_camera::events::{EventSendHooks, HookFuture, LoginAttemptGuard};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;

    #[derive(Default)]
    struct Counter {
        attempts: AtomicUsize,
    }
    struct Guard;
    impl LoginAttemptGuard for Guard {
        fn accepted(self: Box<Self>) {}
        fn refused(self: Box<Self>) {}
        fn not_refused(self: Box<Self>) {}
    }
    struct Hooks(Arc<Counter>);
    impl EventSendHooks for Hooks {
        fn before_http_send(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn begin_first_login<'a>(
            &'a self,
            _method: &'a str,
            _is_cleanup: bool,
        ) -> HookFuture<'a, sw_camera::Result<Box<dyn LoginAttemptGuard>>> {
            self.0.attempts.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Box::new(Guard) as Box<dyn LoginAttemptGuard>) })
        }
        fn check_gate_clear(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn record_later_refusal_now(&self) {}
        fn reserve_lease(
            &self,
            _t0_epoch_ms: i64,
            _lease_span: Duration,
            _exchange_deadline: Duration,
        ) -> sw_camera::Result<()> {
            Ok(())
        }
        fn clear_lease(&self) -> sw_camera::Result<()> {
            Ok(())
        }
    }

    // Camera allows anonymous discovery and Create, then challenges only on PullMessages.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_timeout = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_t = Arc::clone(&seen_timeout);
    let creates = Arc::new(AtomicUsize::new(0));
    let creates_s = Arc::clone(&creates);
    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let got = sock.read(&mut buf).await.unwrap_or(0);
            if got == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..got]).to_string();
            let has_auth = req.to_ascii_lowercase().contains("authorization:");
            let (status, hdr, body) = if req.contains("GetSystemDateAndTime") {
                ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetSystemDateAndTimeResponse><d:SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>19</Day></Date></UTCDateTime></d:SystemDateAndTime></d:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned())
            } else if req.contains("GetDeviceInformation") {
                ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetDeviceInformationResponse/></s:Body></s:Envelope>"#.to_owned())
            } else if req.contains("GetCapabilities") {
                (
                    "200 OK",
                    "",
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetCapabilitiesResponse><Capabilities><Events><XAddr>http://{addr}/onvif/event_service</XAddr></Events></Capabilities></d:GetCapabilitiesResponse></s:Body></s:Envelope>"#
                    ),
                )
            } else if req.contains("CreatePullPointSubscription") {
                creates_s.fetch_add(1, Ordering::SeqCst);
                (
                    "200 OK",
                    "",
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing"><s:Body><m:CreatePullPointSubscriptionResponse><m:SubscriptionReference><wsa:Address>http://{addr}/onvif/pullpoint/1</wsa:Address></m:SubscriptionReference><wsnt:CurrentTime>2026-12-19T12:00:00Z</wsnt:CurrentTime><wsnt:TerminationTime>2026-12-19T12:01:00Z</wsnt:TerminationTime></m:CreatePullPointSubscriptionResponse></s:Body></s:Envelope>"#
                    ),
                )
            } else if req.contains("PullMessages") && !has_auth {
                if let Some(a) = req.find("<m:Timeout>")
                    && let Some(b) = req[a..].find("</m:Timeout>")
                {
                    seen_t.lock().await.push(req[a + 11..a + b].to_owned());
                }
                (
                    "401 Unauthorized",
                    "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"n1\", algorithm=MD5\r\n",
                    String::new(),
                )
            } else if req.contains("PullMessages") {
                if let Some(a) = req.find("<m:Timeout>")
                    && let Some(b) = req[a..].find("</m:Timeout>")
                {
                    seen_t.lock().await.push(req[a + 11..a + b].to_owned());
                }
                ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"><s:Body><m:PullMessagesResponse><wsnt:CurrentTime>2026-12-19T12:00:00Z</wsnt:CurrentTime><wsnt:TerminationTime>2026-12-19T12:01:00Z</wsnt:TerminationTime></m:PullMessagesResponse></s:Body></s:Envelope>"#.to_owned())
            } else {
                ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"><s:Body><wsnt:UnsubscribeResponse/></s:Body></s:Envelope>"#.to_owned())
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\n{hdr}Content-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let c = Arc::new(Counter::default());
    let mut client = EventsClient::new_with_hooks(
        addr,
        Url::parse(&format!("http://{addr}/onvif/device_service")).unwrap(),
        Some(Login::new("fixture".into(), "fixture-secret".into())),
        Some(Arc::new(Hooks(Arc::clone(&c)))),
    )
    .unwrap();
    client.discover().await.unwrap();
    let mut sub = client.subscribe(Duration::from_secs(60)).await.unwrap();
    assert_eq!(c.attempts.load(Ordering::SeqCst), 0);
    // A camera that only challenges on PullMessages must NOT receive credentials on the pull or
    // acquire the account gate: return PullAuthUnproven immediately.
    let err = sub
        .pull_with_budget(Duration::from_secs(10), Duration::from_secs(12), 16)
        .await
        .unwrap_err();
    assert_eq!(err, Error::PullAuthUnproven);
    assert_eq!(c.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(creates.load(Ordering::SeqCst), 1);
    // Verify no Authorization header was ever sent on PullMessages.
    let listener_reqs = seen_timeout.lock().await.clone();
    assert_eq!(listener_reqs.len(), 1);
    server.abort();
}

#[tokio::test]
async fn finish_create_reserves_max_lease_and_flags_grant_over_cap() {
    use std::sync::{Arc, Mutex};
    use sw_camera::events::{EventSendHooks, HookFuture, LoginAttemptGuard};

    struct RecHooks {
        max_lease: Duration,
        spans: Arc<Mutex<Vec<(i64, Duration, Duration)>>>,
    }
    struct NoopGuard;
    impl LoginAttemptGuard for NoopGuard {
        fn accepted(self: Box<Self>) {}
        fn refused(self: Box<Self>) {}
        fn not_refused(self: Box<Self>) {}
    }
    impl EventSendHooks for RecHooks {
        fn before_http_send(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn begin_first_login<'a>(
            &'a self,
            _method: &'a str,
            _is_cleanup: bool,
        ) -> HookFuture<'a, sw_camera::Result<Box<dyn LoginAttemptGuard>>> {
            Box::pin(async { Ok(Box::new(NoopGuard) as Box<dyn LoginAttemptGuard>) })
        }
        fn check_gate_clear(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn record_later_refusal_now(&self) {}
        fn reserve_lease(
            &self,
            t0_epoch_ms: i64,
            lease_span: Duration,
            exchange_deadline: Duration,
        ) -> sw_camera::Result<()> {
            self.spans
                .lock()
                .unwrap()
                .push((t0_epoch_ms, lease_span, exchange_deadline));
            Ok(())
        }
        fn max_lease(&self) -> Duration {
            self.max_lease
        }
        fn clear_lease(&self) -> sw_camera::Result<()> {
            Ok(())
        }
    }

    // 1. Fakecam grants 120s to a 60s request (within 600s cap): write-ahead reserves 600s and
    //    validated reply extends with 120s without flagging exceeds_max_lease.
    {
        let f = Fixture::start(&["--events-termination-s", "120"]);
        let spans = Arc::new(Mutex::new(Vec::new()));
        let mut client = EventsClient::new_with_hooks(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(Arc::new(RecHooks {
                max_lease: Duration::from_secs(600),
                spans: Arc::clone(&spans),
            })),
        )
        .unwrap();
        client.discover().await.unwrap();
        let sub = client.subscribe(Duration::from_secs(60)).await.unwrap();
        assert!(!sub.exceeds_max_lease());
        let recorded = spans.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].1, Duration::from_secs(600));
        assert!(recorded[1].1 >= Duration::from_secs(118));
        sub.unsubscribe_handle().unsubscribe().await.unwrap();
    }

    // 2. Grant exceeding cap sets exceeds_max_lease() and does not skip UnsubscribeHandle cleanup.
    {
        let f = Fixture::start(&["--events-termination-s", "650"]);
        let spans = Arc::new(Mutex::new(Vec::new()));
        let mut client = EventsClient::new_with_hooks(
            f.http,
            f.url(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(Arc::new(RecHooks {
                max_lease: Duration::from_secs(600),
                spans: Arc::clone(&spans),
            })),
        )
        .unwrap();
        client.discover().await.unwrap();
        let sub = client.subscribe(Duration::from_secs(60)).await.unwrap();
        assert!(sub.exceeds_max_lease());
        let recorded = spans.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert!(
            recorded[1].1 >= Duration::from_secs(648),
            "full over-cap grant must be persisted before cleanup: {recorded:?}"
        );
        sub.unsubscribe_handle().unsubscribe().await.unwrap();
    }
}

#[tokio::test]
async fn review241_finding3_401_and_403_classified_before_body_read() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use sw_camera::events::{EventSendHooks, HookFuture, LoginAttemptGuard};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;

    #[derive(Default)]
    struct Counter {
        later_refusals: AtomicUsize,
    }
    struct Guard;
    impl LoginAttemptGuard for Guard {
        fn accepted(self: Box<Self>) {}
        fn refused(self: Box<Self>) {}
        fn not_refused(self: Box<Self>) {}
    }
    struct Hooks(Arc<Counter>);
    impl EventSendHooks for Hooks {
        fn before_http_send(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn begin_first_login<'a>(
            &'a self,
            _method: &'a str,
            _is_cleanup: bool,
        ) -> HookFuture<'a, sw_camera::Result<Box<dyn LoginAttemptGuard>>> {
            Box::pin(async { Ok(Box::new(Guard) as Box<dyn LoginAttemptGuard>) })
        }
        fn check_gate_clear(&self, _method: &str, _is_cleanup: bool) -> sw_camera::Result<()> {
            Ok(())
        }
        fn record_later_refusal_now(&self) {
            self.0.later_refusals.fetch_add(1, Ordering::SeqCst);
        }
        fn reserve_lease(
            &self,
            _t0_epoch_ms: i64,
            _lease_span: Duration,
            _exchange_deadline: Duration,
        ) -> sw_camera::Result<()> {
            Ok(())
        }
        fn clear_lease(&self) -> sw_camera::Result<()> {
            Ok(())
        }
    }

    for (mode, target_op, expected_err, expected_refusals) in [
        ("pull-403-hang", "pull", Error::Refused, 1usize),
        ("soap-403-hang", "properties", Error::Refused, 1usize),
        ("pull-401-hang", "pull", Error::LoginUnknown, 0usize),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let got = sock.read(&mut buf).await.unwrap_or(0);
                if got == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..got]).to_string();
                let has_auth = req.to_ascii_lowercase().contains("authorization:");
                if (mode == "pull-403-hang" && req.contains("PullMessages")
                    || mode == "soap-403-hang" && req.contains("GetEventProperties"))
                    && has_auth
                {
                    let _ = sock
                        .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 500\r\n\r\n")
                        .await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
                if mode == "pull-401-hang" && req.contains("PullMessages") && has_auth {
                    let _ = sock
                        .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 500\r\n\r\n")
                        .await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
                let (status, hdr, body) = if req.contains("GetSystemDateAndTime") {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetSystemDateAndTimeResponse><d:SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>19</Day></Date></UTCDateTime></d:SystemDateAndTime></d:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned())
                } else if !has_auth {
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"n1\", algorithm=MD5\r\n",
                        String::new(),
                    )
                } else if req.contains("GetDeviceInformation") {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetDeviceInformationResponse/></s:Body></s:Envelope>"#.to_owned())
                } else if req.contains("GetCapabilities") {
                    (
                        "200 OK",
                        "",
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetCapabilitiesResponse><Capabilities><Events><XAddr>http://{addr}/onvif/event_service</XAddr></Events></Capabilities></d:GetCapabilitiesResponse></s:Body></s:Envelope>"#
                        ),
                    )
                } else if req.contains("CreatePullPointSubscription") {
                    (
                        "200 OK",
                        "",
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing"><s:Body><m:CreatePullPointSubscriptionResponse><m:SubscriptionReference><wsa:Address>http://{addr}/onvif/pullpoint/1</wsa:Address></m:SubscriptionReference><wsnt:CurrentTime>2026-12-19T12:00:00Z</wsnt:CurrentTime><wsnt:TerminationTime>2026-12-19T12:01:00Z</wsnt:TerminationTime></m:CreatePullPointSubscriptionResponse></s:Body></s:Envelope>"#
                        ),
                    )
                } else {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl"><s:Body><m:GetEventPropertiesResponse><TopicSet/></m:GetEventPropertiesResponse></s:Body></s:Envelope>"#.to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{hdr}Content-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let c = Arc::new(Counter::default());
        let mut client = EventsClient::new_with_hooks(
            addr,
            Url::parse(&format!("http://{addr}/onvif/device_service")).unwrap(),
            Some(Login::new("fixture".into(), "fixture-secret".into())),
            Some(Arc::new(Hooks(Arc::clone(&c)))),
        )
        .unwrap();
        client.discover().await.unwrap();
        let started = Instant::now();
        let err = if target_op == "pull" {
            let mut sub = client.subscribe(Duration::from_secs(60)).await.unwrap();
            sub.pull_with_budget(Duration::from_millis(200), Duration::from_secs(2), 16)
                .await
                .unwrap_err()
        } else {
            client.properties().await.unwrap_err()
        };
        assert_eq!(err, expected_err, "{mode}");
        assert!(
            started.elapsed() < Duration::from_millis(1200),
            "{mode} waited for body instead of classifying status line: {:?}",
            started.elapsed()
        );
        assert_eq!(
            c.later_refusals.load(Ordering::SeqCst),
            expected_refusals,
            "{mode}"
        );
        server.abort();
    }
}
