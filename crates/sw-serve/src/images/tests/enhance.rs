//! `GET /v0/cameras/{id}/enhanced` with a maker that says what it was given (the harness is the parent module's).

use super::*;
use crate::enhance::{
    Decoder, EnhanceMaker, EnhanceModel, Enhanced, NotEnhanced, Part, Until, WAITING,
};
use sw_media::StreamKind;

/// A decode it was asked for: the picture's time and width, and the part.
type Asked = (i64, u16, Part);

struct Enlarging {
    model: Mutex<EnhanceModel>,
    asked: Mutex<Vec<Asked>>,
    /// How wide the last one's answer might be.
    wide: Mutex<Option<u32>>,
    hold: Option<Hold>,
    /// What was sent to it.
    sent: Mutex<Vec<(usize, Part)>>,
    /// Whether each was still waited for once it was let go on.
    waited_for: Mutex<Vec<bool>>,
}

impl Enlarging {
    fn new(model: EnhanceModel, hold: Option<Hold>) -> Arc<Enlarging> {
        Arc::new(Enlarging {
            model: Mutex::new(model),
            asked: Mutex::new(Vec::new()),
            wide: Mutex::default(),
            hold,
            sent: Mutex::default(),
            waited_for: Mutex::default(),
        })
    }
}

impl EnhanceMaker for Enlarging {
    fn model(&self) -> EnhanceModel {
        *self.model.lock().unwrap()
    }

    fn fits(&self, width: u16, _height: u16, part: Part) -> bool {
        part[2] * f64::from(width) <= 1920.0
    }

    fn enhance(
        &self,
        units: &[sw_media::AccessUnit],
        target: usize,
        part: Part,
        wide: Option<u32>,
        _decoder: Decoder,
        until: &Until,
    ) -> std::result::Result<Enhanced, NotEnhanced> {
        if let Some((started, held)) = &self.hold {
            started.lock().unwrap().send(()).unwrap();
            held.lock().unwrap().recv().unwrap();
        }
        self.waited_for.lock().unwrap().push(!until.is_over());
        *self.wide.lock().unwrap() = wide;
        let unit = &units[target];
        let width = unit.parameters.width;
        self.asked.lock().unwrap().push((unit.wall_us, width, part));
        Ok(Enhanced {
            image: crate::FrameImage {
                width: 960,
                height: 540,
                media_type: "image/jpeg",
                bytes: b"enlarged".to_vec(),
            },
            part,
        })
    }

    fn enhance_sent(
        &self,
        sent: &[u8],
        part: Part,
        _wide: Option<u32>,
        _until: &Until,
    ) -> std::result::Result<Enhanced, NotEnhanced> {
        self.sent.lock().unwrap().push((sent.len(), part));
        if sent.starts_with(b"no picture") {
            return Err(NotEnhanced::Unreadable);
        }
        Ok(Enhanced {
            image: crate::FrameImage {
                width: 960,
                height: 540,
                media_type: "image/jpeg",
                bytes: b"enlarged".to_vec(),
            },
            part,
        })
    }
}

const PART: &str = "x=0.25&y=0.5&w=0.125&h=0.125";

fn path(at_us: i64, part: &str) -> String {
    format!("/v0/cameras/{CAM_A}/enhanced?at_us={at_us}&{part}")
}

async fn harness(maker: Arc<Enlarging>) -> Harness {
    let h = Harness::new(true).await;
    h.add_camera(CAM_A, "Front").await;
    h.server.set_enhance_maker(maker);
    h
}

/// Pictures every 100 ms of a stream `width` wide, `from` to `to` tenths of a second after `MAIN_T0`.
async fn publish(h: &Harness, streams: &[(StreamKind, u16, u64, u64)]) {
    let name = h.stream_name(CAM_A).await;
    let buses = streams
        .iter()
        .map(|&(kind, width, from, to)| {
            let bus = sw_ingest::PacketBus::new(0);
            for n in from..to {
                let mut unit = main_unit(n + 1, n == from, MAIN_T0 + n as i64 * SEC / 10);
                unit.parameters = Arc::new(sw_media::Parameters {
                    width,
                    height: width / 16 * 9,
                    ..(*unit.parameters).clone()
                });
                bus.publish(unit);
            }
            let key = sw_media::StreamKey::new(&name, kind).unwrap();
            (key.to_string(), bus)
        })
        .collect();
    h.server.shared().recorder.publish(buses, vec![]);
}

#[tokio::test]
async fn the_capability_is_listed_only_with_a_maker() {
    let h = Harness::new(true).await;
    let listed = |info: serde_json::Value| {
        let all = info["capabilities"].as_array().unwrap().clone();
        all.iter().any(|c| c == sw_api::CAMERAS_ENHANCE)
    };
    assert!(!listed(h.get_owner("/v0/info", &[]).await.json()));
    h.add_camera(CAM_A, "Front").await;
    let refused = h.get_owner(&path(MAIN_T0, PART), &[]).await;
    assert_eq!(refused.json()["code"], "unsupported_feature");
    h.server
        .set_enhance_maker(Enlarging::new(EnhanceModel::Ready, None));
    assert!(listed(h.get_owner("/v0/info", &[]).await.json()));
}

/// A live picture's part comes from the client: for whoever may see the camera live, in the answer a recorded one has, and
/// within its limits.
#[tokio::test]
async fn a_part_the_client_sends_is_enlarged_for_whoever_may_see_the_camera() {
    let maker = Enlarging::new(EnhanceModel::Ready, None);
    let h = harness(maker.clone()).await;
    let grant = |live, playback| {
        vec![PutGrant {
            camera_id: id(CAM_A),
            live,
            playback,
            sound: false,
            talk: false,
        }]
    };
    let (live, ..) = h.issue_viewer(grant(true, false)).await;
    let (recordings, ..) = h.issue_viewer(grant(false, true)).await;
    let jpeg = "image/jpeg";
    let large = vec![0; crate::enhance::LARGEST_SENT + 1];
    let path = |part: &str| path(MAIN_T0, part);
    for (bearer, part, kind, body, status) in [
        (&live, PART, jpeg, b"a picture".as_slice(), 200),
        (&recordings, PART, jpeg, b"a picture", 404),
        (&live, PART, "image/png", b"a picture", 422),
        (&live, PART, jpeg, b"no picture", 422),
        (&live, "x=0.5&y=0&w=0.6&h=0.1", jpeg, b"a picture", 422),
        (&live, PART, jpeg, &large, 413),
        // Only whether the model is there.
        (&live, PART, jpeg, b"", 204),
    ] {
        let r = h
            .post_bearer(bearer, &path(part), &[("content-type", kind)], body)
            .await;
        assert_eq!(r.status, status, "{part} {kind} {} bytes", body.len());
        if status == 200 {
            assert_eq!(r.body.as_ref(), b"enlarged");
            for (name, value) in [
                ("cache-control", "no-store"),
                ("x-picture-us", &MAIN_T0.to_string()),
                ("x-enhanced-part", "0.2500000,0.5000000,0.1250000,0.1250000"),
            ] {
                assert_eq!(r.header(name), Some(value), "{name}");
            }
        }
    }
    let sent = maker.sent.lock().unwrap();
    assert_eq!(sent[0], (9, [0.25, 0.5, 0.125, 0.125]));
    // The other one was no picture.
    assert_eq!(sent.len(), 2);
}

#[tokio::test]
async fn the_main_picture_of_the_moment_is_enlarged_and_nothing_is_kept() {
    let maker = Enlarging::new(EnhanceModel::Ready, None);
    let h = harness(maker.clone()).await;
    publish(
        &h,
        &[
            (StreamKind::Main, 3840, 0, 40),
            (StreamKind::Sub, 640, 0, 40),
        ],
    )
    .await;
    let r = h.get_owner(&path(MAIN_T0 + 2_540_000, PART), &[]).await;
    assert_eq!((r.status, r.body.as_ref()), (200, b"enlarged".as_ref()));
    for (name, value) in [
        ("content-type", "image/jpeg"),
        ("cache-control", "no-store"),
        ("x-picture-stream", "main"),
        ("x-picture-us", &(MAIN_T0 + 2_500_000).to_string()),
        ("x-enhanced-part", "0.2500000,0.5000000,0.1250000,0.1250000"),
        ("x-enhanced-size", "960x540"),
    ] {
        assert_eq!(r.header(name), Some(value), "{name}");
    }
    assert_eq!(
        *maker.asked.lock().unwrap(),
        vec![(MAIN_T0 + 2_500_000, 3840, [0.25, 0.5, 0.125, 0.125])]
    );
    // As wide as the client shows it, and never too small to be saved.
    assert_eq!(*maker.wide.lock().unwrap(), None);
    for (shown, wide) in [(2556, 2556), (390, 1280)] {
        let part = format!("{PART}&shown_width={shown}");
        h.get_owner(&path(MAIN_T0 + 2_540_000, &part), &[]).await;
        assert_eq!(*maker.wide.lock().unwrap(), Some(wide));
    }
}

#[tokio::test]
async fn another_moment_is_never_given_for_the_one_asked() {
    let maker = Enlarging::new(EnhanceModel::Ready, None);
    let h = harness(maker.clone()).await;
    // The main stream is there from 2 s to 3.9 s, as with a camera that records it only for events.
    publish(
        &h,
        &[
            (StreamKind::Main, 3840, 20, 40),
            (StreamKind::Sub, 640, 0, 60),
        ],
    )
    .await;
    for (at, stream, width) in [
        (500_000, "sub", 640),
        // Within a second of the main stream's first picture, and still another moment.
        (1_200_000, "sub", 640),
        // Less than half a second from it is another moment too.
        (1_700_000, "sub", 640),
        (4_300_000, "sub", 640),
        // Between it and the next picture, and what the streams' times differ by, it is the same one.
        (1_800_000, "main", 3840),
        (2_500_000, "main", 3840),
        (4_050_000, "main", 3840),
        // The nearer one, up to half a second from the last.
        (6_350_000, "sub", 640),
    ] {
        let r = h.get_owner(&path(MAIN_T0 + at, PART), &[]).await;
        assert_eq!(r.header("x-picture-stream"), Some(stream), "{at}");
        assert_eq!(maker.asked.lock().unwrap().last().unwrap().1, width);
    }
    let given = maker.asked.lock().unwrap().len();
    let ahead = sw_ingest::wall_clock_us() + 60 * SEC;
    for at in [MAIN_T0 + 6_500_000, MAIN_T0 - 60 * SEC, ahead] {
        let asked = std::time::Instant::now();
        let gone = h.get_owner(&path(at, PART), &[]).await;
        assert_eq!(
            (gone.status, &gone.json()["code"]),
            (409, &json!("footage_gone"))
        );
        // One that is still to come is not waited for.
        assert!(asked.elapsed() < std::time::Duration::from_secs(1));
    }
    assert_eq!(maker.asked.lock().unwrap().len(), given);
}

#[tokio::test]
async fn what_cannot_be_enlarged_is_refused_with_its_reason() {
    let maker = Enlarging::new(EnhanceModel::Ready, None);
    let h = harness(maker.clone()).await;
    publish(&h, &[(StreamKind::Main, 3840, 0, 40)]).await;
    for (part, status, code) in [
        ("x=0&y=0&w=0.9&h=0.9", 413, "too_large"),
        ("x=0.5&y=0&w=0.6&h=0.1", 422, "invalid_value"),
        ("x=0&y=0&w=0&h=0.1", 422, "invalid_value"),
        ("x=NaN&y=0&w=0.1&h=0.1", 422, "invalid_value"),
        ("x=0&y=0&w=0.1", 400, "malformed"),
    ] {
        let r = h.get_owner(&path(MAIN_T0 + SEC, part), &[]).await;
        assert_eq!(
            (r.status, &r.json()["code"]),
            (status, &json!(code)),
            "{part}"
        );
    }
    for (model, code) in [
        (EnhanceModel::Fetching, "enhance_preparing"),
        (EnhanceModel::Failed, "enhance_no_model"),
    ] {
        *maker.model.lock().unwrap() = model;
        let r = h.get_owner(&path(MAIN_T0 + SEC, PART), &[]).await;
        assert_eq!((r.status, &r.json()["code"]), (409, &json!(code)));
    }
}

#[tokio::test]
async fn only_somebody_who_may_play_the_recordings_gets_one() {
    let maker = Enlarging::new(EnhanceModel::Ready, None);
    let h = harness(maker.clone()).await;
    publish(&h, &[(StreamKind::Main, 3840, 0, 40)]).await;
    for (playback, status) in [(false, 404), (true, 200)] {
        let grants = vec![PutGrant {
            camera_id: id(CAM_A),
            live: true,
            playback,
            sound: false,
            talk: false,
        }];
        let (bearer, ..) = h.issue_viewer(grants).await;
        let r = h.get_bearer(&bearer, &path(MAIN_T0 + SEC, PART), &[]).await;
        assert_eq!(r.status, status);
    }
    assert_eq!(maker.asked.lock().unwrap().len(), 1);
}

#[test]
fn the_small_stream_is_used_when_the_main_one_cannot_be_read() {
    let group = |off_us: i64| crate::renditions::Group {
        units: vec![main_unit(1, true, MAIN_T0 + off_us)],
        target: 0,
        from: crate::renditions::Origin::Ring,
    };
    let kind = |main, small| crate::enhance::nearer(main, small, MAIN_T0).map(|g| g.1);
    let unread = || Err(Error::Unavailable);
    assert!(matches!(
        kind(unread(), Ok(Some(group(0)))),
        Ok(StreamKind::Sub)
    ));
    assert!(matches!(
        kind(Ok(Some(group(400_000))), unread()),
        Ok(StreamKind::Main)
    ));
    // Why there is none: it could not be read, or it is not there.
    assert!(matches!(kind(unread(), Ok(None)), Err(Error::Unavailable)));
    assert!(matches!(
        kind(Ok(Some(group(600_000))), Ok(None)),
        Err(Error::Rule("footage_gone"))
    ));
}

// Two threads, as below.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_is_given_up_is_told_to_stop() {
    let (release, held) = std::sync::mpsc::channel();
    let (started, starts) = std::sync::mpsc::channel();
    let hold = (Mutex::new(started), Mutex::new(held));
    let maker = Enlarging::new(EnhanceModel::Ready, Some(hold));
    let h = Arc::new(harness(maker.clone()).await);
    publish(&h, &[(StreamKind::Main, 3840, 0, 40)]).await;
    let ask = || {
        let h = h.clone();
        tokio::spawn(async move { h.get_owner(&path(MAIN_T0 + SEC, PART), &[]).await.status })
    };
    let second = std::time::Duration::from_secs(5);
    let first = ask();
    starts.recv_timeout(second).unwrap();
    first.abort();
    assert!(first.await.is_err());
    // The connection's end is heard a moment later.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    release.send(()).unwrap();
    // Its turn is free again, for one that is waited for.
    let next = ask();
    starts.recv_timeout(second).unwrap();
    release.send(()).unwrap();
    assert_eq!(next.await.unwrap(), 200);
    assert_eq!(*maker.waited_for.lock().unwrap(), [false, true]);
}

// Two threads: the test waits on the maker's channel while a request goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_is_made_at_a_time_and_too_many_waiting_are_turned_away() {
    let (release, held) = std::sync::mpsc::channel();
    let (started, starts) = std::sync::mpsc::channel();
    let maker = Enlarging::new(
        EnhanceModel::Ready,
        Some((Mutex::new(started), Mutex::new(held))),
    );
    let h = Arc::new(harness(maker.clone()).await);
    publish(&h, &[(StreamKind::Main, 3840, 0, 40)]).await;
    let asks: Vec<_> = (0..=WAITING)
        .map(|_| {
            let h = h.clone();
            tokio::spawn(async move { h.get_owner(&path(MAIN_T0 + SEC, PART), &[]).await.status })
        })
        .collect();
    let second = std::time::Duration::from_secs(5);
    starts.recv_timeout(second).unwrap();
    // Asked before that, one more would take a place itself, and what is released below with it.
    while !h.server.shared().enhances.full() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // What is sent then isn't even read: it would be too large.
    let (bearer, ..) = h
        .issue_viewer(vec![PutGrant {
            camera_id: id(CAM_A),
            live: true,
            playback: false,
            sound: false,
            talk: false,
        }])
        .await;
    let large = futures_util::stream::iter(
        (0..7).map(|_| Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0; 1 << 20]))),
    );
    let peer = Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let unread = h
        .send(
            Method::POST,
            peer,
            Some(&bearer),
            &path(MAIN_T0, PART),
            &[("content-type", "image/jpeg")],
            Body::from_stream(large),
        )
        .await;
    assert_eq!(unread.status, 429);
    // Every place is taken: refused at once, with when to ask again.
    let refused = h.get_owner(&path(MAIN_T0 + SEC, PART), &[]).await;
    assert_eq!(
        (refused.status, refused.header("retry-after")),
        (429, Some("2"))
    );
    assert!(starts.try_recv().is_err(), "two at once");
    for _ in 0..=WAITING {
        release.send(()).unwrap();
    }
    for ask in asks {
        assert_eq!(ask.await.unwrap(), 200);
    }
}
