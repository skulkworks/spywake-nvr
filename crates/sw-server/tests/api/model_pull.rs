//! The server pulls its effective model itself when it is missing, from a test host on 127.0.0.1 that only the
//! server's test build trusts (`SW_TEST_MODELS_HOST`), with the analysis hook's fake detector running the pulled
//! package (family `fake`) over fakecam's synthetic streams.
use super::Service;
use super::analysis::{
    CAMERA_A, SEC, add_camera, add_camera_with, coverage, now_us, put_versioned, wait,
};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../src/model_pull/test_host.rs"]
pub(super) mod test_host;
use test_host::{Host, Mode};

/// A test host serving `pulled-model@1`, the catalogue's default for this platform, and the hook file naming it.
pub(super) fn default_model_host() -> (Host, tempfile::TempDir, String) {
    model_host("")
}

/// [`default_model_host`], serving also `pulled-model-ane@2`, the same model's package for the Neural Engine.
pub(super) fn neural_model_host() -> (Host, tempfile::TempDir, String) {
    let files = test_host::neural_package_files("pulled-model", "2");
    let archive = test_host::archive(&files, &[]);
    let checkpoint = format!("checkpoint_sha256 = \"{}\"", "a".repeat(64));
    let hash = test_host::package_hash(&files);
    let entry = test_host::entry_toml("pulled-model-ane", "2", &archive, &hash, &checkpoint);
    let (host, dir, path) = model_host(&entry);
    host.put("macos-arm64-coreml/pulled-model-ane/2.tar", archive);
    (host, dir, path)
}

fn model_host(more: &str) -> (Host, tempfile::TempDir, String) {
    let host = Host::start();
    let files = test_host::package_files("pulled-model", "1", "MIT");
    let archive = test_host::archive(&files, &[]);
    host.put("macos-arm64-coreml/pulled-model/1.tar", archive.clone());
    let catalogue = test_host::entry_toml(
        "pulled-model",
        "1",
        &archive,
        &test_host::package_hash(&files),
        "default = true",
    ) + more;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-host.toml");
    let mut table = toml::Table::new();
    table.insert("base".into(), host.base.clone().into());
    table.insert("root_pem".into(), host.root_pem.clone().into());
    table.insert("catalogue".into(), catalogue.into());
    std::fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
    let path = path.to_str().unwrap().to_owned();
    (host, dir, path)
}

/// The camera's published analysis health: its state and model.
fn analysis(s: &Service, owner: &str, camera: &str) -> Option<(String, Value)> {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{camera}/health"),
        &[("Authorization", owner)],
        None,
    );
    let a = &r.json["value"]["analysis"];
    (r.status == 200 && a.is_object()).then(|| {
        (
            a["state"].as_str().unwrap_or("").to_owned(),
            a["model"].clone(),
        )
    })
}

/// The `analysis` resource's `detector.model`.
pub(super) fn detector_model(s: &Service, owner: &str) -> Value {
    let r = s.request("GET", "/v0/analysis", &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{}", r.json);
    r.json["value"]["detector"]["model"].clone()
}

pub(super) fn listed(s: &Service, owner: &str) -> Vec<String> {
    let r = s.request("GET", "/v0/analysis", &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{}", r.json);
    r.json["value"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            format!(
                "{}@{}",
                m["name"].as_str().unwrap(),
                m["version"].as_str().unwrap()
            )
        })
        .collect()
}

/// With `detector.model` null and the catalogue's default not installed, the server pulls the default itself: its
/// analysed camera reports `starting` with `model` null while the download runs, then the package is installed,
/// listed and run. `detector.model` stays null throughout: the default is never named in the API.
/// Recording is untouched meanwhile.
#[test]
fn a_server_pulls_its_missing_default_model_and_runs_it() {
    let (host, _hook_dir, hook) = default_model_host();
    // The first answer is held, so the pull is seen running.
    host.set_mode(Mode::HoldOnce);
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1"), ("SW_TEST_MODELS_HOST", &hook)]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "the pull's request", || {
        (!host.requests().is_empty()).then_some(())
    });
    let (state, model) = wait(40, "analysis starting", || {
        analysis(&s, &owner, CAMERA_A).filter(|(state, _)| state == "starting")
    });
    assert_eq!((state.as_str(), model), ("starting", Value::Null));
    assert!(!listed(&s, &owner).contains(&"pulled-model@1".to_owned()));
    assert_eq!(detector_model(&s, &owner), Value::Null);
    host.release();
    wait(60, "the pulled model running", || {
        analysis(&s, &owner, CAMERA_A)
            .filter(|(state, model)| state == "running" && model == "pulled-model@1")
    });
    assert!(listed(&s, &owner).contains(&"pulled-model@1".to_owned()));
    assert_eq!(detector_model(&s, &owner), Value::Null);
    assert!(
        s.dir
            .path()
            .join("models/pulled-model/1/manifest.json")
            .is_file()
    );
    assert_eq!(
        std::fs::read_dir(s.dir.path().join("models/.staging"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(host.requests().len(), 1);
    assert!(
        s.log()
            .contains("model pulled-model@1 was downloaded and installed"),
        "{}",
        s.log()
    );
}

/// With the host down the camera reports `failed` with `model` null and the server tries again (its first wait
/// shortened for the test); once the host answers, the model is installed and runs.
#[test]
fn a_server_whose_model_host_is_down_reports_failed_and_tries_again() {
    let (host, _hook_dir, hook) = default_model_host();
    host.set_mode(Mode::Down);
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_MODELS_HOST", &hook),
        ("SW_TEST_MODELS_RETRY_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let (_, model) = wait(40, "analysis failed", || {
        analysis(&s, &owner, CAMERA_A).filter(|(state, _)| state == "failed")
    });
    assert_eq!(model, Value::Null);
    let tried = host.connections();
    wait(30, "a second try", || {
        (host.connections() > tried).then_some(())
    });
    assert!(
        s.log().contains("pulling model pulled-model@1 failed"),
        "{}",
        s.log()
    );
    host.set_mode(Mode::Serve);
    wait(60, "the pulled model running", || {
        analysis(&s, &owner, CAMERA_A)
            .filter(|(state, model)| state == "running" && model == "pulled-model@1")
    });
}

/// A pulled package removed from the disk by hand is noticed at the next analysis settings change
/// (here `detector.compute`), and the server pulls it again.
#[test]
fn a_removed_package_is_noticed_at_a_settings_change_and_pulled_again() {
    let (host, _hook_dir, hook) = default_model_host();
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1"), ("SW_TEST_MODELS_HOST", &hook)]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(60, "the pulled model running", || {
        analysis(&s, &owner, CAMERA_A)
            .filter(|(state, model)| state == "running" && model == "pulled-model@1")
    });
    assert_eq!(host.requests().len(), 1);
    let package = s.dir.path().join("models/pulled-model/1");
    std::fs::remove_dir_all(&package).unwrap();
    let r = s.request("GET", "/v0/analysis", &[("Authorization", &owner)], None);
    let mut settings = r.json["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    let compute = settings["detector"]["compute"].as_str().unwrap().to_owned();
    settings["detector"]["compute"] = if compute == "ane" { "gpu" } else { "ane" }.into();
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    wait(60, "a second download", || {
        (host.requests().len() == 2).then_some(())
    });
    wait(60, "the package installed again", || {
        package.join("manifest.json").is_file().then_some(())
    });
    wait(60, "the pulled model running again", || {
        analysis(&s, &owner, CAMERA_A)
            .filter(|(state, model)| state == "running" && model == "pulled-model@1")
    });
}

/// Doubt (b): a server with no analysed camera still pulls its missing default model, so it is there once a camera
/// is analysed.
#[test]
fn a_server_with_no_analysed_camera_still_pulls_its_default_model() {
    let (host, _hook_dir, hook) = default_model_host();
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1"), ("SW_TEST_MODELS_HOST", &hook)]);
    let (_, owner) = s.owner();
    wait(60, "the default model listed", || {
        listed(&s, &owner)
            .contains(&"pulled-model@1".to_owned())
            .then_some(())
    });
    assert_eq!(host.requests().len(), 1);
    assert_eq!(detector_model(&s, &owner), Value::Null);
}

/// The server's stop tells a pull held at the host to stop, and the server still stops in time
/// with its camera recording, closing that recording. The part file is left on the disk; the
/// next start's clean-up removes it.
#[test]
fn a_server_stops_in_time_while_its_pull_is_held() {
    let (host, _hook_dir, hook) = default_model_host();
    host.set_mode(Mode::HoldOnce);
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1"), ("SW_TEST_MODELS_HOST", &hook)]);
    let (_, owner) = s.owner();
    let continuous = json!([{"key":"mode","value":"continuous"}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, continuous, json!([]));
    let began = now_us();
    wait(40, "the pull's request", || {
        (!host.requests().is_empty()).then_some(())
    });
    // The camera records: its recording has grown for a few seconds.
    wait(40, "the camera recording", || {
        coverage(&s, &owner, CAMERA_A, began - 60 * SEC)
            .iter()
            .any(|(start, end)| *end - *start > 3 * SEC)
            .then_some(())
    });
    let asked = now_us();
    assert!(s.stop_within(Duration::from_secs(5)), "{}", s.log());
    let stopped = now_us();
    assert!(!s.log().contains("did not stop within 1 s"), "{}", s.log());
    assert!(
        s.dir
            .path()
            .join("models/.staging/macos-arm64-coreml@pulled-model@1.tar.part")
            .exists()
    );
    // The recording was closed by that stop: with the camera gone, the next start shows it ending at the stop.
    drop(cam);
    host.release();
    s.restart(true);
    let recorded = coverage(&s, &owner, CAMERA_A, began - 60 * SEC);
    let (_, end) = *recorded
        .last()
        .unwrap_or_else(|| panic!("nothing recorded"));
    assert!(
        end >= asked - 3 * SEC && end <= stopped + SEC,
        "the recording ends at {end}; the stop was asked at {asked} and done at {stopped}: {recorded:?}"
    );
}

pub(super) fn paths(host: &Host) -> Vec<String> {
    let name = |p: &str| p.rsplit('/').nth(1).unwrap().to_owned();
    host.requests().iter().map(|r| name(&r.path)).collect()
}

/// A new server on a Mac with a Neural Engine: it pulls the default model, runs that, and goes on to the model's
/// package for the Neural Engine. The camera is analysed throughout: while the second download is held, on the first.
#[test]
fn a_mac_with_a_neural_engine_goes_on_to_the_models_package_for_it() {
    let (host, _hook_dir, hook) = neural_model_host();
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_NEURAL_ENGINE", "1"),
        ("SW_TEST_MODELS_HOST", &hook),
    ]);
    let (_, owner) = s.owner();
    wait(60, "the default model listed", || {
        listed(&s, &owner)
            .contains(&"pulled-model@1".to_owned())
            .then_some(())
    });
    wait(60, "the Neural Engine package listed", || {
        listed(&s, &owner)
            .contains(&"pulled-model-ane@2".to_owned())
            .then_some(())
    });
    assert_eq!(paths(&host), ["pulled-model", "pulled-model-ane"]);

    // Removed by hand, it is fetched again at the next settings change, and held at the host this time.
    std::fs::remove_dir_all(s.dir.path().join("models/pulled-model-ane")).unwrap();
    host.set_mode(Mode::HoldOnce);
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "the third request", || {
        (host.requests().len() == 3).then_some(())
    });
    let on = |model: &'static str| {
        wait(60, model, || {
            analysis(&s, &owner, CAMERA_A)
                .filter(|(state, running)| state == "running" && running == model)
        });
    };
    on("pulled-model@1");
    host.release();
    on("pulled-model-ane@2");
    assert_eq!(detector_model(&s, &owner), Value::Null);
    let staged = std::fs::read_dir(s.dir.path().join("models/.staging")).unwrap();
    assert_eq!(staged.count(), 0);

    // The GPU chosen: the plain package again, and nothing more is fetched.
    let r = s.request("GET", "/v0/analysis", &[("Authorization", &owner)], None);
    let mut settings = r.json["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    settings["detector"]["compute"] = "gpu".into();
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    on("pulled-model@1");
    assert_eq!(host.requests().len(), 3);
}

/// The Neural Engine package can't be fetched (not published yet, say): the plain one runs and no camera reports a
/// failure. Without a Neural Engine it is never asked for.
#[test]
fn the_plain_package_runs_while_there_is_no_other() {
    let (host, _hook_dir, hook) = neural_model_host();
    let cam = Fakecam::start(&[]);
    let env = |engine: &'static str| {
        [
            ("SW_TEST_ANALYSIS", "1"),
            ("SW_TEST_NEURAL_ENGINE", engine),
            ("SW_TEST_MODELS_HOST", hook.as_str()),
            ("SW_TEST_MODELS_RETRY_MS", "300"),
        ]
    };
    let running = |s: &Service, owner: &str| {
        wait(60, "the plain model running", || {
            analysis(s, owner, CAMERA_A)
                .filter(|(state, model)| state == "running" && model == "pulled-model@1")
        });
    };
    let mut s = Service::with_env(&env("0"));
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    running(&s, &owner);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(paths(&host), ["pulled-model"]);

    // The same package, not at the host.
    host.remove("macos-arm64-coreml/pulled-model-ane/2.tar");
    let mut s = Service::with_env(&env("1"));
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    running(&s, &owner);
    wait(30, "a second try", || {
        let asked = paths(&host)
            .iter()
            .filter(|p| *p == "pulled-model-ane")
            .count();
        (asked >= 2).then_some(())
    });
    for _ in 0..10 {
        let (state, model) = analysis(&s, &owner, CAMERA_A).unwrap();
        assert_eq!(
            (state.as_str(), model),
            ("running", "pulled-model@1".into())
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(s.log().contains("pulling model pulled-model-ane@2 failed"));
}
