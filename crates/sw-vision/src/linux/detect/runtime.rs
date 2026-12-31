//! ONNX Runtime, opened from a folder when it is first needed and never linked: the folder `lib` beside the program, or
//! the one `SPYWAKE_LIB_DIR` names (`tools/onnxruntime/fetch.sh` fills it). A server without it runs all the same and
//! says that nothing is detected.
//!
//! Microsoft's builds send usage data (the machine's processor, memory and system, and each model's figures) to Microsoft
//! unless `ORT_DISABLE_TELEMETRY` is set before they start. [`silence_onnx_runtime`] sets it, and [`get`] opens nothing without it.

use super::Precision;
use crate::VisionError;
use crate::outputs::{self, Family, Letterbox};
use crate::{ONNX_FP16, ONNX_FP32, RawDetection};
use ort::environment::Environment;
use ort::memory::DeviceType;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

const RUNTIME: &str = "libonnxruntime.so";
const WEBGPU: &str = "libonnxruntime_providers_webgpu.so";
const FOLDER: &str = "SPYWAKE_LIB_DIR";
const NO_TELEMETRY: &str = "ORT_DISABLE_TELEMETRY";

/// Most threads a look uses on the processor. More gain little and take from the recording.
const MOST_THREADS: usize = 4;

/// Turns ONNX Runtime's telemetry off for this process and the ones it starts. Call it first thing in `main`.
///
/// # Safety
///
/// No other thread may be running: the environment is not safe to change beside one that reads it.
#[allow(unsafe_code)]
pub unsafe fn silence_onnx_runtime() {
    // SAFETY: the caller's.
    unsafe { std::env::set_var(NO_TELEMETRY, "1") }
}

/// The library, open for the life of the process.
pub(super) struct Runtime {
    env: Environment,
    folder: PathBuf,
    /// The folder as an error may name it.
    called: &'static str,
    /// The graphics provider is registered; tried again when it failed.
    cards: Mutex<bool>,
}

/// The folder the libraries are in, and how to name it without saying where on the disk it is.
fn folder() -> Result<(PathBuf, &'static str), VisionError> {
    if let Some(folder) = std::env::var_os(FOLDER) {
        return Ok((PathBuf::from(folder), "the folder SPYWAKE_LIB_DIR names"));
    }
    let program = std::env::current_exe().map_err(|e| {
        VisionError::NotLoaded(format!("the program's own folder can't be found: {e}"))
    })?;
    let beside = program.parent().unwrap_or(Path::new("/")).join("lib");
    Ok((beside, "the lib folder beside the program"))
}

/// The library, opened by the first caller that manages to. A failure is not kept: the files may be put there later.
pub(super) fn get() -> Result<&'static Runtime, VisionError> {
    static RUNNING: OnceLock<Runtime> = OnceLock::new();
    static OPENING: Mutex<()> = Mutex::new(());
    let _opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(runtime) = RUNNING.get() {
        return Ok(runtime);
    }
    if std::env::var_os(NO_TELEMETRY).is_none_or(|v| v != "1") {
        return Err(VisionError::NotLoaded(
            "ONNX Runtime's telemetry was not turned off when the program started".to_string(),
        ));
    }
    let (folder, called) = folder()?;
    // Whole, because the library looks for a relative provider path beside itself.
    let folder = std::path::absolute(&folder).unwrap_or(folder);
    let library = folder.join(RUNTIME);
    if !library.exists() {
        return Err(VisionError::NotLoaded(format!(
            "ONNX Runtime is missing: {RUNTIME} is not in {called}"
        )));
    }
    let failed = |e: &dyn std::fmt::Display| {
        VisionError::NotLoaded(without_path(
            &format!("ONNX Runtime does not start: {e}"),
            &folder,
            called,
        ))
    };
    let env = ort::init_from(&library)
        .map_err(|e| failed(&e))?
        .with_telemetry(false)
        .build()
        .map_err(|e| failed(&e))?;
    let runtime = Runtime {
        env,
        folder,
        called,
        cards: Mutex::new(false),
    };
    Ok(RUNNING.get_or_init(|| runtime))
}

/// `text` on one line, with `path` replaced by `called`: no error carries where the server's folders are.
pub(super) fn without_path(text: &str, path: &Path, called: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match path.to_str() {
        Some(path) if path.len() > 1 => line.replace(path, called),
        _ => line,
    }
}

/// ort's builder errors carry the builder, which can't cross threads: only their text is kept.
fn text<T, R>(result: Result<T, ort::Error<R>>) -> Result<T, String> {
    result.map_err(|e| e.message().to_string())
}

impl Runtime {
    /// Opens the graphics provider, once.
    pub(super) fn cards(&self) -> Result<(), String> {
        let mut open = self.cards.lock().unwrap_or_else(PoisonError::into_inner);
        if !*open {
            let library = self.folder.join(WEBGPU);
            if !library.exists() {
                return Err(format!(
                    "the library for graphics cards is missing: {WEBGPU} is not in {}",
                    self.called
                ));
            }
            text(self.env.register_ep_library("webgpu", library))
                .map_err(|e| without_path(&e, &self.folder, self.called))?;
            *open = true;
        }
        Ok(())
    }

    /// The model in the package `dir`, ready to run: on the graphics card in `precision`, or on the processor.
    pub(super) fn session(
        &self,
        dir: &Path,
        precision: Option<Precision>,
    ) -> Result<Session, String> {
        let builder = text(Session::builder(&self.env))?;
        let builder = text(builder.with_optimization_level(GraphOptimizationLevel::Level3))?;
        // A worker waiting for the next picture must not spin.
        let builder = text(builder.with_intra_op_spinning(false))?;
        let threads = if precision.is_some() { 1 } else { threads() };
        let mut builder = text(builder.with_intra_threads(threads))?;
        if precision.is_some() {
            self.cards()?;
            let mut cards = self
                .env
                .devices()
                .filter(|d| d.ep().is_ok_and(|ep| ep.contains("WebGpu")))
                .filter(|d| d.hardware_device().ty() == DeviceType::GPU)
                .take(1)
                .peekable();
            if cards.peek().is_none() {
                return Err("ONNX Runtime finds no graphics card".to_string());
            }
            builder = text(builder.with_devices(cards, None))?;
            // Without it, the graph's few whole-number operators run on the processor, with a copy each way.
            builder =
                text(builder.with_config_entry("ep.webgpuexecutionprovider.enableInt64", "1"))?;
        }
        let file = match precision {
            Some(Precision::Half) => ONNX_FP16,
            Some(Precision::Full) | None => ONNX_FP32,
        };
        text(builder.commit_from_file(dir.join(file)))
            .map_err(|e| without_path(&e, dir, "the model package"))
    }
}

/// How many threads a look uses on this processor: half of what it has, and no more than [`MOST_THREADS`].
fn threads() -> usize {
    let has = std::thread::available_parallelism().map_or(1, usize::from);
    (has / 2).clamp(1, MOST_THREADS)
}

/// One look: 0 to 255 RGB planes in, detections in fractions of the picture out.
pub(super) fn look(
    session: &mut Session,
    family: Family,
    input: &[f32],
    letterbox: &Letterbox,
) -> Result<Vec<RawDetection>, String> {
    let side = usize::try_from(letterbox.side).map_err(|_| "input side too large")?;
    let tensor = text(TensorRef::from_array_view(([1usize, 3, side, side], input)))?;
    let out = text(session.run(ort::inputs!["image" => tensor]))?;
    let output = |name: &str| -> Result<(&[f32], usize), String> {
        let value = out
            .get(name)
            .ok_or_else(|| format!("the model has no {name} output"))?;
        let (size, values) = text(value.try_extract_tensor::<f32>())?;
        match size.as_ref() {
            &[1, _, columns] => Ok((values, usize::try_from(columns).unwrap_or(0))),
            _ => Err(format!("the {name} output is not of size [1, n, c]")),
        }
    };
    let (boxes, four) = output("boxes")?;
    let (scores, classes) = output("scores")?;
    if four != 4 {
        return Err("the boxes output does not hold centre boxes".to_string());
    }
    if !boxes.iter().chain(scores).all(|v| v.is_finite()) {
        return Err("the model's outputs are not numbers".to_string());
    }
    outputs::decode(family, boxes, scores, classes, letterbox).map_err(str::to_string)
}
