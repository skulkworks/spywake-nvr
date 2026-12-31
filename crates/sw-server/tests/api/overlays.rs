//! The burned-in overlay rectangles fakecam's vendor interface reports reach each stream's health, and a camera
//! whose interface gives none (ONVIF only) has none.
use super::Service;
use super::analysis::{put_versioned, wait};
use super::review1::camera;
use super::setup::{Fakecam, credential};
use serde_json::{Value, json};

const PAIR: &str = "c0000000-0000-4000-8000-0000000000b1";
const VENDOR: &str = "c0000000-0000-4000-8000-0000000000b2";
const ONVIF: &str = "c0000000-0000-4000-8000-0000000000b3";

/// Configures `cam` as `id` with its management address and the right pair, recording both streams.
fn add(s: &Service, owner: &str, cam: &Fakecam, id: &str) {
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let mut value = camera(id);
    value["enabled"] = json!(true);
    value["credential_id"] = json!(PAIR);
    value["management"] = json!({
        "url": format!("http://127.0.0.1:{}/onvif/device_service", cam.http),
        "driver": "dahua",
    });
    value["endpoints"] = json!({"main":stream(0),"sub":stream(1)});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// The published health of one of the camera's streams.
fn stream(s: &Service, owner: &str, id: &str, kind: &str) -> Option<Value> {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{id}/health"),
        &[("Authorization", owner)],
        None,
    );
    (r.status == 200).then(|| r.json["value"]["streams"][kind].clone())
}

#[test]
fn a_cameras_overlay_rectangles_reach_its_health() {
    let vendor = Fakecam::start(&[]);
    let onvif = Fakecam::start(&["--onvif-only"]);
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    credential(&s, &owner, PAIR, "fixture", "fixture-secret");
    add(&s, &owner, &vendor, VENDOR);
    add(&s, &owner, &onvif, ONVIF);

    // Fakecam's vendor table: the clock at [5300, 160, 8000, 800] and the title at [100, 200, 1024, 890] of 8192.
    let fraction = |v: f64| v / 8192.;
    for kind in ["main", "sub"] {
        let rects = wait(60, "the overlay rectangles in health", || {
            let rects = stream(&s, &owner, VENDOR, kind)?["osd_rects"]
                .as_array()?
                .clone();
            (!rects.is_empty()).then_some(rects)
        });
        let find = |k: &str| rects.iter().find(|r| r["kind"] == k).unwrap().clone();
        let close = |a: &Value, b: f64| (a.as_f64().unwrap() - b).abs() < 1e-9;
        let clock = find("clock");
        assert!(close(&clock["x"], fraction(5300.)), "{kind}: {clock}");
        assert!(close(&clock["y"], fraction(160.)), "{kind}: {clock}");
        assert!(close(&clock["width"], fraction(2700.)), "{kind}: {clock}");
        assert!(close(&clock["height"], fraction(640.)), "{kind}: {clock}");
        let title = find("title");
        assert!(close(&title["x"], fraction(100.)), "{kind}: {title}");
        assert!(close(&title["width"], fraction(924.)), "{kind}: {title}");
        assert_eq!(rects.len(), 2, "{kind}: {rects:?}");
    }

    // The ONVIF-only camera names its clock without a rectangle: once its streams are live and a read has had time,
    // its health still has none.
    wait(60, "the ONVIF camera live", || {
        (stream(&s, &owner, ONVIF, "main")?["state"] == "live").then_some(())
    });
    std::thread::sleep(std::time::Duration::from_secs(4));
    for kind in ["main", "sub"] {
        let health = stream(&s, &owner, ONVIF, kind).unwrap();
        assert_eq!(health["osd_rects"], json!([]), "{kind}: {health}");
    }
    assert!(s.running());
}

/// The log lines saying how many motion cells `id`'s overlays take out of its mask.
fn masked_cells(s: &Service, id: &str) -> Vec<usize> {
    let prefix = format!("camera {id}: the motion mask leaves out ");
    s.log()
        .lines()
        .filter_map(|l| l.split_once(&prefix))
        .filter_map(|(_, rest)| rest.split(' ').next()?.parse().ok())
        .collect()
}

/// With `mask_overlays` on (the default), the analysed stream's overlay rectangles are left out
/// of its motion mask once they are read; the same rectangles handed over every second change nothing; turned off,
/// the mask lets them back in. Each change sets the mask without rebuilding the step.
#[test]
fn the_overlay_rectangles_mask_motion_in_analysis() {
    let vendor = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_HEALTH_REPUBLISH_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    credential(&s, &owner, PAIR, "fixture", "fixture-secret");
    add(&s, &owner, &vendor, VENDOR);
    let first = wait(60, "the overlays in the motion mask", || {
        masked_cells(&s, VENDOR).first().copied()
    });
    assert!(first > 0, "{}", s.log());
    // Read again and handed over every second, unchanged: the mask is not set again.
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(masked_cells(&s, VENDOR), [first], "{}", s.log());
    // Off: the overlays move motion again.
    put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{VENDOR}/analysis"),
        &json!({"mask_overlays": false}),
    );
    wait(30, "the overlays out of the motion mask", || {
        (masked_cells(&s, VENDOR) == [first, 0]).then_some(())
    });
    assert!(!s.log().contains("settings_changed"), "{}", s.log());
}

/// A camera whose login reservation cannot be saved does not hold the overlay reads of the
/// others. A trigger refuses every save of a reservation by a read (one counted refusal with no stream as its owner)
/// for camera A only, so A's streams log in and go live but A's overlay read waits for a reservation that never
/// becomes durable. The wait is bounded, A's read fails and starts its cooldown, and B's read goes ahead.
#[test]
fn a_reservation_that_cannot_be_saved_does_not_hold_another_cameras_overlay_read() {
    const OTHER: &str = "c0000000-0000-4000-8000-0000000000b4";
    let (stuck, other) = (Fakecam::start(&[]), Fakecam::start(&[]));
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    credential(&s, &owner, PAIR, "fixture", "fixture-secret");
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER test_unsaved_reservation BEFORE INSERT ON camera_auth
         WHEN NEW.camera = '{VENDOR}' COLLATE NOCASE
          AND json_extract(NEW.state, '$.owner') IS NULL
          AND json_extract(NEW.state, '$.failures') > 0
         BEGIN SELECT RAISE(ABORT, 'test: reservation not saved'); END;"
    ))
    .unwrap();
    drop(db);
    add(&s, &owner, &stuck, VENDOR);
    wait(
        60,
        "camera A's overlay read waiting for its reservation",
        || {
            s.log()
                .contains("camera retry state save deferred")
                .then_some(())
        },
    );
    add(&s, &owner, &other, OTHER);
    wait(90, "camera B's overlay rectangles in health", || {
        let rects = stream(&s, &owner, OTHER, "main")?["osd_rects"]
            .as_array()?
            .clone();
        (!rects.is_empty()).then_some(())
    });
    let log = s.log();
    assert!(
        log.contains(&format!(
            "camera {VENDOR}: overlays not read (login_wait_timed_out)"
        )),
        "{log}"
    );
    assert_eq!(
        stream(&s, &owner, VENDOR, "main").unwrap()["osd_rects"],
        json!([]),
        "{log}"
    );
    assert!(s.running());
}
