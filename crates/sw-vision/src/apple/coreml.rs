//! The Core ML detector: a model package run on the GPU or the Neural Engine.

use super::gpu::{LetterboxPass, one_line};
use crate::outputs::{self, Family, Letterbox};
use crate::{ClassMap, Detector, ModelInfo, Picture, RawDetection, VisionError, load_package};
use cidre::{arc, ml, ns, objc};
use std::path::Path;
use std::time::{Duration, Instant};

/// Name of the image input and the two outputs every packaged model has (tools/models' `convert.py`).
const INPUT: &str = "image";
const BOXES: &str = "boxes";
const SCORES: &str = "scores";

/// Largest input side accepted from a manifest; the packaged models use 512 to 704.
const MAX_SIDE: u32 = 4096;

/// Most values read from one output, a guard against a malformed model (the packaged models give 300 × 91).
const MAX_VALUES: usize = 1_000_000;

/// Whether Core ML has a Neural Engine to run on: every Apple Silicon Mac has one, a virtual machine may not. Asked once.
pub fn has_neural_engine() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| {
        let _pool = objc::AutoreleasePoolPage::push();
        ml::all_compute_devices()
            .iter()
            .any(|device| format!("{device:?}").contains("MLNeuralEngineComputeDevice"))
    })
}

/// Runs an RF-DETR or D-FINE model package with Core ML.
///
/// [`load`](Self::load) checks the package with [`load_package`] (hash and licence), loads its `model.mlmodelc` from
/// the same directory with the Core ML compute units of the chosen policy, prepares the GPU letterbox and runs one
/// warm-up prediction. [`Detector::detect`] then letterboxes the picture on the GPU into a square BGRA input (black
/// bars, BT.601 video range), runs the model, decodes its outputs per family and maps the boxes back to fractions of
/// the picture. It blocks until the GPU and Core ML are done; nothing of the picture is kept after it returns.
///
/// Labels are the model's own numbering, for the package's class map: COCO category ids for RF-DETR (`coco.toml`),
/// the raw column index 0 to 79 for D-FINE (`coco80.toml`). Every detection of confidence [`FLOOR`](Self::FLOOR) or
/// more is returned, highest first, at most 300.
///
/// Each instance has its own Core ML model, command queue and buffers; instances share only the Metal device and the
/// compiled letterbox pipeline, which are thread-safe. A failed `detect` leaves the instance as it was.
pub struct CoreMlDetector {
    info: ModelInfo,
    class_map: ClassMap,
    family: Family,
    side: u32,
    model: arc::R<ml::Model>,
    /// The model's input: a feature provider holding the letterbox pass's BGRA buffer, made once.
    provider: arc::R<ml::DictionaryFeatureProvider>,
    pass: LetterboxPass,
    units: ml::ComputeUnits,
    listed: bool,
    load_time: Duration,
}

// SAFETY: the Core ML model and feature provider are owned by this detector and used only through `&mut self` (in
// `detect`) or `&self`, so never from two threads at once; Core ML models may be used from any thread. The letterbox
// pass is `Send` (see `gpu.rs`). Nothing here is shared with another instance except the thread-safe Metal device and
// pipeline inside the pass.
unsafe impl Send for CoreMlDetector {}

impl CoreMlDetector {
    /// Lowest confidence returned; the class map's threshold does the real filtering.
    pub const FLOOR: f32 = outputs::FLOOR;

    /// Loads the model package in `dir` (the server's own copy, `<data>/models/<name>/<version>/`) for the compute
    /// policy `compute`: `"gpu"` (Core ML CPU and GPU), `"ane"` (CPU and Neural Engine) or `"all"`.
    ///
    /// Errors: an unknown policy, an unknown family or a letterbox other than `"black"` are
    /// [`VisionError::Unsupported`]; the package checks return what [`load_package`] returns; a model Core ML will
    /// not load, or whose warm-up prediction fails, is [`VisionError::NotLoaded`]; no Metal device is `Unsupported`.
    ///
    /// A policy the manifest's `compute` does not list still loads and runs, with one line on standard error saying
    /// so. Every load writes one line with the model, the policy, the compute units and the load time.
    pub fn load(dir: &Path, compute: &str) -> Result<CoreMlDetector, VisionError> {
        let started = Instant::now();
        let units = match compute {
            "gpu" => ml::ComputeUnits::CpuGpu,
            "ane" => ml::ComputeUnits::CpuNe,
            "all" => ml::ComputeUnits::All,
            _ => {
                return Err(VisionError::Unsupported(format!(
                    "compute policy {compute:?}"
                )));
            }
        };
        let (manifest, class_map) = load_package(dir)?;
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
        if side == 0 || side > MAX_SIDE {
            return Err(VisionError::BadPackage(format!("input side {side}")));
        }
        let info = manifest.info(compute);
        let listed = manifest.compute.iter().any(|c| c == compute);

        let _pool = objc::AutoreleasePoolPage::push();
        let path = dir.join("model.mlmodelc");
        let path = path
            .to_str()
            .ok_or_else(|| VisionError::BadPackage("package path is not UTF-8".to_string()))?;
        let url = ns::Url::with_fs_path_str(path, true);
        let mut cfg = ml::ModelCfg::new();
        cfg.set_compute_units(units);
        let model = ml::Model::with_cfg(&url, &cfg).map_err(|e| {
            VisionError::NotLoaded(without_paths(
                &format!("Core ML did not load the model: {}", e.localized_desc()),
                dir,
            ))
        })?;
        let pass = LetterboxPass::new(side).map_err(VisionError::Unsupported)?;
        let value = ml::FeatureValue::with_pixel_buf(pass.input());
        if !value
            .image_buf()
            .is_some_and(|b| std::ptr::addr_eq(b, pass.input()))
        {
            return Err(VisionError::NotLoaded(
                "Core ML copied the input buffer instead of holding it".to_string(),
            ));
        }
        let dict = ns::Dictionary::with_keys_values(
            &[&*ns::String::with_str(INPUT)],
            &[value.as_id_ref()],
        );
        let provider = ml::DictionaryFeatureProvider::with_dictionary(&dict).map_err(|e| {
            VisionError::NotLoaded(without_paths(
                &format!("no input for Core ML: {}", e.localized_desc()),
                dir,
            ))
        })?;
        let detector = CoreMlDetector {
            info,
            class_map,
            family,
            side,
            model,
            provider,
            pass,
            units,
            listed,
            load_time: Duration::ZERO,
        };
        // The first prediction is much slower than the rest; doing it here keeps it out of the first `detect` and
        // proves the outputs decode. The input is the black buffer the pass starts with.
        let square = Letterbox::new(side, 1.0)
            .ok_or_else(|| VisionError::BadPackage(format!("input side {side}")))?;
        detector.predict(&square).map_err(|e| {
            VisionError::NotLoaded(without_paths(
                &format!("the warm-up prediction failed: {e}"),
                dir,
            ))
        })?;
        let detector = CoreMlDetector {
            load_time: started.elapsed(),
            ..detector
        };
        for line in detector.load_messages(&manifest.compute) {
            eprintln!("{line}");
        }
        Ok(detector)
    }

    /// The class map read from the package's `classes.toml` at load, for the labels `detect` returns.
    pub fn class_map(&self) -> &ClassMap {
        &self.class_map
    }

    /// Time [`load`](Self::load) took: the package hash, the Core ML load, the GPU setup and the warm-up prediction.
    pub fn load_time(&self) -> Duration {
        self.load_time
    }

    /// The Core ML compute units the model was loaded with: `"cpu_and_gpu"`, `"cpu_and_ne"` or `"all"`.
    ///
    /// These are the devices Core ML may use. The devices its compute plan prefers per operation are not available:
    /// the bindings (cidre 0.29) have no `MLComputePlan`.
    pub fn compute_units(&self) -> &'static str {
        units_name(self.units)
    }

    /// Whether the package's manifest lists the compute policy this detector was loaded with.
    pub fn policy_listed(&self) -> bool {
        self.listed
    }

    /// The lines `load` writes to standard error: one for the load, and one more if the policy is not listed.
    pub(crate) fn load_messages(&self, listed: &[String]) -> Vec<String> {
        let mut lines = vec![format!(
            "sw-vision: loaded {} for compute {} (Core ML {}) in {} ms; compute plan devices not read (no MLComputePlan binding in cidre 0.29)",
            self.info.id(),
            self.info.compute,
            self.compute_units(),
            self.load_time.as_millis()
        )];
        if !self.listed {
            lines.push(format!(
                "sw-vision: compute {} is not in {}'s compute list {:?}; it runs, but the package's measurements and comparison hold only for the listed policies",
                self.info.compute,
                self.info.id(),
                listed
            ));
        }
        lines
    }

    /// Runs the model on the input as the letterbox pass left it and decodes the outputs for `letterbox`.
    fn predict(&self, letterbox: &Letterbox) -> Result<Vec<RawDetection>, String> {
        let out = self
            .model
            .prediction_from_features(&*self.provider)
            .map_err(|e| {
                one_line(&format!(
                    "Core ML prediction failed: {}",
                    e.localized_desc()
                ))
            })?;
        let (boxes, four) = tensor(&*out, BOXES)?;
        if four != 4 {
            return Err("the boxes output does not hold centre boxes".to_string());
        }
        let (scores, classes) = tensor(&*out, SCORES)?;
        outputs::decode(self.family, &boxes, &scores, classes, letterbox).map_err(str::to_string)
    }

    /// The BGRA model input the last `detect` built, `side × side × 4` bytes; for the comparison with the prototype.
    #[cfg(test)]
    pub(crate) fn input_bgra(&self) -> Vec<u8> {
        super::gpu::read_bgra(self.pass.input())
    }
}

impl Detector for CoreMlDetector {
    fn model(&self) -> &ModelInfo {
        &self.info
    }

    fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
        // Core ML and Metal hand back autoreleased objects; a worker thread has no pool of its own.
        let _pool = objc::AutoreleasePoolPage::push();
        let letterbox = Letterbox::new(self.side, picture.aspect()).ok_or_else(|| {
            VisionError::Failed("the picture's aspect leaves no area in the input".to_string())
        })?;
        self.pass
            .run(picture, &letterbox)
            .map_err(VisionError::Failed)?;
        self.predict(&letterbox).map_err(VisionError::Failed)
    }
}

/// What Core ML says is wrong.
pub(crate) fn message(error: &ns::Error) -> String {
    error.localized_desc().to_string()
}

/// What stands in for the package's location in an error message.
const PACKAGE: &str = "the model package";

/// A Core ML message on one line, with the package directory and every `file://` URL replaced by
/// [`PACKAGE`]: the server's data directory sits under a home directory, which no error should carry.
pub(crate) fn without_paths(message: &str, dir: &Path) -> String {
    // Each URL is replaced whole first, keeping the punctuation that ends its sentence.
    let mut text = one_line(message)
        .split(' ')
        .map(|word| match word.find("file://") {
            Some(at) => {
                let tail = word.trim_end_matches(['.', ',', ';', ':', ')', '"', '\'']);
                let end = word.get(tail.len()..).unwrap_or_default();
                format!("{}{PACKAGE}{end}", word.get(..at).unwrap_or_default())
            }
            None => word.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    // Then the directory as given and as Core ML resolves it (`/var` is `/private/var` on macOS), longest first.
    let mut paths: Vec<String> = [Some(dir.to_path_buf()), dir.canonicalize().ok()]
        .into_iter()
        .flatten()
        .filter_map(|p| p.to_str().map(str::to_string))
        .filter(|p| p.len() > 1)
        .collect();
    paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for path in paths {
        text = text.replace(&path, PACKAGE);
    }
    text
}

fn units_name(units: ml::ComputeUnits) -> &'static str {
    match units {
        ml::ComputeUnits::Cpu => "cpu_only",
        ml::ComputeUnits::CpuGpu => "cpu_and_gpu",
        ml::ComputeUnits::All => "all",
        ml::ComputeUnits::CpuNe => "cpu_and_ne",
    }
}

/// Reads output `name`, a float32 array of shape `[1, n, c]`, as `n × c` values in row order; returns them and `c`.
fn tensor(out: &impl ml::FeatureProvider, name: &str) -> Result<(Vec<f32>, usize), String> {
    let array = out
        .feature_value_for_name(&ns::String::with_str(name))
        .and_then(|v| v.multi_array())
        .ok_or_else(|| format!("the model has no {name} output"))?;
    let shape: Vec<usize> = array.shape().iter().map(|n| n.as_usize()).collect();
    let strides: Vec<usize> = array.strides().iter().map(|n| n.as_usize()).collect();
    let (&[1, rows, cols], &[_, row_stride, col_stride]) = (shape.as_slice(), strides.as_slice())
    else {
        return Err(format!("the {name} output is not of shape [1, n, c]"));
    };
    if array.d_type() != ml::MultiArrayDType::F32 {
        return Err(format!("the {name} output is not float32"));
    }
    let count = rows
        .checked_mul(cols)
        .filter(|&n| n > 0 && n <= MAX_VALUES)
        .ok_or_else(|| format!("the {name} output has a bad size"))?;
    // Index of the last value, which must lie inside the array's storage.
    let last = rows
        .checked_sub(1)
        .and_then(|r| r.checked_mul(row_stride))
        .and_then(|r| cols.checked_sub(1)?.checked_mul(col_stride)?.checked_add(r))
        .ok_or_else(|| format!("the {name} output has bad strides"))?;
    let mut data = Vec::with_capacity(count);
    array.bytes(|ptr, byte_len| {
        let Ok(byte_len) = usize::try_from(byte_len) else {
            return;
        };
        let len = byte_len / 4;
        if ptr.is_null()
            || !ptr.cast::<f32>().is_aligned()
            || last >= len
            || byte_len > isize::MAX as usize
        {
            return;
        }
        // SAFETY: Core ML calls this handler synchronously with the array's storage, `byte_len` bytes at `ptr`, valid
        // for the call. The pointer is not null and is aligned for `f32`, `len` values fit in `byte_len` bytes, and the
        // slice is used only inside the handler.
        let values = unsafe { std::slice::from_raw_parts(ptr.cast::<f32>(), len) };
        for r in 0..rows {
            let row = values.get(r.saturating_mul(row_stride)..).unwrap_or(&[]);
            data.extend(row.iter().step_by(col_stride.max(1)).take(cols));
        }
    });
    if data.len() != count {
        return Err(format!("could not read the {name} output"));
    }
    Ok((data, cols))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every Mac Core ML packages run on has one; a virtual machine may not, and then either answer is right.
    #[test]
    fn a_real_apple_silicon_mac_has_a_neural_engine() {
        let sysctl = |name: &str| {
            let out = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", name])
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        if sysctl("kern.hv_vmm_present") == "0" && sysctl("hw.optional.arm64") == "1" {
            assert!(has_neural_engine());
        }
    }

    /// Core ML may leave room at the end of each row; none of it may reach the values.
    #[test]
    fn an_output_is_read_without_the_room_between_its_rows() {
        let numbers = |n: [i64; 3]| ns::Array::from_slice_retained(&n.map(ns::Number::with_i64));
        let mut array = ml::MultiArray::with_strides(
            numbers([1, 2, 3]),
            ml::MultiArrayDType::F32,
            numbers([16, 8, 1]),
        );
        for at in 0..6 {
            array.set(&ns::Number::with_f32(at as f32), at);
        }
        let value = ml::FeatureValue::with_multi_array(&array);
        let dict = ns::Dictionary::with_keys_values(
            &[&*ns::String::with_str(BOXES)],
            &[value.as_id_ref()],
        );
        let out = ml::DictionaryFeatureProvider::with_dictionary(&dict).unwrap();
        let want = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(tensor(&*out, BOXES).unwrap(), (want, 3));
    }

    #[test]
    fn errors_name_the_package_not_its_path() {
        let dir = Path::new("/Users/someone/data/models/m/1");
        let got = without_paths(
            "bad \"file:///Users/someone/data/models/m/1/model.mlmodelc/\", see\n/Users/someone/data/models/m/1/x.",
            dir,
        );
        assert_eq!(got, "bad \"the model package\", see the model package/x.");
        assert_eq!(without_paths("no path here", dir), "no path here");
    }
}
