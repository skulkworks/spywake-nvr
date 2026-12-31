//! Test builds only: analysis without a real model or real video, for the server's API tests.
//!
//! Every function here first checks [`enabled`], which is a constant `false` unless the binary was built with the
//! test hooks (`sw_serve::TEST_HOOKS`, from `sw-serve`'s `test-fixtures` feature, which only this crate's
//! dev-dependencies enable), so a shipped build compiles all of it out. In a build with the hooks, the environment
//! variable `SW_TEST_ANALYSIS` (any value) turns it on:
//!
//! - two fake models are installed, `fake@1` and `fake@2` (so a test can change the model), with package hashes of
//!   64 `1`s and 64 `2`s;
//! - an installed package whose manifest gives family `fake` (the model pull's tests install one) runs with the
//!   same fake detector, under its own name and version;
//! - their detector reports, for a picture at `at_us`, every entry of `<data>/test-analysis.json` whose
//!   `[from_us, to_us]` holds `at_us`: a box moving in a straight line from `from` to `to` (`[x, y, w, h]`, fractions
//!   of the picture), of class `class` (1 person, the default, 2 vehicle or 3 animal: the detector's label is the class
//!   code) and confidence `confidence` (default 0.9). The file is read at
//!   every run, so a test writes it with times from its own clock while the server runs; a missing or unreadable file
//!   means no detections;
//! - if `<data>/test-analysis-delay-ms` holds a number, each detection takes that many milliseconds longer (read at
//!   every run), so a test can make analysis fall behind as on a slow server;
//! - if `<data>/test-analysis-fail-load` exists, loading a fake detector fails (every fake model when empty, or
//!   each `name@version` listed one per line), so tests can cover load failures at start and on model change;
//! - every camera's decoder is a `FakeDecoder` making 640×360 pictures from each access unit at its `wall_us`, with
//!   the same boxes painted bright on a grey picture, so motion sees what the detector reports. Each one built adds a
//!   line to `<data>/test-analysis-decoders`: the camera and the display aspect the real decoder would have been
//!   given (`none`, or width over height to 4 places), so a test sees when a camera's decoder is rebuilt and with what.
//!
//! Separately, `SW_TEST_TIMEZONE` (an IANA name) fixes the server's time zone for a test instead of the Mac's own
//! ([`timezone`]), and `SW_TEST_NEURAL_ENGINE` whether the Mac has a Neural Engine ([`neural_engine`]); neither needs
//! `SW_TEST_ANALYSIS`.
use super::models::Installed;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use sw_analysis::runtime::{DetectorFactory, LoadedDetector};
use sw_geom::{ClassCode, Rect, Us};
use sw_vision::fake::{FakeDecoder, FakeDetector};
use sw_vision::{ClassMap, Decoder, Detector, ModelInfo, Picture, RawDetection, VisionError};

/// Whether the hook is on: a build with the test hooks and `SW_TEST_ANALYSIS` set.
pub fn enabled() -> bool {
    sw_serve::TEST_HOOKS && std::env::var_os("SW_TEST_ANALYSIS").is_some()
}

/// Whether the machine is to be taken to have a Neural Engine, in a build with the test hooks: `SW_TEST_NEURAL_ENGINE`, `1`
/// or `0`. `None` when it is not set (or the build has no hooks): the machine's own.
pub fn neural_engine() -> Option<bool> {
    if !sw_serve::TEST_HOOKS {
        return None;
    }
    std::env::var_os("SW_TEST_NEURAL_ENGINE").map(|v| v == "1")
}

/// A fixed server time zone for a test, in a build with the test hooks: the IANA name in `SW_TEST_TIMEZONE`, or
/// `None` when it is not set (or the build has no hooks), so the server uses the system's. Fails, naming the variable,
/// when the name is not a time zone `jiff` knows, so the server does not start with it.
pub fn timezone() -> anyhow::Result<Option<String>> {
    if !sw_serve::TEST_HOOKS {
        return Ok(None);
    }
    let Some(name) = std::env::var_os("SW_TEST_TIMEZONE") else {
        return Ok(None);
    };
    let name = name.to_string_lossy().into_owned();
    jiff::tz::TimeZone::get(&name).map_err(|e| {
        anyhow::anyhow!("SW_TEST_TIMEZONE is {name:?}, which is not an IANA time zone name: {e}")
    })?;
    Ok(Some(name))
}

/// The fake models, when the hook is on.
pub fn fake_models() -> Vec<Installed> {
    if !enabled() {
        return vec![];
    }
    ["1", "2"]
        .into_iter()
        .filter_map(|version| {
            Some(Installed {
                model: sw_api::InstalledModel {
                    name: "fake".into(),
                    version: version.into(),
                    family: "fake".into(),
                    input: sw_api::Uint::try_from(512).ok()?,
                    licence: "MIT".into(),
                    package_sha256: version.repeat(64),
                    // Not named, so the settings page lists both and a test can change between them.
                    model: None,
                },
                dir: None,
                compute: vec!["gpu".into()],
                checkpoint_sha256: version.repeat(64),
            })
        })
        .collect()
}

/// Whether `<data>/test-analysis-fail-load` asks the hook to fail loading `name@version`.
fn fail_load(data: &Path, name: &str, version: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(data.join("test-analysis-fail-load")) else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let key = format!("{name}@{version}");
    trimmed.lines().any(|line| line.trim() == key)
}

/// How much longer `<data>/test-analysis-delay-ms` asks each detection to take: none when it is missing or not a
/// whole number of milliseconds.
fn delay(data: &Path) -> Option<std::time::Duration> {
    let text = std::fs::read_to_string(data.join("test-analysis-delay-ms")).ok()?;
    text.trim()
        .parse::<u64>()
        .ok()
        .map(std::time::Duration::from_millis)
}

/// The detector factory of a fake model (one with no package directory, or an installed package of family `fake`), when
/// the hook is on.
pub fn detector(data: &Path, model: &Installed) -> Option<DetectorFactory> {
    if !enabled() || (model.dir.is_some() && model.model.family != "fake") {
        return None;
    }
    let data = data.to_owned();
    let script = script_path(&data);
    let (name, version) = (model.model.name.clone(), model.model.version.clone());
    Some(Arc::new(move || {
        if fail_load(&data, &name, &version) {
            return Err(VisionError::NotLoaded(format!(
                "test hook failed to load {name}@{version}"
            )));
        }
        let (script, data) = (script.clone(), data.clone());
        let fake = FakeDetector::new(Box::new(move |at_us| {
            if let Some(delay) = delay(&data) {
                std::thread::sleep(delay);
            }
            Ok(boxes(&script, at_us)
                .into_iter()
                .map(|(rect, confidence, class)| RawDetection {
                    rect,
                    confidence,
                    label: u32::from(class),
                })
                .collect())
        }));
        let model = ModelInfo {
            name: name.clone(),
            version: version.clone(),
            ..fake.model().clone()
        };
        Ok(LoadedDetector {
            detector: Box::new(Named { fake, model }),
            classes: classes()?,
        })
    }))
}

/// The fake detector's class map: each label is the code of the class it names (person, vehicle, animal).
fn classes() -> Result<ClassMap, VisionError> {
    let labels = [sw_geom::PERSON, sw_geom::VEHICLE, sw_geom::ANIMAL]
        .map(|class| format!("{class} = {class}\n"))
        .concat();
    ClassMap::from_toml(&format!("[labels]\n{labels}"))
}

/// The fake detector under the fake model's own name and version, so health and runs name the model chosen.
struct Named {
    fake: FakeDetector,
    model: ModelInfo,
}

impl Detector for Named {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
        self.fake.detect(picture)
    }
}

/// A camera's fake decoder, when the hook is on, recorded with the camera's display aspect.
pub fn decoder(data: &Path, camera: &str, aspect: Option<f32>) -> Option<Box<dyn Decoder>> {
    if !enabled() {
        return None;
    }
    let line = match aspect {
        Some(aspect) => format!("{camera} {aspect:.4}\n"),
        None => format!("{camera} none\n"),
    };
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data.join("test-analysis-decoders"))
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    let script = script_path(data);
    Some(Box::new(FakeDecoder::new(
        640,
        360,
        Box::new(move |at_us, y| paint(&boxes(&script, at_us), y)),
    )))
}

fn script_path(data: &Path) -> PathBuf {
    data.join("test-analysis.json")
}

/// One scripted object.
#[derive(serde::Deserialize)]
struct Entry {
    from_us: Us,
    to_us: Us,
    from: [f32; 4],
    to: [f32; 4],
    #[serde(default = "confidence")]
    confidence: f32,
    #[serde(default = "person")]
    class: ClassCode,
}

fn confidence() -> f32 {
    0.9
}

fn person() -> ClassCode {
    sw_geom::PERSON
}

/// The scripted boxes at `at_us`, each with its confidence and class.
fn boxes(script: &Path, at_us: Us) -> Vec<(Rect, f32, ClassCode)> {
    let Ok(text) = std::fs::read(script) else {
        return vec![];
    };
    let Ok(entries) = serde_json::from_slice::<Vec<Entry>>(&text) else {
        return vec![];
    };
    entries
        .iter()
        .filter(|e| e.from_us <= at_us && at_us <= e.to_us)
        .filter_map(|e| {
            let span = e.to_us.saturating_sub(e.from_us).max(1) as f32;
            let k = at_us.saturating_sub(e.from_us) as f32 / span;
            let at = |i: usize| {
                let (a, b) = (e.from.get(i)?, e.to.get(i)?);
                Some(a + (b - a) * k)
            };
            Some((
                Rect::new(at(0)?, at(1)?, at(2)?, at(3)?).ok()?,
                e.confidence,
                e.class,
            ))
        })
        .collect()
}

/// Grey 640×360 luma with the boxes bright.
fn paint(boxes: &[(Rect, f32, ClassCode)], y: &mut [u8]) {
    const W: usize = 640;
    y.fill(80);
    for (r, _, _) in boxes {
        let px = |v: f32, n: usize| ((v.clamp(0.0, 1.0) * n as f32) as usize).min(n);
        let (x0, x1) = (px(r.x, W), px(r.right(), W));
        let (y0, y1) = (px(r.y, 360), px(r.bottom(), 360));
        for row in y0..y1 {
            if let Some(line) = y.get_mut(row * W + x0..row * W + x1) {
                line.fill(200);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scripted_box_moves_in_a_line_and_is_painted() {
        let dir = tempfile::tempdir().unwrap();
        let script = script_path(dir.path());
        assert!(boxes(&script, 5).is_empty());
        std::fs::write(
            &script,
            r#"[{"from_us":0,"to_us":10,"from":[0.0,0.0,0.1,0.1],"to":[0.5,0.5,0.1,0.1]}]"#,
        )
        .unwrap();
        let found = boxes(&script, 5);
        assert_eq!(found.len(), 1);
        assert!((found[0].0.x - 0.25).abs() < 1e-6);
        assert_eq!(found[0].1, 0.9);
        assert!(boxes(&script, 11).is_empty());
        let mut y = vec![0u8; 640 * 360];
        paint(&found, &mut y);
        assert_eq!(y[0], 80);
        assert_eq!(
            y[(0.3 * 360.0) as usize * 640 + (0.3 * 640.0) as usize],
            200
        );
        // Off in unit tests: no hook without the environment variable.
        assert!(fake_models().is_empty());
    }

    #[test]
    fn a_scripted_box_says_its_class_and_is_a_person_when_it_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let script = script_path(dir.path());
        std::fs::write(
            &script,
            r#"[{"from_us":0,"to_us":10,"from":[0.1,0.1,0.2,0.2],"to":[0.1,0.1,0.2,0.2],"class":2},
                {"from_us":0,"to_us":10,"from":[0.5,0.5,0.1,0.2],"to":[0.6,0.5,0.1,0.2]}]"#,
        )
        .unwrap();
        let found = boxes(&script, 5);
        assert_eq!(
            found.iter().map(|b| b.2).collect::<Vec<_>>(),
            [sw_geom::VEHICLE, sw_geom::PERSON]
        );
        // The detector's labels are the class codes, so each maps to its own class.
        let map = classes().unwrap();
        assert_eq!(map.map(sw_geom::VEHICLE as u32), Some(sw_geom::VEHICLE));
        assert_eq!(map.map(sw_geom::PERSON as u32), Some(sw_geom::PERSON));
    }
}
