//! The Linux detector: a model package run by ONNX Runtime, on the graphics card through its WebGPU provider (Vulkan) or
//! on the processor.
//!
//! `runtime.rs` opens the libraries and makes a look, `letterbox.rs` makes the model's input, `trial.rs` decides, in a
//! process of its own, whether the card may be used, and `vulkan.rs` names it.

mod letterbox;
mod runtime;
mod trial;
#[allow(unsafe_code)]
mod vulkan;

pub use runtime::silence_onnx_runtime;
pub use trial::run_trial;

use crate::outputs::{self, Family, Letterbox};
use crate::{
    ClassMap, Detector, ModelInfo, PackageForm, Picture, Place, RawDetection, VisionError,
    load_package,
};
use ort::session::Session;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

/// Largest input side accepted from a manifest; the packaged models use 512 and 576.
const MAX_SIDE: u32 = 4096;

/// Which of a package's two models a graphics card runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    /// Float16: half the memory and about 1.6 times as fast.
    Half,
    /// Float32, for a card or driver that can't do the other.
    Full,
}

impl Precision {
    /// Its name on the command line and in the log: `fp16` or `fp32`.
    pub fn name(self) -> &'static str {
        match self {
            Precision::Half => "fp16",
            Precision::Full => "fp32",
        }
    }

    /// The precision of that name.
    pub fn parse(name: &str) -> Option<Precision> {
        [Precision::Half, Precision::Full]
            .into_iter()
            .find(|p| p.name() == name)
    }
}

/// Runs a Linux model package with ONNX Runtime.
///
/// [`load`](Self::load) checks the package, opens ONNX Runtime, finds out where the model is to run and has it look at one
/// black picture. [`Detector::detect`] letterboxes the picture on the processor as the Mac's detector does on its GPU, runs
/// the model and decodes its outputs with the same code. It blocks until the look is done, and keeps nothing of the picture.
///
/// One detector fills a card: a second beside it gains nothing.
pub struct OnnxDetector {
    info: ModelInfo,
    class_map: ClassMap,
    family: Family,
    side: u32,
    session: Session,
    /// The model's input, kept between looks.
    input: Vec<f32>,
    place: Place,
}

impl OnnxDetector {
    /// Lowest confidence returned; the class map's threshold does the real filtering.
    pub const FLOOR: f32 = outputs::FLOOR;

    /// Loads the package in `dir`. `compute`, the setting a Mac chooses by, is only recorded: it runs on the graphics card
    /// if that passes a trial, else on the processor ([`Detector::place`] says which). `trial` makes the command that runs
    /// [`run_trial`] in a process of its own.
    ///
    /// An error is in words a person can read in the server's health, and names no folder.
    pub fn load(
        dir: &Path,
        compute: &str,
        trial: &dyn Fn(&Path, Precision) -> Command,
    ) -> Result<OnnxDetector, VisionError> {
        let started = Instant::now();
        let (manifest, class_map) = load_package(dir)?;
        let id = manifest.info(compute).id();
        if PackageForm::of(dir) != PackageForm::Onnx {
            return Err(VisionError::NotLoaded(format!(
                "the installed {id} is made for a Mac"
            )));
        }
        let family = Family::parse(&manifest.family).ok_or_else(|| {
            VisionError::Unsupported(format!("model family {:?}", manifest.family))
        })?;
        if manifest.letterbox != "black" {
            return Err(VisionError::Unsupported(format!(
                "letterbox {:?}",
                manifest.letterbox
            )));
        }
        let side = manifest.input;
        let square = Letterbox::new(side, 1.0)
            .filter(|_| side <= MAX_SIDE)
            .ok_or_else(|| VisionError::BadPackage(format!("input side {side}")))?;
        let runtime = runtime::get()?;
        let input = vec![0f32; 3 * side as usize * side as usize];
        let ready = |precision| -> Result<Session, String> {
            let mut session = runtime.session(dir, precision)?;
            // The first look is much slower than the rest, and shows that the outputs can be read.
            runtime::look(&mut session, family, &input, &square)?;
            Ok(session)
        };

        let mut verdict = trial::verdict(&manifest.package_sha256, dir, trial);
        let mut session = None;
        if let Ok((_, precision)) = &verdict {
            match ready(Some(*precision)) {
                Ok(on_card) => session = Some(on_card),
                Err(e) => {
                    // Its trial went well and this process can't use it: a card lost while running stays lost until the
                    // server starts again.
                    let reason =
                        format!("the graphics card passed its trial and then failed ({e})");
                    trial::refuse(&manifest.package_sha256, &reason);
                    verdict = Err(reason);
                }
            }
        }
        let session = match session {
            Some(session) => session,
            None => ready(None).map_err(|e| {
                VisionError::NotLoaded(format!("{id} does not run on the processor: {e}"))
            })?,
        };
        let place = match &verdict {
            Ok((card, _)) => Place {
                card: true,
                name: card.clone(),
                reason: None,
            },
            Err(why) => Place {
                card: false,
                name: processor(),
                reason: Some(why.clone()),
            },
        };
        eprintln!(
            "sw-vision: loaded {id} on {} ({}) in {} ms{}",
            place.name,
            verdict
                .as_ref()
                .map_or("processor, fp32", |(_, p)| p.name()),
            started.elapsed().as_millis(),
            (place.reason.as_ref())
                .map(|why| format!("; no graphics card is used: {why}"))
                .unwrap_or_default()
        );
        Ok(OnnxDetector {
            info: manifest.info(compute),
            class_map,
            family,
            side,
            session,
            input,
            place,
        })
    }

    /// The class map read from the package's `classes.toml` at load, for the labels `detect` returns.
    pub fn class_map(&self) -> &ClassMap {
        &self.class_map
    }
}

impl Detector for OnnxDetector {
    fn model(&self) -> &ModelInfo {
        &self.info
    }

    fn place(&self) -> Option<&Place> {
        Some(&self.place)
    }

    fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
        let geometry = Letterbox::new(self.side, picture.aspect()).ok_or_else(|| {
            VisionError::Failed("the picture's aspect leaves no area in the input".to_string())
        })?;
        letterbox::letterbox(picture, &geometry, &mut self.input).map_err(VisionError::Failed)?;
        runtime::look(&mut self.session, self.family, &self.input, &geometry).map_err(|e| {
            if self.place.card {
                trial::forget(&self.info.package_sha256);
            }
            VisionError::Failed(e)
        })
    }
}

/// The processor's name, as the kernel gives it.
fn processor() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            let line = text.lines().find(|l| l.starts_with("model name"))?;
            Some(line.split_once(':')?.1.trim().to_string())
        })
        .unwrap_or_else(|| "processor".to_string())
}
