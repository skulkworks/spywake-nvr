//! Full-size timed stills captured from each camera's main stream on a wall-clock timer,
//! served through `/v0/cameras/{id}/stills`, `/stills/{time_us}`, `/stills/nearest`, reported in
//! `/v0/status`, and purged on camera removal. Runs against the real server binary and synthetic
//! loopback fakecams. Pictures are never viewed; only sizes, types, headers and counts are checked.
use super::Service;
use super::analysis::{CAMERA_A, CAMERA_B, SEC, add_camera_with, now_us, wait};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::time::Duration;

const CAMERA_C: &str = "00000000-0000-4000-8000-00000000000c";

/// A lossy WebP's size, from its `VP8 ` chunk's frame header (RFC 9649 section 2.5 and RFC 6386 section 9.1).
fn webp_size(bytes: &[u8]) -> (u16, u16) {
    assert!(
        bytes.starts_with(b"RIFF") && &bytes[8..16] == b"WEBPVP8 ",
        "not a lossy WebP"
    );
    let le = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) & 0x3fff;
    (le(26), le(28))
}

fn status(s: &Service, owner: &str) -> Value {
    let r = s.request("GET", "/v0/status", &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{}", r.json);
    r.json
}

fn timed_status(st: &Value, camera: &str) -> Option<Value> {
    st["timed_stills"]
        .as_array()?
        .iter()
        .find(|row| row["camera_id"] == camera)
        .cloned()
}

#[test]
fn timed_stills_capture_list_get_nearest_size_and_status() {
    // Runs WITHOUT a detector model installed: timed stills work independently of analysis.
    let mut s = Service::with_env(&[("SW_TEST_TIMED_STILLS_CADENCE_MS", "1000")]);
    let (_, owner) = s.owner();

    let info = s.request("GET", "/v0/info", &[("Authorization", &owner)], None);
    assert_eq!(info.status, 200);
    let caps = info.json["capabilities"].as_array().unwrap();
    assert!(
        caps.contains(&json!("stills.timed")),
        "stills.timed advertised even without a detector model: {caps:?}"
    );

    let cam_a = Fakecam::start(&["--main-size", "2560x1440", "--main-codec", "H264"]);
    let cam_b = Fakecam::start(&["--main-size", "1280x720", "--main-codec", "H264"]);
    let cam_c = Fakecam::start(&["--main-size", "1280x720", "--main-codec", "H264"]);

    let enabled_main = json!([
        {"key": "mode", "value": "off"},
        {"key": "timed_stills", "value": {"every_s": 10}}
    ]);
    let off_main = json!([
        {"key": "mode", "value": "off"},
        {"key": "timed_stills", "value": {"every_s": 0}}
    ]);
    add_camera_with(
        &s,
        &owner,
        &cam_a,
        1,
        CAMERA_A,
        enabled_main.clone(),
        json!([]),
    );
    add_camera_with(&s, &owner, &cam_b, 2, CAMERA_B, enabled_main, json!([]));
    add_camera_with(&s, &owner, &cam_c, 3, CAMERA_C, off_main, json!([]));

    // Wait for at least two stills on both A and B.
    let (items_a, items_b) = wait(30, "timed stills for cameras A and B", || {
        let to = now_us() + 60 * SEC;
        let ra = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/stills?from=0&to={to}"),
            &[("Authorization", &owner)],
            None,
        );
        let rb = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_B}/stills?from=0&to={to}"),
            &[("Authorization", &owner)],
            None,
        );
        if ra.status != 200 || rb.status != 200 {
            return None;
        }
        let ia = ra.json["items"].as_array()?.clone();
        let ib = rb.json["items"].as_array()?.clone();
        (ia.len() >= 2 && ib.len() >= 2).then_some((ia, ib))
    });

    // Camera A (2560x1440) is capped at 1920x1080; Camera B (1280x720) is never enlarged.
    let first_a = &items_a[0];
    assert_eq!(
        (first_a["width"].as_u64(), first_a["height"].as_u64()),
        (Some(1920), Some(1080))
    );
    let first_b = &items_b[0];
    assert_eq!(
        (first_b["width"].as_u64(), first_b["height"].as_u64()),
        (Some(1280), Some(720))
    );
    // Oldest first.
    assert!(items_a[0]["time_us"].as_i64().unwrap() < items_a[1]["time_us"].as_i64().unwrap());

    // Exact fetch on A (wait briefly for startup ImagesProbe to observe the newly marked directory):
    // WebP, immutable cache, exact pixel dimensions.
    let ts_a = first_a["time_us"].as_i64().unwrap();
    let img_a = wait(
        15,
        "image directory verified for GET /stills/{time_us}",
        || {
            let r = s.request(
                "GET",
                &format!("/v0/cameras/{CAMERA_A}/stills/{ts_a}"),
                &[("Authorization", &owner)],
                None,
            );
            (r.status == 200).then_some(r)
        },
    );
    assert_eq!(img_a.header("Content-Type"), Some("image/webp"));
    assert_eq!(
        img_a.header("Cache-Control"),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(img_a.header("X-Still-Us"), Some(ts_a.to_string().as_str()));
    assert_eq!(webp_size(&img_a.bytes), (1920, 1080));

    // Exact fetch on B: never enlarged.
    let ts_b = first_b["time_us"].as_i64().unwrap();
    let img_b = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_B}/stills/{ts_b}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(img_b.status, 200);
    assert_eq!(webp_size(&img_b.bytes), (1280, 720));

    // Nearest fetch within one cadence step.
    let near = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}/stills/nearest?t={}", ts_a + 100_000),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(near.status, 200);
    assert!(near.header("X-Still-Us").is_some());
    assert_eq!(webp_size(&near.bytes), (1920, 1080));

    // Camera C (timed stills off) has 0 stills.
    let rc = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA_C}/stills?from=0&to={}",
            now_us() + 60 * SEC
        ),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(rc.status, 200);
    assert_eq!(rc.json["items"].as_array().unwrap().len(), 0);

    // /status reports per-camera timed-still figures and counts bytes in image storage.
    let st = wait(25, "/status timed_stills figures", || {
        let st = status(&s, &owner);
        let a = timed_status(&st, CAMERA_A)?;
        let b = timed_status(&st, CAMERA_B)?;
        (a["count"].as_u64().unwrap_or(0) >= 2
            && a["bytes"].as_u64().unwrap_or(0) > 0
            && a["newest_us"].is_number()
            && b["count"].as_u64().unwrap_or(0) >= 2
            && st["data_images"]["images_bytes"].as_u64().unwrap_or(0) > 0)
            .then_some(st)
    });
    let c_row = timed_status(&st, CAMERA_C).expect("camera C row in status");
    assert_eq!(c_row["count"].as_u64(), Some(0));
    assert_eq!(c_row["bytes"].as_u64(), Some(0));
    assert!(c_row["newest_us"].is_null());
}

#[test]
fn held_timed_still_skips_next_tick_and_never_blocks_thumb1_frame() {
    let mut s = Service::with_env(&[
        ("SW_TEST_TIMED_STILLS_CADENCE_MS", "500"),
        ("SW_TEST_RENDITION_HOLD", "1"),
    ]);
    let (_, owner) = s.owner();

    let cam = Fakecam::start(&["--main-size", "1280x720", "--main-codec", "H264"]);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        json!([
            {"key": "mode", "value": "off"},
            {"key": "timed_stills", "value": {"every_s": 10}}
        ]),
        json!([]),
    );

    // Wait for the first timed still decode to enter the hold seam.
    let held_file = s.dir.path().join("test-rendition-held");
    let release_file = s.dir.path().join("test-rendition-release");
    wait(30, "timed still decode held", || {
        held_file.exists().then_some(())
    });

    // While the timed still holds its low-priority permit, a preview frame still answers promptly.
    let frame = wait(10, "preview frame while timed still held", || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/frame"),
            &[("Authorization", &owner)],
            None,
        );
        (r.status == 200).then_some(r)
    });
    assert_eq!(frame.header("Content-Type"), Some("image/webp"));

    // Hold across at least two 500 ms ticks so the next tick is skipped (never queued).
    std::thread::sleep(Duration::from_millis(1300));
    std::fs::write(&release_file, b"").unwrap();

    // Status should report at least 1 skipped tick while the first still was in flight.
    wait(20, "skipped count in /status", || {
        let st = status(&s, &owner);
        let row = timed_status(&st, CAMERA_A)?;
        (row["skipped"].as_u64().unwrap_or(0) >= 1 && row["count"].as_u64().unwrap_or(0) >= 1)
            .then_some(())
    });
}

#[test]
fn timed_stills_setting_and_cap_validation_and_removed_camera_purge() {
    let mut s = Service::with_env(&[("SW_TEST_TIMED_STILLS_CADENCE_MS", "500")]);
    let (_, owner) = s.owner();

    // Invalid timed_stills_max_bytes below 10 GB is refused with 422 and reason.
    let analysis = s.request("GET", "/v0/analysis", &[("Authorization", &owner)], None);
    assert_eq!(analysis.status, 200);
    assert_eq!(
        analysis.json["value"]["timed_stills_max_bytes"].as_u64(),
        Some(100_000_000_000)
    );
    let etag = analysis.header("ETag").unwrap().to_owned();
    let mut bad_body = analysis.json["value"].clone();
    bad_body.as_object_mut().unwrap().remove("models");
    bad_body["timed_stills_max_bytes"] = json!(1_000_000_000u64);
    let refused = s.request(
        "PUT",
        "/v0/analysis?fields=timed_stills",
        &[("Authorization", &owner), ("If-Match", &etag)],
        Some(&bad_body),
    );
    assert_eq!(refused.status, 422, "{}", refused.json);
    assert_eq!(refused.json["code"], "invalid_value");
    assert_eq!(refused.json["reason"], "timed_stills_cap_too_small");

    // Valid 10 GB cap succeeds, and a PUT without ?fields=timed_stills preserves it.
    let mut ok_body = analysis.json["value"].clone();
    ok_body.as_object_mut().unwrap().remove("models");
    ok_body["timed_stills_max_bytes"] = json!(10_000_000_000u64);
    let saved = s.request(
        "PUT",
        "/v0/analysis?fields=timed_stills",
        &[("Authorization", &owner), ("If-Match", &etag)],
        Some(&ok_body),
    );
    assert_eq!(saved.status, 200, "{}", saved.json);
    assert_eq!(
        saved.json["value"]["timed_stills_max_bytes"].as_u64(),
        Some(10_000_000_000)
    );

    // Camera with invalid timed_stills cadence is refused with 422 and reason.
    let cam = Fakecam::start(&["--main-size", "1280x720", "--main-codec", "H264"]);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        json!([
            {"key": "mode", "value": "off"},
            {"key": "timed_stills", "value": {"every_s": 10}}
        ]),
        json!([]),
    );
    let got = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", &owner)],
        None,
    );
    let cam_etag = got.header("ETag").unwrap().to_owned();
    let mut bad_cam = got.json["value"].clone();
    bad_cam["settings"]["main"] = json!([
        {"key": "timed_stills", "value": {"every_s": 15}}
    ]);
    let bad_resp = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", &owner), ("If-Match", &cam_etag)],
        Some(&bad_cam),
    );
    assert_eq!(bad_resp.status, 422, "{}", bad_resp.json);
    assert_eq!(bad_resp.json["code"], "invalid_value");
    assert_eq!(bad_resp.json["reason"], "timed_stills_cadence");

    // Wait for a timed still to be stored, move the images directory offline, verify the moved
    // still is served from the new directory, then remove the camera and confirm purge removes it.
    let timed_dir = s.dir.path().join("analysis/timed").join(CAMERA_A);
    let captured_at = wait(30, "timed still stored on disk", || {
        if !timed_dir.exists() {
            return None;
        }
        let to = now_us() + 60 * SEC;
        let resp = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/stills?from=0&to={to}"),
            &[("Authorization", &owner)],
            None,
        );
        if resp.status != 200 {
            return None;
        }
        resp.json["items"]
            .as_array()?
            .first()
            .and_then(|item| item["time_us"].as_i64())
    });

    let moved_root = tempfile::tempdir().unwrap();
    let target = moved_root.path().canonicalize().unwrap().join("images");
    s.stop();
    let out = s.cli(&[
        "analysis",
        "images",
        "move",
        target.to_str().unwrap(),
        "--yes",
    ]);
    assert!(
        out.status.success(),
        "images move failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let moved_timed_dir = target.join("timed").join(CAMERA_A);
    assert!(
        moved_timed_dir.exists(),
        "timed stills were not copied to destination {}",
        moved_timed_dir.display()
    );
    assert!(
        !timed_dir.exists(),
        "old timed stills were not cleaned up from {}",
        timed_dir.display()
    );

    s.restart(true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let resp = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/stills/{captured_at}"),
            &[("Authorization", &owner)],
            None,
        );
        if resp.status == 200 && !resp.bytes.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "moved timed still not served after restart: status={} body={}",
            resp.status,
            String::from_utf8_lossy(&resp.bytes)
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let key = s.key();
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", &owner),
            ("If-Match", &cam_etag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.json);
    wait(30, "removed camera timed stills purged", || {
        (!moved_timed_dir.exists()).then_some(())
    });
}
