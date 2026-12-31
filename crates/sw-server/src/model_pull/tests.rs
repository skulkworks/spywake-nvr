//! The pull against a local HTTPS host ([`test_host`]) serving archives built here from a fake package: a
//! `model.mlmodelc/` of a few bytes with its true `package_sha256`. Nothing here reaches any address but 127.0.0.1.
use super::catalogue::{Catalogue, Entry, OsVersion};
use super::pull::{
    Kind, Machine, PullError, Pulled, Roots, Seam, Source, clean_staging, clean_staging_with, pull,
    pull_with,
};
use super::test_host::{self, Host, Mode, RangeField};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A test host serving `archive` as `name@version`, the catalogue holding it with `extra` lines, and a data
/// directory.
struct Case {
    host: Host,
    catalogue: Catalogue,
    data: tempfile::TempDir,
}

impl Case {
    fn new(name: &str, version: &str, archive: Vec<u8>, package_sha256: &str, extra: &str) -> Case {
        let entry = test_host::entry_toml(name, version, &archive, package_sha256, extra);
        Case::with_entry(name, version, archive, &entry)
    }

    fn with_entry(name: &str, version: &str, archive: Vec<u8>, entry: &str) -> Case {
        let host = Host::start();
        host.put(&format!("macos-arm64-coreml/{name}/{version}.tar"), archive);
        Case {
            host,
            catalogue: Catalogue::parse(entry).unwrap(),
            data: tempfile::tempdir().unwrap(),
        }
    }

    /// A good fake package `m@1` and its archive.
    fn good() -> Case {
        let files = test_host::package_files("m", "1", "MIT");
        let hash = test_host::package_hash(&files);
        Case::new("m", "1", test_host::archive(&files, &[]), &hash, "")
    }

    fn source(&self) -> Source {
        Source {
            base: url::Url::parse(&self.host.base).unwrap(),
            roots: Roots::Only(vec![self.host.root_pem.clone()]),
        }
    }

    fn pull(&self, version: Option<&str>) -> Result<Pulled, PullError> {
        pull(
            self.data.path(),
            &self.catalogue,
            &self.source(),
            &mac(),
            "m",
            version,
        )
    }

    fn part(&self) -> std::path::PathBuf {
        self.data
            .path()
            .join("models/.staging/macos-arm64-coreml@m@1.tar.part")
    }
}

/// A Mac of the catalogue's platform, on macOS 27.2.
fn mac() -> Machine {
    Machine {
        platform: Some("macos-arm64-coreml".into()),
        os: OsVersion::parse("27.2"),
    }
}

/// Nothing under `<data>/models/` but an emptied `.staging/`.
fn only_empty_staging(data: &Path) {
    let names = |dir: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    assert_eq!(names(&data.join("models")), [".staging"]);
    assert_eq!(names(&data.join("models/.staging")), Vec::<String>::new());
}

fn refused(result: Result<Pulled, PullError>, says: &str) -> Kind {
    match result {
        Ok(done) => panic!("{done:?}; expected a refusal saying {says:?}"),
        Err(e) => {
            assert!(e.to_string().contains(says), "{says}: {e}");
            e.kind
        }
    }
}

/// Waits up to 20 s for `done`.
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_pull_installs_the_package_and_leaves_staging_empty() {
    let case = Case::good();
    assert_eq!(case.pull(None).unwrap(), Pulled::Installed("m@1".into()));
    let target = case.data.path().join("models/m/1");
    let (manifest, _) = sw_vision::load_package(&target).unwrap();
    assert_eq!(manifest.name, "m");
    let mut names: Vec<String> = std::fs::read_dir(case.data.path().join("models"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [".staging", "m"]);
    assert_eq!(
        std::fs::read_dir(case.data.path().join("models/.staging"))
            .unwrap()
            .count(),
        0
    );
    // Pulled again: already installed, and no request is made.
    assert_eq!(
        case.pull(Some("1")).unwrap(),
        Pulled::AlreadyInstalled("m@1".into())
    );
    assert_eq!(case.host.requests().len(), 1);
}

/// The host sees no header but Host, User-Agent `spywake`, Accept, Accept-Encoding and Range, and no query string.
#[test]
fn requests_carry_only_the_listed_headers() {
    let case = Case::good();
    std::fs::create_dir_all(case.part().parent().unwrap()).unwrap();
    let archive = test_host::archive(&test_host::package_files("m", "1", "MIT"), &[]);
    std::fs::write(case.part(), &archive[..1000]).unwrap();
    case.pull(None).unwrap();
    let requests = case.host.requests();
    assert_eq!(requests.len(), 1);
    for request in &requests {
        assert_eq!(request.path, "/macos-arm64-coreml/m/1.tar");
        for (name, _) in &request.headers {
            assert!(
                ["host", "user-agent", "accept", "accept-encoding", "range"]
                    .contains(&name.as_str()),
                "unexpected header {name}: {request:?}"
            );
        }
        assert_eq!(request.header("user-agent"), Some("spywake"));
    }
    assert_eq!(requests[0].header("range"), Some("bytes=1000-"));
}

#[test]
fn a_wrong_sha256_is_refused() {
    let files = test_host::package_files("m", "1", "MIT");
    let archive = test_host::archive(&files, &[]);
    let entry = test_host::entry_toml("m", "1", &archive, &test_host::package_hash(&files), "")
        .replace(&test_host::sha256(&archive), &"0".repeat(64));
    let case = Case::with_entry("m", "1", archive, &entry);
    refused(case.pull(None), "SHA-256");
    only_empty_staging(case.data.path());
}

#[test]
fn a_wrong_size_is_refused_either_way() {
    let files = test_host::package_files("m", "1", "MIT");
    let archive = test_host::archive(&files, &[]);
    let size = format!("size = {}", archive.len());
    for (wrong, says) in [
        (archive.len() + 512, "shorter"),
        (archive.len() - 512, "longer"),
    ] {
        let entry = test_host::entry_toml("m", "1", &archive, &test_host::package_hash(&files), "")
            .replace(&size, &format!("size = {wrong}"));
        let case = Case::with_entry("m", "1", archive.clone(), &entry);
        refused(case.pull(None), says);
        only_empty_staging(case.data.path());
    }
}

#[test]
fn a_body_longer_than_the_size_is_refused() {
    let case = Case::good();
    case.host.set_mode(Mode::Longer(10));
    refused(case.pull(None), "longer than the catalogue's");
    only_empty_staging(case.data.path());
}

#[test]
fn a_manifest_that_differs_from_the_catalogue_is_refused() {
    // The archive of another name and of another version, each served where the catalogue's m@1 is.
    for (name, version, says) in [("other", "1", "name"), ("m", "2", "version")] {
        let files = test_host::package_files(name, version, "MIT");
        let archive = test_host::archive(&files, &[]);
        let entry = test_host::entry_toml("m", "1", &archive, &test_host::package_hash(&files), "");
        let case = Case::with_entry("m", "1", archive, &entry);
        refused(case.pull(None), &format!("manifest gives {says}"));
        only_empty_staging(case.data.path());
    }
    let files = test_host::package_files("m", "1", "MIT");
    let case = Case::new(
        "m",
        "1",
        test_host::archive(&files, &[]),
        &"c".repeat(64),
        "",
    );
    refused(case.pull(None), "manifest gives package_sha256");
    only_empty_staging(case.data.path());
}

#[test]
fn a_licence_outside_the_list_is_refused() {
    let files = test_host::package_files("m", "1", "CC-BY-NC-4.0");
    let hash = test_host::package_hash(&files);
    let case = Case::new("m", "1", test_host::archive(&files, &[]), &hash, "");
    refused(case.pull(None), "licence not allowed");
    only_empty_staging(case.data.path());
}

#[test]
fn archives_holding_a_parent_path_an_absolute_path_or_a_link_are_refused() {
    let files = test_host::package_files("m", "1", "MIT");
    let hash = test_host::package_hash(&files);
    let file = |name: &str| {
        let mut bytes = test_host::header(name, b'0', 1).to_vec();
        bytes.extend(b"x");
        bytes.resize(1024, 0);
        bytes
    };
    for (extra, says) in [
        (file("../x"), "'..'"),
        (file("model.mlmodelc/../../x"), "'..'"),
        (file("/tmp/x"), "absolute"),
        (
            test_host::header("model.mlmodelc/link", b'2', 0).to_vec(),
            "symbolic link",
        ),
    ] {
        let case = Case::new("m", "1", test_host::archive(&files, &extra), &hash, "");
        refused(case.pull(None), says);
        only_empty_staging(case.data.path());
    }
}

/// A body cut halfway resumes with `Range` and installs, in the same pull.
#[test]
fn a_body_cut_halfway_resumes_with_range_and_installs() {
    let case = Case::good();
    case.host.set_mode(Mode::CutOnce);
    assert_eq!(case.pull(None).unwrap(), Pulled::Installed("m@1".into()));
    let requests = case.host.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0].header("range"), None);
    let range = requests[1].header("range").unwrap();
    let from: usize = range
        .strip_prefix("bytes=")
        .and_then(|r| r.strip_suffix('-'))
        .unwrap()
        .parse()
        .unwrap();
    assert!(from > 0, "{range}");
    assert!(!case.part().exists());
}

/// A part file an earlier pull left is resumed with `Range`; a host that ignores `Range` and answers 200 gets a
/// fresh download, which installs.
#[test]
fn a_host_that_ignores_range_gets_a_fresh_download() {
    let case = Case::good();
    std::fs::create_dir_all(case.part().parent().unwrap()).unwrap();
    // Not even the archive's own first bytes: only a fresh download can install.
    std::fs::write(case.part(), vec![0xEE; 700]).unwrap();
    case.host.set_mode(Mode::IgnoreRange);
    assert_eq!(case.pull(None).unwrap(), Pulled::Installed("m@1".into()));
    let requests = case.host.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("range"), Some("bytes=700-"));
}

/// A transfer that breaks with nothing received keeps the part file for the next pull, which resumes from it.
#[test]
fn a_failed_transfer_keeps_its_part_for_the_next_pull() {
    let case = Case::good();
    std::fs::create_dir_all(case.part().parent().unwrap()).unwrap();
    let archive = test_host::archive(&test_host::package_files("m", "1", "MIT"), &[]);
    std::fs::write(case.part(), &archive[..512]).unwrap();
    case.host.set_mode(Mode::Down);
    refused(case.pull(None), "downloading m@1");
    assert_eq!(std::fs::read(case.part()).unwrap(), &archive[..512]);
    case.host.set_mode(Mode::Serve);
    assert_eq!(case.pull(None).unwrap(), Pulled::Installed("m@1".into()));
    assert_eq!(
        case.host.requests().last().unwrap().header("range"),
        Some("bytes=512-")
    );
}

/// Two pulls of one package at once download it once: the second waits for the first's lock and then finds the
/// package installed.
#[test]
fn two_pulls_of_one_package_at_once_download_it_once() {
    let case = Case::good();
    case.host.set_mode(Mode::HoldOnce);
    let (source, catalogue, data) = (
        case.source(),
        case.catalogue.clone(),
        case.data.path().to_owned(),
    );
    let first = {
        let (source, catalogue, data) = (source.clone(), catalogue.clone(), data.clone());
        std::thread::spawn(move || pull(&data, &catalogue, &source, &mac(), "m", None))
    };
    // The first is at the host, holding the lock, before the second starts.
    let started = std::time::Instant::now();
    while case.host.requests().is_empty() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the first pull made no request"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut release = |seam: Seam| {
        if let Seam::Waiting = seam {
            case.host.release();
        }
    };
    let never = AtomicBool::new(false);
    let second = pull_with(
        &data,
        &catalogue,
        &source,
        &mac(),
        "m",
        None,
        &never,
        &mut release,
    );
    assert_eq!(
        first.join().unwrap().unwrap(),
        Pulled::Installed("m@1".into())
    );
    assert_eq!(second.unwrap(), Pulled::AlreadyInstalled("m@1".into()));
    assert_eq!(case.host.requests().len(), 1);
    assert_eq!(
        std::fs::read_dir(data.join("models/.staging"))
            .unwrap()
            .count(),
        0
    );
}

/// A `min_os` newer than the machine's, a package not in the catalogue, a platform with no packages, and too little
/// free space are each refused before any request.
#[test]
fn refusals_before_any_request() {
    let files = test_host::package_files("m", "1", "MIT");
    let hash = test_host::package_hash(&files);
    let case = Case::new("m", "1", test_host::archive(&files, &[]), &hash, "");
    let newer = Catalogue::parse(
        &test_host::entry_toml("m", "1", &[0; 512], &hash, "").replace("12.0", "27.3"),
    )
    .unwrap();
    refused(
        pull(case.data.path(), &newer, &case.source(), &mac(), "m", None),
        "needs macOS 27.3 or later; this Mac runs macOS 27.2",
    );
    refused(
        case.pull(Some("2")),
        "m@2 is not in this server's model catalogue",
    );
    let unknown = Machine {
        platform: None,
        os: OsVersion::parse("27.2"),
    };
    refused(
        pull(
            case.data.path(),
            &case.catalogue,
            &case.source(),
            &unknown,
            "m",
            None,
        ),
        "no model packages are published",
    );
    let huge = Catalogue::parse(
        &test_host::entry_toml("m", "1", &[0; 512], &hash, "")
            .replace("size = 512", &format!("size = {}", 1u64 << 61)),
    )
    .unwrap();
    refused(
        pull(case.data.path(), &huge, &case.source(), &mac(), "m", None),
        "bytes free",
    );
    assert!(
        case.host.requests().is_empty(),
        "{:?}",
        case.host.requests()
    );
}

/// Every start removes what earlier pulls left in `.staging/`, apart from the files of a pull that holds its lock now.
#[test]
fn the_start_cleanup_leaves_a_running_pull_alone() {
    let data = tempfile::tempdir().unwrap();
    let staging = data.path().join("models/.staging");
    std::fs::create_dir_all(staging.join("a.unpack/model.mlmodelc")).unwrap();
    std::fs::write(staging.join("a.tar.part"), b"old").unwrap();
    std::fs::write(staging.join("a.lock"), b"").unwrap();
    std::fs::write(staging.join("b.tar.part"), b"running").unwrap();
    std::fs::write(staging.join("stray"), b"").unwrap();
    let running = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(staging.join("b.lock"))
        .unwrap();
    running.lock().unwrap();
    clean_staging(data.path());
    let mut left: Vec<String> = std::fs::read_dir(&staging)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["b.lock", "b.tar.part"]);
    drop(running);
    clean_staging(data.path());
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}

/// A `.staging` that is a symbolic link is not followed by the cleanup, and a pull refuses it.
#[test]
fn a_linked_staging_directory_is_not_followed() {
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("x.tar.part"), b"keep").unwrap();
    let case = Case::good();
    std::fs::create_dir(case.data.path().join("models")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), case.data.path().join("models/.staging")).unwrap();
    clean_staging(case.data.path());
    assert!(elsewhere.path().join("x.tar.part").exists());
    refused(case.pull(None), "symbolic link");
    assert!(case.host.requests().is_empty());
}

/// This Mac's version is read, so `min_os` can be checked; the real source is the constant with the system's roots.
#[test]
fn this_machine_and_the_real_source() {
    let this = Machine::this();
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert_eq!(this.platform.as_deref(), Some("macos-arm64-coreml"));
        assert!(this.os.unwrap() >= OsVersion::parse("12.0").unwrap());
    }
    let real = Source::real().unwrap();
    assert_eq!(real.base.as_str(), super::catalogue::MODELS_BASE);
    assert!(matches!(real.roots, Roots::System));
}

/// `tools/models/publish.sh` run on a fake package in a temporary models directory (never the repository's
/// `models/`): its own models.toml, the package's files, and the script's output.
struct Published {
    models: tempfile::TempDir,
    toml: std::path::PathBuf,
}

impl Published {
    fn new() -> Published {
        let models = tempfile::tempdir().unwrap();
        let toml = models.path().join("models.toml");
        std::fs::write(
            &toml,
            "[[model]]\nname = \"other\"\nversion = \"9\"\n\n[[model]]\nname = \"fake-small\"\nversion = \"2026.12.1\"               # a comment\nfamily = \"fake\"\n",
        )
        .unwrap();
        let package = models.path().join("fake-small/2026.12.1");
        for (path, bytes) in test_host::package_files("fake-small", "2026.12.1", "MIT") {
            let path = package.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        Published { models, toml }
    }

    fn package(&self) -> std::path::PathBuf {
        self.models.path().join("fake-small/2026.12.1")
    }

    /// Runs the script with `env`; its output.
    fn run(&self, env: &[(&str, &str)]) -> std::process::Output {
        std::process::Command::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/models/publish.sh"
        ))
        .arg("fake-small")
        .env("SW_MODELS_DIR", self.models.path())
        .env("SW_MODELS_TOML", &self.toml)
        .env_remove("MIN_OS")
        .envs(env.iter().copied())
        .output()
        .unwrap()
    }

    /// Runs the script; it must succeed. Its printed entry, parsed as a catalogue, and the archive's bytes.
    fn publish(&self, env: &[(&str, &str)]) -> (Catalogue, Vec<u8>, String) {
        let out = self.run(env);
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        let entry = &text[text.find("[[model]]").unwrap()..];
        let catalogue = Catalogue::parse(entry).unwrap();
        let archive = std::fs::read(
            self.models
                .path()
                .join(".publish/macos-arm64-coreml/fake-small/2026.12.1.tar"),
        )
        .unwrap();
        (catalogue, archive, text)
    }

    fn refused(&self, env: &[(&str, &str)], says: &str) {
        let out = self.run(env);
        assert!(!out.status.success(), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(says), "{says}: {err}");
    }
}

/// `publish.sh` makes a ustar archive the pull installs: the printed entry parses as a catalogue entry whose size,
/// SHA-256 and package hash are the archive's and the package's, the same package gives the same bytes again, and the
/// archive is served from the test host and pulled with the printed entry. It prints the upload path and names no
/// tool or login to upload with.
#[test]
fn publish_sh_makes_an_archive_the_pull_installs() {
    let published = Published::new();
    let (catalogue, archive, text) = published.publish(&[("MIN_OS", "12.0")]);
    let entry = catalogue
        .find("macos-arm64-coreml", "fake-small", None)
        .unwrap();
    assert_eq!(entry.size, archive.len() as u64);
    assert_eq!(entry.sha256, test_host::sha256(&archive));
    let files = test_host::package_files("fake-small", "2026.12.1", "MIT");
    assert_eq!(entry.package_sha256, test_host::package_hash(&files));
    assert_eq!(entry.min_os.as_deref(), Some("12.0"));
    assert!(
        text.contains(&format!("size: {}\n", archive.len())),
        "{text}"
    );
    for tool in ["wrangler", "rclone", "aws ", "curl", "token", "password"] {
        assert!(!text.contains(tool), "{text}");
    }
    // Again: the same bytes.
    let (_, again, _) = published.publish(&[("MIN_OS", "12.0")]);
    assert_eq!(again, archive);
    // Every header owner and time 0, and the entries in byte order, directories before what they hold.
    let mut names = vec![];
    let mut at = 0;
    while archive[at] != 0 {
        let header = &archive[at..at + 512];
        let number = |field: &[u8]| {
            let text = std::str::from_utf8(field).unwrap();
            u64::from_str_radix(text.trim_matches(|c| c == ' ' || c == '\0'), 8).unwrap()
        };
        assert_eq!(
            (
                number(&header[108..116]),
                number(&header[116..124]),
                number(&header[136..148])
            ),
            (0, 0, 0),
            "owner and time"
        );
        assert!(header[265..297].iter().all(|&b| b == 0), "owner names");
        let name =
            String::from_utf8(header[..100].split(|&b| b == 0).next().unwrap().to_vec()).unwrap();
        let size = u64::from_str_radix(std::str::from_utf8(&header[124..135]).unwrap(), 8).unwrap()
            as usize;
        names.push(name);
        at += 512 + size.div_ceil(512) * 512;
    }
    assert_eq!(
        names,
        [
            "classes.toml",
            "manifest.json",
            "model.mlmodelc/",
            "model.mlmodelc/model.mil",
            "model.mlmodelc/weights/",
            "model.mlmodelc/weights/weight.bin"
        ]
    );
    // Served and pulled with the printed entry.
    let host = Host::start();
    host.put("macos-arm64-coreml/fake-small/2026.12.1.tar", archive);
    let source = Source {
        base: url::Url::parse(&host.base).unwrap(),
        roots: Roots::Only(vec![host.root_pem.clone()]),
    };
    let data = tempfile::tempdir().unwrap();
    assert_eq!(
        pull(data.path(), &catalogue, &source, &mac(), "fake-small", None).unwrap(),
        Pulled::Installed("fake-small@2026.12.1".into())
    );
}

/// A Linux package goes the same way: `publish.sh --linux` wants its accuracy record, archives its two ONNX files, and a
/// Linux machine, which has no macOS version, installs the archive with the printed entry; a Mac is not offered it.
#[test]
fn publish_sh_makes_a_linux_archive_the_pull_installs() {
    let published = Published::new();
    let from = published
        .models
        .path()
        .join("linux-onnx/fake-small/2026.12.1");
    std::fs::create_dir_all(&from).unwrap();
    let classes = std::fs::read(published.package().join("classes.toml")).unwrap();
    let files = [
        ("classes.toml".to_owned(), classes),
        (sw_vision::ONNX_FP16.to_owned(), b"half".to_vec()),
        (sw_vision::ONNX_FP32.to_owned(), b"whole".to_vec()),
    ];
    for (name, bytes) in &files {
        std::fs::write(from.join(name), bytes).unwrap();
    }
    let hash = sw_vision::package_sha256(&files);
    let manifest = std::fs::read(published.package().join("manifest.json")).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    manifest["package_sha256"] = hash.as_str().into();
    std::fs::write(from.join("manifest.json"), manifest.to_string()).unwrap();
    let records = tempfile::tempdir().unwrap();
    let run = || {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/models/publish.sh");
        std::process::Command::new(script)
            .args(["--linux", "fake-small"])
            .env("SW_MODELS_DIR", published.models.path())
            .env("SW_MODELS_TOML", &published.toml)
            .env("SW_MODELS_ACCURACY", records.path())
            .output()
            .unwrap()
    };
    let unchecked = run();
    assert!(!unchecked.status.success());
    assert!(String::from_utf8_lossy(&unchecked.stderr).contains("no accuracy record for Linux"));
    std::fs::write(
        records.path().join("fake-small-2026.12.1-linux.json"),
        serde_json::json!({"package": {"package_sha256": hash}, "passed": true}).to_string(),
    )
    .unwrap();
    let out = run();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let catalogue = Catalogue::parse(&text[text.find("[[model]]").unwrap()..]).unwrap();
    let path = "linux-onnx/fake-small/2026.12.1.tar";
    let host = Host::start();
    let archive = published.models.path().join(".publish").join(path);
    host.put(path, std::fs::read(archive).unwrap());
    let source = Source {
        base: url::Url::parse(&host.base).unwrap(),
        roots: Roots::Only(vec![host.root_pem.clone()]),
    };
    let data = tempfile::tempdir().unwrap();
    let linux = Machine {
        platform: Some("linux-onnx".into()),
        os: None,
    };
    let pulled = |machine| {
        pull(
            data.path(),
            &catalogue,
            &source,
            machine,
            "fake-small",
            None,
        )
    };
    let a_mac = mac();
    refused(pulled(&a_mac), "not in this server's model catalogue");
    assert_eq!(
        pulled(&linux).unwrap(),
        Pulled::Installed("fake-small@2026.12.1".into())
    );
    assert_eq!(
        std::fs::read(
            data.path()
                .join("models/fake-small/2026.12.1/model-fp32.onnx")
        )
        .unwrap(),
        b"whole"
    );
}

/// A Neural Engine package is archived only with a record that this very package passed the accuracy check.
#[test]
fn publish_sh_wants_a_passed_accuracy_check_of_a_neural_engine_package() {
    let published = Published::new();
    let manifest = published.package().join("manifest.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    value["compute"] = serde_json::json!(["ane", "all"]);
    std::fs::write(&manifest, value.to_string()).unwrap();
    let records = tempfile::tempdir().unwrap();
    let env = [
        ("MIN_OS", "12.0"),
        ("SW_MODELS_ACCURACY", records.path().to_str().unwrap()),
    ];
    published.refused(&env, "has no accuracy record");
    let record = |hash: &str, passed: bool| {
        std::fs::write(
            records.path().join("fake-small-2026.12.1.json"),
            serde_json::json!({"package": {"package_sha256": hash}, "passed": passed}).to_string(),
        )
        .unwrap();
    };
    let hash = value["package_sha256"].as_str().unwrap();
    record(&"0".repeat(64), true);
    published.refused(&env, "another build");
    record(hash, false);
    published.refused(&env, "loses too much accuracy");
    record(hash, true);
    published.publish(&env);
    // A manifest that doesn't say what it is built for is not taken for a plain package.
    for compute in [
        None,
        Some(serde_json::json!([])),
        Some(serde_json::json!("ane")),
    ] {
        let mut odd = value.clone();
        match compute {
            Some(compute) => odd["compute"] = compute,
            None => _ = odd.as_object_mut().unwrap().remove("compute"),
        }
        std::fs::write(&manifest, odd.to_string()).unwrap();
        published.refused(&env, "compute");
    }
}

/// Without `MIN_OS`, `min_os` comes from the compiled model's Core ML specification version; with neither, the script
/// stops and says so.
#[test]
fn publish_sh_reads_min_os_from_the_compiled_model() {
    let published = Published::new();
    published.refused(&[], "set MIN_OS");
    // metadata.json is part of the compiled model, so the package hash changes with it: rewrite the manifest.
    std::fs::write(
        published.package().join("model.mlmodelc/metadata.json"),
        r#"[{"specificationVersion": 6}]"#,
    )
    .unwrap();
    let mut files: Vec<(String, Vec<u8>)> = vec![];
    for path in [
        "classes.toml",
        "model.mlmodelc/metadata.json",
        "model.mlmodelc/model.mil",
        "model.mlmodelc/weights/weight.bin",
    ] {
        files.push((
            path.to_owned(),
            std::fs::read(published.package().join(path)).unwrap(),
        ));
    }
    let manifest_path = published.package().join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["package_sha256"] = sw_vision::package_sha256(&files).into();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    let (catalogue, _, _) = published.publish(&[]);
    assert_eq!(
        catalogue
            .find("macos-arm64-coreml", "fake-small", None)
            .unwrap()
            .min_os
            .as_deref(),
        Some("12.0")
    );
}

/// The script refuses a package it should not publish, each with a clear message: a link, a stray file, files that do
/// not hash to the manifest's hash, a path too long for ustar, a model missing from models.toml, a licence outside the
/// list, and a manifest naming another version.
#[test]
fn publish_sh_refuses_what_it_should_not_publish() {
    let min = [("MIN_OS", "12.0")];
    let published = Published::new();
    let link = published.package().join("model.mlmodelc/link");
    std::os::unix::fs::symlink("/etc/hosts", &link).unwrap();
    published.refused(&min, "neither a file nor a directory");
    std::fs::remove_file(&link).unwrap();
    std::fs::write(published.package().join(".DS_Store"), b"").unwrap();
    published.refused(&min, "holds .DS_Store");
    std::fs::remove_file(published.package().join(".DS_Store")).unwrap();
    let weights = published
        .package()
        .join("model.mlmodelc/weights/weight.bin");
    let kept = std::fs::read(&weights).unwrap();
    std::fs::write(&weights, b"other weights").unwrap();
    published.refused(&min, "not to the manifest's");
    std::fs::write(&weights, kept).unwrap();
    let deep = published
        .package()
        .join(format!("model.mlmodelc/{}", "d".repeat(120)));
    std::fs::create_dir(&deep).unwrap();
    published.refused(&min, "too long for a ustar archive");
    std::fs::remove_dir(&deep).unwrap();
    published.refused(&[("MIN_OS", "twelve")], "not a version");
    let manifest_path = published.package().join("manifest.json");
    let original = std::fs::read(&manifest_path).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
    manifest["licence"] = "CC-BY-NC-4.0".into();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    published.refused(&min, "licence CC-BY-NC-4.0");
    // Two licences the server accepts are still not one.
    manifest["licence"] = "MIT BSD-2-Clause".into();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    published.refused(&min, "licence MIT BSD-2-Clause");
    manifest["licence"] = "MIT".into();
    manifest["version"] = "2026.12.2".into();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    published.refused(&min, "names fake-small@2026.12.2");
    std::fs::write(&manifest_path, original).unwrap();
    std::fs::write(
        &published.toml,
        "[[model]]\nname = \"other\"\nversion = \"9\"\n",
    )
    .unwrap();
    published.refused(&min, "is not in");
    assert!(
        !published
            .models
            .path()
            .join(".publish/macos-arm64-coreml/fake-small/2026.12.1.tar")
            .exists()
    );
}

/// A part file that is a symbolic link, or a hard link, to a file outside staging leaves that
/// file untouched; the pull starts over with a fresh part of its own and installs.
#[test]
fn a_linked_part_file_is_never_followed() {
    for hard in [false, true] {
        let case = Case::good();
        let outside = case.data.path().join("outside");
        std::fs::write(&outside, b"keep me").unwrap();
        std::fs::create_dir_all(case.part().parent().unwrap()).unwrap();
        if hard {
            std::fs::hard_link(&outside, case.part()).unwrap();
        } else {
            std::os::unix::fs::symlink(&outside, case.part()).unwrap();
        }
        assert_eq!(case.pull(None).unwrap(), Pulled::Installed("m@1".into()));
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep me", "hard: {hard}");
        // A fresh download: no Range from the link's length.
        assert_eq!(
            case.host.requests()[0].header("range"),
            None,
            "hard: {hard}"
        );
        assert!(!case.part().exists());
    }
}

/// Something else installed as `m@1` before the pull (another licence, or a broken package) is
/// refused with nothing downloaded, and the pull's stale part goes with it.
#[test]
fn another_package_at_the_path_is_refused_before_any_request() {
    let other_licence = test_host::package_files_where("m", "1", "licence", "Apache-2.0");
    let broken: Vec<(String, Vec<u8>)> = test_host::package_files("m", "1", "MIT")
        .into_iter()
        .filter(|(p, _)| p != "classes.toml")
        .collect();
    for installed in [other_licence, broken] {
        let case = Case::good();
        let target = case.data.path().join("models/m/1");
        for (path, bytes) in &installed {
            let path = target.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        std::fs::create_dir_all(case.part().parent().unwrap()).unwrap();
        std::fs::write(case.part(), b"stale").unwrap();
        let kind = refused(case.pull(None), "another package is installed as m@1 in");
        assert_eq!(kind, Kind::Refused);
        assert!(case.host.requests().is_empty());
        assert!(!case.part().exists());
        assert_eq!(
            std::fs::read_dir(case.data.path().join("models/.staging"))
                .unwrap()
                .count(),
            0
        );
    }
}

/// The catalogue pins the licence too; a manifest of another allowed licence is refused.
#[test]
fn a_manifest_licence_other_than_the_catalogue_is_refused() {
    let files = test_host::package_files_where("m", "1", "licence", "Apache-2.0");
    let hash = test_host::package_hash(&files);
    let case = Case::new("m", "1", test_host::archive(&files, &[]), &hash, "");
    refused(case.pull(None), "manifest gives licence");
    only_empty_staging(case.data.path());
}

/// A package that wins the race to the rename is kept when it is this one (same manifest
/// bytes), and refused when it is another; the pull's own copy is removed either way.
#[test]
fn a_package_installed_meanwhile_at_the_rename() {
    for (same, expect) in [(true, Ok("m@1")), (false, Err("installed as m@1"))] {
        let case = Case::good();
        let target = case.data.path().join("models/m/1");
        let files = if same {
            test_host::package_files("m", "1", "MIT")
        } else {
            test_host::package_files_where("m", "1", "source", "https://example.invalid/other")
        };
        let mut seam = |at: Seam| {
            if let Seam::Renaming = at {
                for (path, bytes) in &files {
                    let path = target.join(path);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, bytes).unwrap();
                }
            }
        };
        let never = AtomicBool::new(false);
        let result = pull_with(
            case.data.path(),
            &case.catalogue,
            &case.source(),
            &mac(),
            "m",
            None,
            &never,
            &mut seam,
        );
        match expect {
            Ok(key) => assert_eq!(result.unwrap(), Pulled::AlreadyInstalled(key.into())),
            Err(says) => {
                refused(result, says);
            }
        }
        assert_eq!(
            std::fs::read_dir(case.data.path().join("models/.staging"))
                .unwrap()
                .count(),
            0
        );
    }
}

/// The start's clean-up takes each package's lock before removing its files, so a pull that
/// takes its lock after the listing keeps its part, whatever the listing showed.
#[test]
fn the_start_cleanup_takes_each_lock_before_removing() {
    let data = tempfile::tempdir().unwrap();
    let staging = data.path().join("models/.staging");
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("x.tar.part"), b"running").unwrap();
    std::fs::write(staging.join("y.tar.part"), b"old").unwrap();
    let mut running = None;
    clean_staging_with(data.path(), &mut || {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(staging.join("x.lock"))
            .unwrap();
        lock.lock().unwrap();
        running = Some(lock);
    });
    let mut left: Vec<String> = std::fs::read_dir(&staging)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["x.lock", "x.tar.part"]);
}

/// A `206` whose `Content-Range` is not exactly the rest of the archive, or a `416`, discards
/// the part and asks once more for the whole archive, which installs. So does one with a signed field or two
/// `Content-Range` headers.
#[test]
fn a_206_not_for_the_rest_or_a_416_starts_over_once() {
    let archive = test_host::archive(&test_host::package_files("m", "1", "MIT"), &[]);
    for mode in [
        Mode::RangeOffOnce(RangeField::Start),
        Mode::RangeOffOnce(RangeField::End),
        Mode::RangeOffOnce(RangeField::Total),
        Mode::RangeOffOnce(RangeField::Signed),
        Mode::RangeOffOnce(RangeField::Doubled),
        Mode::UnsatisfiableOnce,
    ] {
        let case = Case::good();
        std::fs::create_dir_all(case.part().parent().unwrap()).unwrap();
        std::fs::write(case.part(), &archive[..1000]).unwrap();
        case.host.set_mode(mode);
        assert_eq!(
            case.pull(None).unwrap(),
            Pulled::Installed("m@1".into()),
            "{mode:?}"
        );
        let requests = case.host.requests();
        assert_eq!(requests.len(), 2, "{mode:?}: {requests:?}");
        assert_eq!(requests[0].header("range"), Some("bytes=1000-"));
        assert_eq!(requests[1].header("range"), None, "{mode:?}");
    }
}

/// The body is counted, so one longer than the archive is refused even without a
/// `Content-Length`.
#[test]
fn a_longer_body_without_a_length_is_refused() {
    let case = Case::good();
    case.host.set_mode(Mode::LongerUnsized(700));
    let kind = refused(case.pull(None), "longer than the catalogue's");
    assert_eq!(kind, Kind::Refused);
    only_empty_staging(case.data.path());
}

/// A pull told to stop while the host holds its answer ends at once as cancelled, keeping its
/// part file, and one told to stop at the rename installs nothing.
#[test]
fn a_cancelled_pull_stops_and_keeps_its_part() {
    let case = Case::good();
    case.host.set_mode(Mode::HoldOnce);
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (send, ended) = std::sync::mpsc::channel();
    {
        let (data, catalogue, source, cancel) = (
            case.data.path().to_owned(),
            case.catalogue.clone(),
            case.source(),
            cancel.clone(),
        );
        std::thread::spawn(move || {
            let _ = send.send(pull_with(
                &data,
                &catalogue,
                &source,
                &mac(),
                "m",
                None,
                &cancel,
                &mut |_| {},
            ));
        });
    }
    wait_for("the pull made no request", || {
        !case.host.requests().is_empty()
    });
    let told = Instant::now();
    cancel.store(true, Ordering::Release);
    let result = ended.recv_timeout(Duration::from_secs(5));
    // Let the held answer go, so a pull that did not stop ends too.
    case.host.release();
    let kind = refused(result.expect("the pull did not stop"), "was stopped");
    assert_eq!(kind, Kind::Cancelled);
    assert!(
        told.elapsed() < Duration::from_secs(1),
        "{:?}",
        told.elapsed()
    );
    assert!(case.part().exists());

    // Stopped at the commit point, just before the rename.
    let case = Case::good();
    let cancel = AtomicBool::new(false);
    let result = pull_with(
        case.data.path(),
        &case.catalogue,
        &case.source(),
        &mac(),
        "m",
        None,
        &cancel,
        &mut |at| {
            if let Seam::Renaming = at {
                cancel.store(true, Ordering::Release);
            }
        },
    );
    assert_eq!(refused(result, "was stopped"), Kind::Cancelled);
    assert!(!case.data.path().join("models/m").join("1").exists());
}

/// The kinds of failure the server's retries go by: a package for another platform or a newer macOS is unsuitable, a
/// host that is down is a transfer failure, and a wrong pin is a refusal.
#[test]
fn each_failure_has_its_kind() {
    let case = Case::good();
    let unknown = Machine {
        platform: None,
        os: OsVersion::parse("27.2"),
    };
    let unsuitable = pull(
        case.data.path(),
        &case.catalogue,
        &case.source(),
        &unknown,
        "m",
        None,
    );
    assert_eq!(refused(unsuitable, "no model packages"), Kind::Unsuitable);
    let old = Machine {
        platform: mac().platform,
        os: OsVersion::parse("11.0"),
    };
    let too_old = pull(
        case.data.path(),
        &case.catalogue,
        &case.source(),
        &old,
        "m",
        None,
    );
    assert_eq!(refused(too_old, "needs macOS"), Kind::Unsuitable);
    case.host.set_mode(Mode::Down);
    assert_eq!(refused(case.pull(None), "downloading m@1"), Kind::Transfer);
    // In the catalogue and not uploaded.
    case.host.set_mode(Mode::Serve);
    case.host.remove("macos-arm64-coreml/m/1.tar");
    assert_eq!(refused(case.pull(None), "404"), Kind::Absent);
    let files = test_host::package_files("m", "1", "MIT");
    let archive = test_host::archive(&files, &[]);
    let entry = test_host::entry_toml("m", "1", &archive, &test_host::package_hash(&files), "")
        .replace(&test_host::sha256(&archive), &"0".repeat(64));
    let wrong = Case::with_entry("m", "1", archive, &entry);
    assert_eq!(refused(wrong.pull(None), "SHA-256"), Kind::Refused);
}

/// Pulls the archive `publish.sh` left for an entry of the built-in catalogue from a test host: worth a run before it is
/// uploaded. Gives the installed package's directory.
fn pull_what_is_to_be_published(
    entry: impl Fn(&Catalogue) -> Option<&Entry>,
) -> (tempfile::TempDir, PathBuf) {
    let built_in = Catalogue::built_in().unwrap();
    let entry = entry(&built_in).unwrap();
    let published = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/.publish");
    let host = Host::start();
    let archive = std::fs::read(published.join(&entry.path)).unwrap();
    host.put(&entry.path, archive);
    let source = Source {
        base: url::Url::parse(&host.base).unwrap(),
        roots: Roots::Only(vec![host.root_pem.clone()]),
    };
    let data = tempfile::tempdir().unwrap();
    let pulled = pull(data.path(), &built_in, &source, &mac(), &entry.name, None);
    assert_eq!(pulled.unwrap(), Pulled::Installed(entry.key()));
    let dir = data
        .path()
        .join("models")
        .join(&entry.name)
        .join(&entry.version);
    let found = sw_vision::identify_package(&dir).unwrap();
    assert_eq!(found.package_sha256, entry.package_sha256);
    (data, dir)
}

/// `cargo test --profile trial -p sw-server --bin spywake -- --ignored the_search_archive`
#[test]
#[ignore = "needs the archive publish.sh makes"]
fn the_search_archive_to_publish_is_pulled_and_installed() {
    let (_data, dir) = pull_what_is_to_be_published(|c| c.search_for("macos-arm64-coreml"));
    sw_vision::load_search_package(&dir).unwrap();
}

/// `cargo test --profile trial -p sw-server --bin spywake -- --ignored the_enhance_archive`
#[test]
#[ignore = "needs the archive publish.sh makes"]
fn the_enhance_archive_to_publish_is_pulled_and_installed() {
    let (_data, dir) = pull_what_is_to_be_published(|c| c.enhance_for("macos-arm64-coreml"));
    sw_vision::enhance::load_enhance_package(&dir).unwrap();
    let notice = std::fs::read_to_string(dir.join(sw_vision::enhance::NOTICE)).unwrap();
    assert!(notice.contains("Redistributions in binary form"));
}
