//! More detection than the detector manages, with the fake detector made slow: every camera is looked at less often, its
//! health and the server's status say so, and both go back by themselves once the detector keeps up.
use super::Service;
use super::analysis::{SEC, add_camera, analysed, get, now_us, put_versioned, wait};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::path::Path;

const CAMERAS: [&str; 4] = [
    "00000000-0000-4000-8000-0000000000a1",
    "00000000-0000-4000-8000-0000000000a2",
    "00000000-0000-4000-8000-0000000000a3",
    "00000000-0000-4000-8000-0000000000a4",
];

#[test]
fn a_detector_that_cannot_keep_up_is_said_in_health_and_status_until_it_can() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    let mut settings = get(&s, &owner, "/v0/analysis")["value"].clone();
    assert_eq!(settings["detector"]["compute"], "ane", "the default");
    settings.as_object_mut().unwrap().remove("models");
    settings["defaults"]["schedule"] = "always-10".into();
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    // Two detectors at 200 ms a picture: 10 a second at most, for the four cameras' 40.
    let delay = s.dir.path().join("test-analysis-delay-ms");
    std::fs::write(&delay, "200").unwrap();
    let start = now_us();
    for (n, id) in (1..).zip(CAMERAS) {
        add_camera(&s, &owner, &cam, n, id);
    }
    let analysis = || -> Vec<Value> {
        CAMERAS
            .iter()
            .map(|id| {
                // Not found until the engine has sampled a new camera.
                let path = format!("/v0/cameras/{id}/health");
                let health = s.request("GET", &path, &[("Authorization", &owner)], None);
                health.json["value"]["analysis"].clone()
            })
            .collect()
    };
    let component = || get(&s, &owner, "/v0/status")["components"]["analysis"].clone();
    let slowed = wait(60, "every camera slowed down", || {
        let all: Vec<Value> = analysis().iter().map(|a| a["slowed"].clone()).collect();
        all.iter().all(Value::is_object).then_some(all)
    });
    // Since the same moment on every camera. The figures move on between one camera's reading and the next's.
    for each in &slowed {
        assert_eq!(each["since_us"], slowed[0]["since_us"], "{slowed:?}");
    }
    let (wanted, managed) = (
        slowed[0]["wanted_per_s"].as_f64().unwrap(),
        slowed[0]["managed_per_s"].as_f64().unwrap(),
    );
    assert!(managed > 0.0 && managed < wanted, "{slowed:?}");
    let since = slowed[0]["since_us"].as_i64().unwrap();
    assert!(start < since && since <= now_us() + SEC, "{since}");
    wait(10, "the status to say so", || {
        (component() == json!("degraded")).then_some(())
    });
    std::fs::write(&delay, "0").unwrap();
    wait(60, "every camera back at its full rate", || {
        analysis()
            .iter()
            .all(|a| a["slowed"].is_null() && a["state"] == "running")
            .then_some(())
    });
    wait(10, "the status to say so", || {
        (component() == json!("ready")).then_some(())
    });
}

/// With the real packages of one model, the plain one chosen and settings as an earlier version left them: the server
/// moves to the Neural Engine, runs the model's package for it, times it and keeps what it found; the GPU chosen after
/// that runs the plain one, and still does after a restart. `SW_NEURAL_MODELS` is the folder `tools/models/fetch.sh`
/// builds into.
#[test]
#[ignore = "needs built rf-detr-small and rf-detr-small-ane packages (SW_NEURAL_MODELS) and a Neural Engine"]
fn the_real_packages_run_where_the_settings_say() {
    let models = std::env::var("SW_NEURAL_MODELS").expect("SW_NEURAL_MODELS");
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[]);
    let (_, owner) = s.owner();
    s.stop();
    for name in ["rf-detr-small", "rf-detr-small-ane"] {
        let to = s.dir.path().join("models").join(name);
        std::fs::create_dir_all(&to).unwrap();
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .arg(Path::new(&models).join(name).join("2026.12.2"))
            .arg(to)
            .status()
            .unwrap();
        assert!(copied.success());
    }
    // As an earlier version left it: nothing recorded as done, and `all`, its default.
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    db.execute("DELETE FROM control_once", []).unwrap();
    db.execute(
        "UPDATE control_items SET value=json_set(value,'$.detector.compute','all','$.detector.model','rf-detr-small@2026.12.2') WHERE kind='analysis'",
        [],
    )
    .unwrap();
    drop(db);
    s.restart(true);
    add_camera(&s, &owner, &cam, 1, CAMERAS[0]);
    let detector = |s: &Service| get(s, &owner, "/v0/analysis")["value"]["detector"].clone();
    let runs = |s: &Service| {
        let path = format!("/v0/cameras/{}/health", CAMERAS[0]);
        let health = s.request("GET", &path, &[("Authorization", &owner)], None);
        health.json["value"]["analysis"]["model"].clone()
    };
    let capacity = |s: &Service| {
        let out = s.cli(&["status", "--diagnostic"]);
        let all: Value = serde_json::from_slice(&out.stdout).unwrap();
        all["analysis"]["capacity"].clone()
    };
    assert_eq!(
        detector(&s),
        json!({"model": "rf-detr-small@2026.12.2", "compute": "ane"})
    );
    wait(90, "the Neural Engine package running", || {
        (runs(&s) == "rf-detr-small-ane@2026.12.2").then_some(())
    });
    let found = wait(90, "its capacity", || {
        Some(capacity(&s)).filter(Value::is_object)
    });
    println!("capacity: {found}");
    assert!(found["per_s"].as_f64().unwrap() > 1.0);
    let kept = s.dir.path().join("models/.capacity.json");
    let kept = std::fs::read_to_string(kept).unwrap();
    assert!(kept.contains("package_sha256") && kept.contains("macos_build"));

    let mut settings = get(&s, &owner, "/v0/analysis")["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    settings["detector"]["compute"] = "gpu".into();
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    wait(90, "the plain package running", || {
        (runs(&s) == "rf-detr-small@2026.12.2").then_some(())
    });
    wait(10, "no capacity on the GPU", || {
        capacity(&s).is_null().then_some(())
    });
    s.stop();
    s.restart(true);
    assert_eq!(detector(&s)["compute"], "gpu");
    wait(90, "the plain package running again", || {
        (runs(&s) == "rf-detr-small@2026.12.2").then_some(())
    });
}
