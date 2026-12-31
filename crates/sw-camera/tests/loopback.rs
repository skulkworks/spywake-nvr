//! End-to-end tests launch isolated camera processes on ephemeral loopback ports.
use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use sw_camera::{
    Error, Login,
    device::Camera,
    discover::{Method, Scan, discover},
    plan::{self, Context, Executor, Fleet, State, Target},
    settings::{Field, Settings, Value},
    vault::{Credential, MemorySecrets, Vault},
};
use uuid::Uuid;

struct Fixture {
    child: Child,
    trace: tempfile::TempDir,
    http: SocketAddr,
    ws: SocketAddr,
    rtsp_port: u16,
}
impl Fixture {
    fn start(args: &[&str]) -> Self {
        let trace = tempfile::tempdir().unwrap();
        let mut child = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tools/fakecam/camera.py"
            ))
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
        let ports: std::collections::BTreeMap<String, u16> = serde_json::from_str(&line).unwrap();
        Self {
            child,
            trace,
            http: SocketAddr::from(([127, 0, 0, 1], ports["http"])),
            rtsp_port: ports["rtsp"],
            ws: SocketAddr::from(([127, 0, 0, 1], ports["ws"])),
        }
    }
    fn events(&self) -> String {
        std::fs::read_to_string(self.trace.path().join("events")).unwrap_or_default()
    }
    async fn camera(&self) -> Camera {
        Camera::connect(
            self.http,
            Login::new("fixture".into(), "fixture-secret".into()),
            None,
        )
        .await
        .unwrap()
        .with_approved_rtsp_ports(&[self.rtsp_port])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
#[tokio::test]
async fn an_open_widget_read_cannot_update_the_mask_even_after_login() {
    let fixture = Fixture::start(&["--open-widget"]);
    let camera = fixture.camera().await;
    assert!(camera.login_proven());
    assert!(camera.overlays("p0").await.is_err());
}

fn target(camera: &Camera) -> Target<'_> {
    Target {
        context: Context {
            version: 1,
            inherited: Settings::new(),
        },
        driver: camera,
    }
}
const WINDOW: Duration = Duration::from_millis(2200);
#[tokio::test]
async fn device_workflow_and_faults() {
    let fixture = Fixture::start(&[]);
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let found = discover(
        &Scan {
            ws: Some(fixture.ws),
            bonjour: false,
            limit: Duration::from_millis(180),
            ..Default::default()
        },
        rx,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].methods.contains(&Method::Onvif));
    assert!(found[0].duplicate_key.starts_with("urn:uuid:"));
    let good = fixture.camera().await;
    let p = good.probe(WINDOW).await.unwrap();
    assert_eq!(p.choice.main.as_deref(), Some("p0"));
    assert_eq!(p.choice.sub.as_deref(), Some("p1"));
    assert!(p.warnings.contains(&"sub_under_480"));
    assert!(!p.warnings.contains(&"sub_under_720"));
    assert_eq!(
        p.streams[0]
            .measurement
            .as_ref()
            .unwrap()
            .median_key_interval_us,
        Some(500_000)
    );
    assert!(p.overlays.iter().all(|o| o.rect.is_some()));
    let id = Uuid::new_v4();
    let bad = Fixture::start(&["--fault", "ignore"]);
    let ignored = bad.camera().await;
    let other = Uuid::new_v4();
    let fleet = Fleet::from([(id, target(&good)), (other, target(&ignored))]);
    let changes = Settings::from([
        (Field::Codec, Value::Text("H265".into())),
        (Field::Resolution, Value::Size([320, 240])),
        (Field::Fps, Value::Number(12.)),
        (Field::CapKbps, Value::Number(1536.)),
        (Field::Mode, Value::Text("CBR".into())),
        (Field::Quality, Value::Number(5.)),
        (Field::GopFrames, Value::Number(6.)),
        (Field::SmartCodec, Value::Bool(true)),
        (Field::ClockOverlay, Value::Bool(false)),
        (Field::TitleOverlay, Value::Bool(false)),
        (Field::NtpServer, Value::Text("ntp.example".into())),
    ]);
    let plan = plan::preview(&fleet, &[(id, "p0".into()), (other, "p0".into())], &changes)
        .await
        .unwrap();
    assert!(plan.targets[0].fields.iter().all(|f| f.supported));
    assert_eq!(plan.targets[0].before_daily_bytes, None);
    assert_eq!(plan.targets[0].after_daily_bytes, Some(1536 * 10_800_000));
    let exec = Executor;
    let out = exec.apply(&plan, &fleet, WINDOW, |_| {}).await.unwrap();
    assert_eq!(out[0].state, State::Verified);
    assert_eq!(out[0].probe.as_ref().unwrap().codec, "H265");
    assert_eq!(out[1].state, State::Restored);
    assert_eq!(
        exec.apply(&plan, &fleet, WINDOW, |_| {}).await.unwrap_err(),
        Error::Stale
    );
    for (fault, expected) in [
        ("stop", State::Restored),
        ("drop-write", State::Restored),
        ("stop-always", State::RollbackFailed),
    ] {
        let f = Fixture::start(&["--fault", fault]);
        let c = f.camera().await;
        let fleet = Fleet::from([(id, target(&c))]);
        let changes = Settings::from([(Field::Quality, Value::Number(5.))]);
        let plan = plan::preview(&fleet, &[(id, "p0".into())], &changes)
            .await
            .unwrap();
        assert_eq!(
            exec.apply(&plan, &fleet, WINDOW, |_| {}).await.unwrap()[0].state,
            expected
        );
    }
    let side = Fixture::start(&["--fault", "side-effect"]);
    let c = side.camera().await;
    let fleet = Fleet::from([(id, target(&c))]);
    let side_plan = plan::preview(
        &fleet,
        &[(id, "p0".into())],
        &Settings::from([(Field::NtpServer, Value::Text("updated.example".into()))]),
    )
    .await
    .unwrap();
    let enabled = side_plan.targets[0]
        .fields
        .iter()
        .find(|f| f.field == Field::NtpEnabled)
        .unwrap();
    assert_eq!(enabled.before, Some(Value::Bool(false)));
    assert_eq!(enabled.requested, Value::Bool(true));
    assert!(enabled.supported);
    let out = exec
        .apply(&side_plan, &fleet, WINDOW, |_| {})
        .await
        .unwrap();
    assert_eq!(out[0].state, State::Restored);
    assert_eq!(
        out[0].differences[&Field::GopFrames].actual,
        Some(Value::Number(999.))
    );
    assert_eq!(
        sw_camera::device::Driver::read(&c, "p0")
            .await
            .unwrap()
            .settings,
        side_plan.targets[0].snapshot.settings
    );
    let onvif = Fixture::start(&["--onvif-only", "--wsse-only"]);
    let c = onvif.camera().await;
    let fleet = Fleet::from([(id, target(&c))]);
    let p = plan::preview(
        &fleet,
        &[(id, "p0".into())],
        &Settings::from([
            (Field::Quality, Value::Number(5.)),
            (Field::NtpServer, Value::Text("clock.example".into())),
            (Field::Fps, Value::Number(12.)),
            (Field::CapKbps, Value::Number(2048.)),
            (Field::GopFrames, Value::Number(6.)),
            (Field::Resolution, Value::Size([320, 240])),
            (Field::Codec, Value::Text("H265".into())),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        exec.apply(&p, &fleet, WINDOW, |_| {}).await.unwrap()[0].state,
        State::Verified
    );
    let skipped = Fixture::start(&["--fault", "skip"]);
    let c = skipped.camera().await;
    let h = c.probe(Duration::from_secs(4)).await.unwrap();
    assert!(h.streams[0].warnings.contains(&"skipped_keys"));
    for fault in ["drop", "slow"] {
        let f = Fixture::start(&["--fault", fault]);
        let start = Instant::now();
        assert!(matches!(
            Camera::connect(
                f.http,
                Login::new("fixture".into(), "fixture-secret".into()),
                None
            )
            .await,
            Err(Error::Offline)
        ));
        assert!(start.elapsed() < Duration::from_secs(8));
    }
    let locked = Fixture::start(&["--lock-after", "1"]);
    let mut vault = Vault::new(MemorySecrets::default());
    let wrong = Uuid::new_v4();
    vault
        .put(
            Credential {
                id: wrong,
                name: "test".into(),
                username: "fixture".into(),
            },
            Some("incorrect-fixture-pair"),
        )
        .unwrap();
    let scan = Uuid::new_v4();
    let error = vault
        .authenticate("fixture", scan, None, |login| async {
            Camera::connect(locked.http, login, None).await.map(drop)
        })
        .await;
    assert_eq!(error, Err(Error::Locked));
    assert_eq!(
        vault
            .authenticate("fixture", Uuid::new_v4(), None, |_| async {
                panic!("locked account must stay idle")
            })
            .await,
        Err(Error::Locked)
    );
}

#[tokio::test]
async fn authentication_policies_on_the_selected_socket() {
    let login = || Login::new("fixture".into(), "fixture-secret".into());
    for (flags, expected) in [
        (vec!["--http-auth", "basic"], Error::BasicOnly),
        (vec!["--http-auth", "malformed"], Error::LoginUnknown),
    ] {
        let f = Fixture::start(&flags);
        assert_eq!(
            Camera::connect(f.http, login(), None).await.err(),
            Some(expected)
        );
    }
    for (flags, expected) in [
        (vec!["--rtsp-auth", "basic"], Error::BasicOnly),
        (vec!["--late-basic"], Error::BasicOnly),
        (vec!["--rtsp-auth", "malformed"], Error::LoginUnknown),
        (vec!["--rtsp-reject"], Error::Refused),
        (
            vec!["--fault", "stream-offhost"],
            Error::UnsupportedEndpoint(None),
        ),
        (vec!["--rtsp-reject", "--lock-after", "1"], Error::Locked),
        (
            vec!["--stream-uri", "rtsp://127.0.0.1:1/fake"],
            Error::UnsupportedEndpoint(Some(1)),
        ),
    ] {
        let f = Fixture::start(&flags);
        assert_eq!(f.camera().await.probe(WINDOW).await.unwrap_err(), expected);
    }
    for scheme in ["dual", "basic"] {
        let f = Fixture::start(&["--http-auth", scheme, "--rtsp-auth", scheme]);
        let login = login().allow_basic();
        let c = Camera::connect(f.http, login, None)
            .await
            .unwrap()
            .with_approved_rtsp_ports(&[f.rtsp_port]);
        assert_eq!(c.probe(WINDOW).await.unwrap().streams[0].state, "live");
        let events = f.events();
        let used = if scheme == "dual" { "digest" } else { "basic" };
        for op in [
            "GetDeviceInformation",
            "cgi",
            "rtsp-DESCRIBE",
            "rtsp-SETUP",
            "rtsp-PLAY",
        ] {
            assert!(events.lines().any(|e| e == format!("{op}-{used}")));
        }
        if scheme == "dual" {
            assert!(!events.lines().any(|e| e.ends_with("-basic")));
        }
    }
}

#[tokio::test]
async fn viewer_limit_single_stream_and_overlay_mapping_follow_the_contract() {
    let f = Fixture::start(&["--viewer-limit"]);
    let health = f.camera().await.probe(WINDOW).await.unwrap();
    assert!(
        health
            .streams
            .iter()
            .all(|s| serde_json::to_value(sw_api::StreamState::Refused).unwrap() == s.state)
    );
    let f = Fixture::start(&["--onvif-only", "--single-stream"]);
    let h = f.camera().await.probe(WINDOW).await.unwrap();
    assert!(h.warnings.contains(&"no_sub") && h.warnings.contains(&"sub_under_720"));
    assert!(!h.streams[0].warnings.contains(&"sub_under_480"));
    assert!(h.streams[0].warnings.contains(&"overlays_unaligned"));
}

#[tokio::test]
async fn one_profiles_overlays_carry_the_vendor_rectangles_and_onvif_gives_none() {
    let f = Fixture::start(&[]);
    let camera = f.camera().await;
    let overlays = camera.overlays("p0").await.unwrap();
    let fraction = |r: [f64; 4]| r.map(|v| v / 8192.);
    let clock = overlays
        .iter()
        .find(|o| o.field == Field::ClockOverlay)
        .unwrap();
    assert!(clock.enabled);
    assert_eq!(clock.rect, Some(fraction([5300., 160., 8000., 800.])));
    let title = overlays
        .iter()
        .find(|o| o.field == Field::TitleOverlay)
        .unwrap();
    assert_eq!(title.rect, Some(fraction([100., 200., 1024., 890.])));
    assert_eq!(camera.overlays("p1").await.unwrap(), overlays);
    assert_eq!(camera.overlays("p9").await.unwrap_err(), Error::Stale);
    // ONVIF Media1 names the clock but gives no rectangle.
    let f = Fixture::start(&["--onvif-only"]);
    let overlays = f.camera().await.overlays("p0").await.unwrap();
    assert!(
        overlays
            .iter()
            .any(|o| o.field == Field::ClockOverlay && o.rect.is_none())
    );
    assert!(overlays.iter().all(|o| o.rect.is_none()));
}

#[tokio::test]
async fn silent_or_malformed_answers_never_count_as_a_login_refusal() {
    let login = || Login::new("fixture".into(), "fixture-secret".into());
    for (fault, expected) in [
        ("time-invalid", Error::Protocol),
        ("redirect", Error::UnsupportedEndpoint(None)),
        ("anonymous-body", Error::Offline),
        ("anonymous-body-timeout", Error::Offline),
    ] {
        let f = Fixture::start(&["--fault", fault]);
        let e = Camera::connect(f.http, login(), None).await.err();
        assert_eq!(e, Some(expected), "{fault}");
        assert!(
            f.events().lines().all(|e| e.ends_with("-anonymous")),
            "{fault}"
        );
    }
    // A missing clock bars speculative WS-Security. An independent Digest
    // challenge from GetDeviceInformation needs no clock.
    let f = Fixture::start(&["--fault", "time-challenge"]);
    let _camera = f.camera().await;
    let log = f.events();
    assert!(log.contains("GetDeviceInformation-digest"));
    assert!(!log.lines().any(|e| e.ends_with("-token")));
    assert_eq!(
        log.lines()
            .filter(|e| e.starts_with("GetSystemDateAndTime-"))
            .collect::<Vec<_>>(),
        ["GetSystemDateAndTime-anonymous"]
    );
    for (mode, flags) in [
        ("anonymous-timeout", vec!["--wsse-only"]),
        ("digest-after-timeout", vec![]),
    ] {
        let mut args = vec!["--fault", mode, "--clock-offset", "87"];
        args.extend(flags);
        let f = Fixture::start(&args);
        let _ = f.camera().await;
        let trace = f.events();
        assert_eq!(
            trace
                .lines()
                .filter(|e| *e == "GetDeviceInformation-token")
                .count(),
            1
        );
        assert_eq!(
            trace
                .lines()
                .filter(|e| *e == "GetDeviceInformation-digest")
                .count(),
            usize::from(mode == "digest-after-timeout")
        );
        assert!(
            trace
                .lines()
                .filter(|e| e.starts_with("GetSystemDateAndTime"))
                .all(|e| e.ends_with("-anonymous"))
        );
    }
    for fault in ["media-offhost", "media-offport"] {
        let f = Fixture::start(&["--fault", fault]);
        assert_eq!(
            Camera::connect(f.http, login(), None).await.err(),
            Some(Error::UnsupportedEndpoint(None))
        );
    }
    for status in ["401", "403"] {
        let f = Fixture::start(&["--reject-status", status]);
        let wrong = Login::new("fixture".into(), "incorrect-fixture".into());
        assert_eq!(
            Camera::connect(f.http, wrong, None).await.err(),
            Some(Error::Refused)
        );
        let f = Fixture::start(&["--rtsp-reject", "--reject-status", status]);
        assert_eq!(
            f.camera().await.probe(WINDOW).await.unwrap_err(),
            Error::Refused
        );
        assert_eq!(
            f.events()
                .lines()
                .filter(|e| *e == "rtsp-DESCRIBE-digest")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn timeout_after_setup_attempts_teardown() {
    use sw_camera::device::Driver;
    let f = Fixture::start(&["--fault", "play-timeout"]);
    let camera = f.camera().await;
    assert!(
        camera
            .measure("p0", Duration::from_millis(750))
            .await
            .is_err()
    );
    let trace = f.events();
    assert!(trace.contains("rtsp-SETUP-digest"));
    assert!(trace.contains("rtsp-TEARDOWN-"), "session teardown missing");
}

#[tokio::test]
async fn mismatched_wire_output_and_open_gop_restore_the_reviewed_settings() {
    for (fault, desired) in [
        (
            "wire-fps",
            Settings::from([(Field::Fps, Value::Number(12.))]),
        ),
        (
            "wire-codec",
            Settings::from([(Field::Codec, Value::Text("H265".into()))]),
        ),
        (
            "wire-size",
            Settings::from([(Field::Resolution, Value::Size([320, 240]))]),
        ),
        (
            "wire-cap",
            Settings::from([
                (Field::Mode, Value::Text("CBR".into())),
                (Field::CapKbps, Value::Number(1536.)),
            ]),
        ),
        (
            "open-gap",
            Settings::from([(Field::GopFrames, Value::Number(4.))]),
        ),
    ] {
        let f = Fixture::start(&["--fault", fault]);
        let c = f.camera().await;
        let id = Uuid::new_v4();
        let fleet = Fleet::from([(id, target(&c))]);
        let p = plan::preview(&fleet, &[(id, "p0".into())], &desired)
            .await
            .unwrap();
        let o = Executor.apply(&p, &fleet, WINDOW, |_| {}).await.unwrap();
        assert_eq!(o[0].state, State::Restored, "{fault}");
    }
}

#[tokio::test]
async fn packet_loss_preserves_evidence_of_a_long_key_interval() {
    use sw_camera::device::Driver;
    let f = Fixture::start(&["--fault", "rtp-loss"]);
    let m = f
        .camera()
        .await
        .measure("p0", Duration::from_secs(3))
        .await
        .unwrap();
    assert!(m.longest_key_interval_us.is_some_and(|us| us >= 1_500_000));
}

#[tokio::test]
async fn channel_specific_capabilities_go_to_the_right_profile() {
    use sw_camera::device::Driver;
    let f = Fixture::start(&["--second-channel"]);
    let c = f.camera().await;
    let a = c.read("p0").await.unwrap();
    let b = c.read("p1").await.unwrap();
    assert!(a.supports(Field::Fps, &Value::Number(20.)));
    assert!(!b.supports(Field::Fps, &Value::Number(20.)));
    assert!(b.supports(Field::Fps, &Value::Number(13.)));
    assert!(f.events().contains("caps-1"));
}

#[tokio::test]
async fn probe_requires_explicit_approval_before_contacting_a_nonstandard_rtsp_port() {
    let f = Fixture::start(&[]);
    assert_ne!(f.rtsp_port, f.http.port());
    assert_ne!(f.rtsp_port, 554);
    let camera = Camera::connect(
        f.http,
        Login::new("fixture".into(), "fixture-secret".into()),
        None,
    )
    .await
    .unwrap();
    let error = camera.probe(WINDOW).await.unwrap_err();
    assert_eq!(error, Error::UnsupportedEndpoint(Some(f.rtsp_port)));
    assert_eq!(
        error.to_string(),
        format!("unsupported endpoint: RTSP port {}", f.rtsp_port)
    );
    assert!(!f.events().lines().any(|e| e.starts_with("rtsp-")));
}

#[tokio::test]
async fn approving_the_fixture_stream_port_allows_a_live_probe() {
    let f = Fixture::start(&[]);
    let health = f.camera().await.probe(WINDOW).await.unwrap();
    assert!(health.streams.iter().any(|s| s.state == "live"));
    assert!(f.events().contains("rtsp-DESCRIBE-digest"));
}

#[tokio::test]
async fn standard_rtsp_port_is_accepted_without_an_approval_list() {
    for uri in ["rtsp://127.0.0.1/video", "rtsp://127.0.0.1:554/video"] {
        let f = Fixture::start(&["--stream-uri", uri]);
        let camera = Camera::connect(
            f.http,
            Login::new("fixture".into(), "fixture-secret".into()),
            None,
        )
        .await
        .unwrap();
        let profiles = camera.profiles().await.unwrap();
        assert!(!profiles.is_empty());
        assert!(
            profiles
                .iter()
                .all(|p| p.uri.as_ref().unwrap().port().unwrap_or(554) == 554)
        );
    }
}

#[tokio::test]
async fn refused_security_token_ends_the_exchange_before_digest() {
    for flags in [
        vec!["--wsse-only", "--reject-status", "401"],
        vec!["--fault", "anonymous-timeout", "--reject-status", "401"],
    ] {
        let f = Fixture::start(&flags);
        assert_eq!(
            Camera::connect(
                f.http,
                Login::new("fixture".into(), "incorrect-fixture".into()),
                None
            )
            .await
            .err(),
            Some(Error::Refused)
        );
        let log = f.events();
        assert_eq!(
            log.lines()
                .filter(|s| *s == "GetDeviceInformation-token")
                .count(),
            1
        );
        assert!(!log.contains("GetDeviceInformation-digest"));
    }
}
#[tokio::test]
async fn concurrent_calls_share_the_rtsp_refusal_or_lockout() {
    for (limit, expected) in [("2", Error::Refused), ("1", Error::Locked)] {
        let f = Fixture::start(&["--rtsp-reject", "--lock-after", limit]);
        let camera = f.camera().await;
        let (a, b) = tokio::join!(camera.probe(WINDOW), camera.probe(WINDOW));
        assert_eq!(a.unwrap_err(), expected);
        assert_eq!(b.unwrap_err(), expected);
        let log = f.events();
        assert_eq!(
            log.lines().filter(|e| *e == "rtsp-DESCRIBE-digest").count(),
            1
        );
        assert_eq!(camera.profiles().await.unwrap_err(), expected);
        assert_eq!(f.events(), log);
    }
}

#[tokio::test]
async fn concurrent_http_calls_send_one_refused_login_until_explicit_recovery() {
    use sw_camera::device::Driver;
    let fixture = Fixture::start(&["--fault", "refuse-keyframe"]);
    let mut camera = fixture.camera().await;
    let (a, b) = tokio::join!(camera.keyframe("p0"), camera.keyframe("p1"));
    assert_eq!(a, Err(Error::Refused));
    assert_eq!(b, Err(Error::Refused));
    let before = fixture.events();
    assert_eq!(
        before
            .lines()
            .filter(|e| *e == "SetSynchronizationPoint-digest")
            .count(),
        1
    );
    assert_eq!(camera.profiles().await.unwrap_err(), Error::Refused);
    assert_eq!(fixture.events(), before);
    camera.clear_login_stop();
    assert!(camera.profiles().await.is_ok());
}

#[tokio::test]
async fn missing_clock_and_anonymous_timeout_send_no_login() {
    let f = Fixture::start(&["--fault", "time-404-timeout"]);
    assert_eq!(
        Camera::connect(
            f.http,
            Login::new("fixture".into(), "fixture-secret".into()),
            None
        )
        .await
        .err(),
        Some(Error::Offline)
    );
    let events = f.events();
    assert!(events.contains("GetDeviceInformation-anonymous"));
    assert!(events.lines().all(|e| e.ends_with("-anonymous")));
}

#[tokio::test]
async fn alternate_rtsp_origins_and_teardown_outcomes() {
    use sw_camera::device::Driver;
    for (mode, error) in [
        ("normal", None),
        ("close", None),
        ("refuse", Some(Error::Refused)),
        ("lock", Some(Error::Locked)),
    ] {
        let f = Fixture::start(&["--teardown", mode, "--alternate-origin"]);
        let c = f.camera().await;
        let result = c.measure("p0", WINDOW).await;
        assert!(f.events().contains("rtsp-TEARDOWN-digest"), "{mode}");
        if let Some(e) = error {
            assert_eq!(result.unwrap_err(), e);
            let events = f.events();
            assert_eq!(c.profiles().await.unwrap_err(), e);
            assert_eq!(f.events(), events);
        } else {
            let m = result.unwrap();
            assert!(m.frames > 0 && m.fps.is_some() && m.size.is_some());
        }
    }
}

#[tokio::test]
async fn ntp_address_writes_follow_the_reviewed_enable_flag() {
    use sw_camera::device::Driver;
    let f = Fixture::start(&[]);
    let c = f.camera().await;
    let id = Uuid::new_v4();
    let fleet = Fleet::from([(id, target(&c))]);
    let profiles = [(id, "p0".to_owned())];
    let rates = [(profiles[0].clone(), 125_000)].into();
    let mut fields = Settings::from([(Field::NtpServer, Value::Text("clock.example".into()))]);
    let review = plan::preview_measured(&fleet, &profiles, &fields, &rates)
        .await
        .unwrap();
    assert_eq!(review.targets[0].fields.len(), 2);
    assert_eq!(
        review.targets[0].before_daily_bytes,
        review.targets[0].after_daily_bytes
    );
    c.write("p0", &fields).await.unwrap();
    assert_eq!(
        c.read("p0").await.unwrap().settings[&Field::NtpEnabled],
        Value::Bool(false)
    );
    fields.insert(Field::NtpEnabled, Value::Bool(false));
    let review = plan::preview(&fleet, &profiles, &fields).await.unwrap();
    assert_eq!(
        review.targets[0]
            .fields
            .iter()
            .find(|f| f.field == Field::NtpEnabled)
            .unwrap()
            .requested,
        Value::Bool(false)
    );
    c.write(
        "p0",
        &Settings::from([(Field::NtpEnabled, Value::Bool(true))]),
    )
    .await
    .unwrap();
    fields.remove(&Field::NtpEnabled);
    let review = plan::preview(&fleet, &profiles, &fields).await.unwrap();
    assert_eq!(review.targets[0].fields.len(), 1);
    assert_eq!(review.targets[0].fields[0].field, Field::NtpServer);
}

#[tokio::test]
async fn inconclusive_authenticated_replies_stop_subsequent_calls() {
    use sw_camera::device::Driver;
    for fault in ["keyframe-body", "keyframe-invalid", "keyframe-scheme"] {
        let fixture = Fixture::start(&["--fault", fault]);
        let camera = fixture.camera().await;
        assert_eq!(camera.keyframe("p0").await, Err(Error::LoginUnknown));
        let trace = fixture.events();
        assert_eq!(camera.profiles().await.unwrap_err(), Error::LoginUnknown);
        assert_eq!(fixture.events(), trace);
    }
}

#[tokio::test]
async fn a_silent_bootstrap_isolates_soap_and_preserves_the_cgi_challenge_connection() {
    let f = Fixture::start(&[
        "--fault",
        "anonymous-timeout-reuse",
        "--wsse-only",
        "--clock-offset",
        "87",
        "--single-stream",
    ]);
    let health = f.camera().await.probe(WINDOW).await.unwrap();
    assert_eq!(health.streams[0].state, "live");
    let audit = f.events();
    let first: Vec<_> = audit.lines().take(6).collect();
    assert_eq!(
        first,
        [
            "GetSystemDateAndTime-anonymous",
            "GetDeviceInformation-anonymous",
            "GetDeviceInformation-token",
            "GetCapabilities-token",
            "cgi-anonymous",
            "cgi-digest"
        ]
    );
    assert_eq!(
        audit
            .lines()
            .filter(|e| *e == "GetDeviceInformation-token")
            .count(),
        1
    );
    assert!(!audit.contains("cgi-reused-closed"));
    assert!(audit.contains("rtsp-PLAY-digest"));
}

#[tokio::test]
async fn stalled_digest_challenge_leads_to_one_digest_login_and_live_video() {
    let f = Fixture::start(&["--fault", "challenge-body-timeout", "--single-stream"]);
    let c = f.camera().await;
    let health = c.probe(WINDOW).await.unwrap();
    assert_eq!(health.streams[0].state, "live");
    let log = f.events();
    assert_eq!(
        log.lines()
            .filter(|e| e.starts_with("GetDeviceInformation-"))
            .collect::<Vec<_>>(),
        [
            "GetDeviceInformation-anonymous",
            "GetDeviceInformation-digest"
        ]
    );
    assert!(!log.lines().any(|e| e.ends_with("-token")));
}

#[tokio::test]
async fn incomplete_401_bodies_preserve_challenge_policy_and_lockouts() {
    let login = || Login::new("fixture".into(), "fixture-secret".into());
    for (fault, scheme, expected) in [
        ("challenge-body-timeout", "basic", Error::BasicOnly),
        ("challenge-body-timeout", "missing", Error::LoginUnknown),
        ("challenge-body-timeout", "malformed", Error::LoginUnknown),
        ("challenge-lock-body", "digest", Error::Locked),
    ] {
        let f = Fixture::start(&["--fault", fault, "--http-auth", scheme]);
        assert_eq!(
            Camera::connect(f.http, login(), None).await.err(),
            Some(expected),
            "{scheme}"
        );
        assert!(f.events().lines().all(|step| step.ends_with("-anonymous")));
    }

    for (fault, scheme) in [
        ("challenge-body-timeout", "basic"),
        ("challenge-body", "digest"),
    ] {
        let f = Fixture::start(&["--fault", fault, "--http-auth", scheme]);
        Camera::connect(f.http, login().allow_basic(), None)
            .await
            .unwrap();
        assert_eq!(
            f.events()
                .lines()
                .filter(|step| step.starts_with("GetDeviceInformation-"))
                .collect::<Vec<_>>(),
            [
                "GetDeviceInformation-anonymous",
                &format!("GetDeviceInformation-{scheme}")
            ]
        );
    }
}
