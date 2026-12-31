//! The server moves to a newer version of the model in use by itself, whether it was installed by hand or downloaded: it
//! is loaded beside the running one first, and one that doesn't load leaves everything as it was, which health says. The
//! analysis hook's fake detector runs the packages (family `fake`).
use super::Service;
use super::analysis::{CAMERA_A, add_camera, get, put_versioned, wait};
use super::model_pull::test_host::{self, Mode};
use super::model_pull::{default_model_host, detector_model, listed, neural_model_host, paths};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::path::Path;

/// Installs a package as `spywake models install` does while the server runs: `m@2`, or `m-ane@2` for the Neural Engine.
fn install(s: &Service, key: &str) {
    let (name, version) = key.split_once('@').unwrap();
    let files = match name.strip_suffix("-ane") {
        Some(model) => test_host::neural_package_files(model, version),
        None => test_host::package_files(name, version, "MIT"),
    };
    let dir = tempfile::tempdir().unwrap();
    for (path, bytes) in files {
        let to = dir.path().join(path);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(to, bytes).unwrap();
    }
    let out = s.cli(&["models", "install", dir.path().to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn set_detector(s: &Service, owner: &str, key: &str, value: &str) {
    let mut settings = get(s, owner, "/v0/analysis")["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    settings["detector"][key] = value.into();
    put_versioned(s, owner, "/v0/analysis", &settings);
}

/// The camera's analysis health; null before there is any.
fn analysis(s: &Service, owner: &str) -> Value {
    let path = format!("/v0/cameras/{CAMERA_A}/health");
    let health = s.request("GET", &path, &[("Authorization", owner)], None);
    health.json["value"]["analysis"].clone()
}

/// Waits until the camera runs on `model`.
fn starts_on(s: &Service, owner: &str, model: &str) {
    wait(60, model, || {
        let a = analysis(s, owner);
        (a["state"] == "running" && a["model"] == model).then_some(())
    });
}

/// Waits until the camera, analysed now, runs on `to`, and checks that it is analysed all the way there.
fn moves_to(s: &Service, owner: &str, to: &str) {
    wait(60, to, || {
        let a = analysis(s, owner);
        assert!(
            a["state"] != "failed" && a["state"] != "starting" && a["failed_update"].is_null(),
            "{a}"
        );
        (a["state"] == "running" && a["model"] == to).then_some(())
    });
}

fn settings_name(s: &Service, owner: &str, model: &str) {
    wait(10, "the settings naming the version that runs", || {
        (detector_model(s, owner) == model).then_some(())
    });
}

fn has(data: &Path, key: &str) -> bool {
    let dir = data.join("models").join(key.replace('@', "/"));
    dir.join("manifest.json").is_file()
}

#[test]
fn a_newer_version_of_the_model_in_use_is_moved_to_wherever_it_runs() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1"), ("SW_TEST_NEURAL_ENGINE", "1")]);
    let (_, owner) = s.owner();
    install(&s, "m@1");
    set_detector(&s, &owner, "model", "m@1");
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    starts_on(&s, &owner, "m@1");

    // The model's package for the Neural Engine, then a newer one of that. The settings go by the version.
    install(&s, "m-ane@1");
    moves_to(&s, &owner, "m-ane@1");
    assert_eq!(detector_model(&s, &owner), "m@1");
    install(&s, "m-ane@2");
    moves_to(&s, &owner, "m-ane@2");
    // By the plain package's name only if that version of it is here.
    settings_name(&s, &owner, "m-ane@2");

    // On the GPU the newest plain one, of whatever version that is, and the same there.
    set_detector(&s, &owner, "compute", "gpu");
    moves_to(&s, &owner, "m@1");
    settings_name(&s, &owner, "m@1");
    install(&s, "m@10");
    moves_to(&s, &owner, "m@10");
    settings_name(&s, &owner, "m@10");
    assert_eq!(
        get(&s, &owner, "/v0/analysis")["value"]["detector"]["compute"],
        "gpu"
    );

    // An older version and another model change nothing, and nothing was removed.
    install(&s, "m@9");
    install(&s, "other@11");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(analysis(&s, &owner)["model"], "m@10");
    for key in ["m@1", "m@9", "m@10", "m-ane@1", "m-ane@2"] {
        assert!(has(s.dir.path(), key), "{key}");
    }
    let log = s.log();
    for change in [
        "from m@1 to m-ane@1",
        "from m-ane@1 to m-ane@2",
        "from m-ane@2 to m@1",
        "from m@1 to m@10",
    ] {
        assert!(
            log.contains(&format!("analysis model changed {change}")),
            "{log}"
        );
    }
    // And at the next start it runs from the first.
    s.restart(true);
    starts_on(&s, &owner, "m@10");
    assert_eq!(detector_model(&s, &owner), "m@10");
}

#[test]
fn a_newer_version_that_does_not_load_leaves_the_old_one_running_and_health_says_so() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1"), ("SW_TEST_NEURAL_ENGINE", "0")]);
    let (_, owner) = s.owner();
    let fails = s.dir.path().join("test-analysis-fail-load");
    std::fs::write(&fails, "m@3\n").unwrap();
    install(&s, "m@1");
    set_detector(&s, &owner, "model", "m@1");
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    starts_on(&s, &owner, "m@1");
    let stays = |s: &Service, model: &str| {
        wait(60, "health naming the version that failed", || {
            let a = analysis(s, &owner);
            (a["failed_update"] == "m@3").then_some(())
        });
        for _ in 0..10 {
            let a = analysis(s, &owner);
            assert_eq!(
                (&a["state"], &a["model"]),
                (&json!("running"), &json!(model))
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(detector_model(s, &owner), model);
    };
    install(&s, "m@3");
    stays(&s, "m@1");
    assert!(s.log().contains("model m@3 does not run"), "{}", s.log());

    // One between them that loads is moved to, and the failed one is still said.
    install(&s, "m@2");
    wait(60, "m@2", || {
        (analysis(&s, &owner)["model"] == "m@2").then_some(())
    });
    settings_name(&s, &owner, "m@2");
    stays(&s, "m@2");

    // A restart tries it once more, again beside the one that runs.
    s.restart(true);
    starts_on(&s, &owner, "m@2");
    stays(&s, "m@2");
    std::fs::remove_file(&fails).unwrap();
    s.restart(true);
    starts_on(&s, &owner, "m@3");
    settings_name(&s, &owner, "m@3");
    assert!(analysis(&s, &owner)["failed_update"].is_null());
}

/// A server update's catalogue names a newer version as the default: the one installed runs while it is downloaded.
#[test]
fn a_newer_default_is_downloaded_while_the_installed_version_runs() {
    let (host, _hook_dir, hook) = default_model_host();
    host.set_mode(Mode::Down);
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_NEURAL_ENGINE", "0"),
        ("SW_TEST_MODELS_HOST", &hook),
        ("SW_TEST_MODELS_RETRY_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    install(&s, "pulled-model@0.9");
    // No use on a Mac without a Neural Engine, and so no reason not to want a newer plain one.
    install(&s, "pulled-model-ane@7");
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    starts_on(&s, &owner, "pulled-model@0.9");
    wait(30, "a failed download", || {
        s.log()
            .contains("pulling model pulled-model@1 failed")
            .then_some(())
    });
    assert_eq!(analysis(&s, &owner)["state"], "running");
    host.set_mode(Mode::Serve);
    moves_to(&s, &owner, "pulled-model@1");
    assert_eq!(detector_model(&s, &owner), Value::Null);
    assert!(listed(&s, &owner).contains(&"pulled-model@0.9".to_owned()));
}

/// The same for the model's package for the Neural Engine, though the plain one it is made from stays as it is.
#[test]
fn a_newer_neural_engine_package_is_downloaded_while_the_installed_one_runs() {
    let (_host, _hook_dir, hook) = neural_model_host();
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_NEURAL_ENGINE", "1"),
        ("SW_TEST_MODELS_HOST", &hook),
    ]);
    let (_, owner) = s.owner();
    s.stop();
    // What the first start may have downloaded already.
    if !has(s.dir.path(), "pulled-model@1") {
        install(&s, "pulled-model@1");
    }
    if has(s.dir.path(), "pulled-model-ane@2") {
        remove(&s, "pulled-model-ane@2");
    }
    install(&s, "pulled-model-ane@1");
    s.restart(true);
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    starts_on(&s, &owner, "pulled-model-ane@2");
    assert!(listed(&s, &owner).contains(&"pulled-model-ane@1".to_owned()));
}

/// Removes the package's folder while the server is stopped.
fn remove(s: &Service, key: &str) {
    let dir = s.dir.path().join("models").join(key.replace('@', "/"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Going back to an older version by removing the newer one's folder: the settings name what runs then. A version the
/// catalogue holds is on its way back instead, and stays the one named.
#[test]
fn a_version_removed_by_hand_gives_way_in_the_settings_unless_it_is_to_be_downloaded() {
    let (host, _hook_dir, hook) = default_model_host();
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_NEURAL_ENGINE", "0"),
        ("SW_TEST_MODELS_HOST", &hook),
        ("SW_TEST_MODELS_RETRY_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    install(&s, "m@1");
    install(&s, "m@2");
    set_detector(&s, &owner, "model", "m@2");
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    starts_on(&s, &owner, "m@2");
    s.stop();
    remove(&s, "m@2");
    s.restart(true);
    starts_on(&s, &owner, "m@1");
    settings_name(&s, &owner, "m@1");

    let pulled = "pulled-model@1";
    if !has(s.dir.path(), pulled) {
        install(&s, pulled);
    }
    install(&s, "pulled-model@0.9");
    set_detector(&s, &owner, "model", pulled);
    starts_on(&s, &owner, pulled);
    s.stop();
    remove(&s, pulled);
    host.set_mode(Mode::Down);
    s.restart(true);
    starts_on(&s, &owner, "pulled-model@0.9");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(detector_model(&s, &owner), pulled);
    host.set_mode(Mode::Serve);
    moves_to(&s, &owner, pulled);
    assert_eq!(detector_model(&s, &owner), pulled);
}

/// Settings from a Mac with a Neural Engine, on one that has none or runs detection on the GPU: a name of a package for the
/// Neural Engine means the model. Its plain package is downloaded and run, and the settings name that.
#[test]
fn off_the_neural_engine_only_plain_packages_are_downloaded_and_run() {
    let (host, _hook_dir, hook) = neural_model_host();
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_NEURAL_ENGINE", "1"),
        ("SW_TEST_MODELS_HOST", &hook),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    starts_on(&s, &owner, "pulled-model-ane@2");
    set_detector(&s, &owner, "model", "pulled-model-ane@2");
    s.stop();
    // As a backup restored on a new Mac leaves it: the names in the settings and no package.
    remove(&s, "pulled-model@1");
    remove(&s, "pulled-model-ane@2");
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    db.execute(
        "UPDATE control_items SET value=json_set(value,'$.detector.compute','gpu') WHERE kind='analysis'",
        [],
    )
    .unwrap();
    drop(db);
    let before = host.requests().len();
    s.restart(true);
    starts_on(&s, &owner, "pulled-model@1");
    settings_name(&s, &owner, "pulled-model@1");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(paths(&host)[before..], ["pulled-model"]);

    // Only the package for the Neural Engine here, and no host to ask: it isn't run on the GPU instead.
    s.stop();
    remove(&s, "pulled-model@1");
    host.set_mode(Mode::Down);
    s.restart(true);
    install(&s, "pulled-model-ane@2");
    wait(30, "no model running", || {
        let a = analysis(&s, &owner);
        (a["state"] == "failed" && a["model"].is_null()).then_some(())
    });
}
