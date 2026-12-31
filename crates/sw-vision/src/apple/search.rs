//! The two halves of a search package, run by Core ML.

use super::coreml::{message, without_paths};
use super::gpu::{one_line, surface_buffer};
use crate::search::{self, Pictures, Rgb, SearchManifest, TOKENS, Tokens, Words};
use crate::{VisionError, search_manifest};
use cidre::ml::FeatureProvider as _;
use cidre::{arc, cv, ml, ns, objc};
use std::path::Path;

/// Name of the vector both halves give.
const VECTOR: &str = "vector";

/// Loads `part` of the package in `dir`.
fn model(
    dir: &Path,
    part: &str,
    units: ml::ComputeUnits,
) -> Result<arc::R<ml::Model>, VisionError> {
    let path = dir.join(part);
    let path = path
        .to_str()
        .ok_or_else(|| VisionError::BadPackage("package path is not UTF-8".to_string()))?;
    let mut cfg = ml::ModelCfg::new();
    cfg.set_compute_units(units);
    ml::Model::with_cfg(&ns::Url::with_fs_path_str(path, true), &cfg).map_err(|e| {
        VisionError::NotLoaded(without_paths(
            &format!("Core ML did not load {part}: {}", message(e)),
            dir,
        ))
    })
}

/// The input called `name`, for every prediction.
fn provider(
    name: &str,
    value: &ml::FeatureValue,
) -> Result<arc::R<ml::DictionaryFeatureProvider>, VisionError> {
    let dict =
        ns::Dictionary::with_keys_values(&[&*ns::String::with_str(name)], &[value.as_id_ref()]);
    ml::DictionaryFeatureProvider::with_dictionary(&dict)
        .map_err(|e| VisionError::NotLoaded(format!("no input for Core ML: {}", message(e))))
}

/// Runs `model` on `input` and reads its one vector of `length` numbers.
fn predict(
    model: &ml::Model,
    input: &ml::DictionaryFeatureProvider,
    length: usize,
) -> Result<Vec<f32>, VisionError> {
    let failed = |why: String| VisionError::Failed(one_line(&why));
    let out = model
        .prediction_from_features(input)
        .map_err(|e| failed(format!("Core ML prediction failed: {}", message(e))))?;
    let array = out
        .feature_value_for_name(&ns::String::with_str(VECTOR))
        .and_then(|v| v.multi_array())
        .ok_or_else(|| failed("the model gave no vector".into()))?;
    let sizes: Vec<usize> = array.shape().iter().map(|n| n.as_usize()).collect();
    let strides: Vec<usize> = array.strides().iter().map(|n| n.as_usize()).collect();
    let stride = strides.last().copied().unwrap_or(0);
    if sizes != [1, length] || stride == 0 || array.d_type() != ml::MultiArrayDType::F32 {
        return Err(failed("the model's vector has another size".into()));
    }
    let mut data: Vec<f32> = Vec::with_capacity(length);
    array.bytes(|ptr, bytes| {
        let len = usize::try_from(bytes).unwrap_or(0) / 4;
        if ptr.is_null() || !ptr.cast::<f32>().is_aligned() || (length - 1) * stride >= len {
            return;
        }
        // SAFETY: Core ML calls this handler synchronously with the array's storage, `bytes` bytes at `ptr`, valid for the
        // call. The pointer is not null and is aligned for `f32`, `len` values fit in `bytes`, and the slice is used only
        // inside the handler.
        let values = unsafe { std::slice::from_raw_parts(ptr.cast::<f32>(), len) };
        data.extend(values.iter().step_by(stride).take(length));
    });
    if data.len() != length || data.iter().any(|v: &f32| !v.is_finite()) {
        return Err(failed("the model's vector can't be read".into()));
    }
    Ok(data)
}

/// The picture half.
pub(crate) struct PictureModel {
    model: arc::R<ml::Model>,
    /// The model's input, held by `provider` and written before each prediction.
    input: arc::R<cv::PixelBuf>,
    provider: arc::R<ml::DictionaryFeatureProvider>,
    side: usize,
    length: usize,
}

// SAFETY: the Core ML model, its provider and the pixel buffer are owned by this value and used only through `&mut self`,
// so never from two threads at once; Core ML models and CoreVideo buffers may be used from any thread.
unsafe impl Send for PictureModel {}

impl PictureModel {
    pub(crate) fn load(dir: &Path, neural_engine: bool) -> Result<PictureModel, VisionError> {
        let SearchManifest { input, vector, .. } = search_manifest(dir)?;
        let _pool = objc::AutoreleasePoolPage::push();
        let units = if neural_engine {
            ml::ComputeUnits::CpuNe
        } else {
            ml::ComputeUnits::CpuGpu
        };
        let model = model(dir, search::PICTURE, units)?;
        let side = input as usize;
        let input = surface_buffer(side, side, cv::PixelFormat::_32_BGRA)
            .map_err(VisionError::NotLoaded)?;
        let provider = provider("image", &ml::FeatureValue::with_pixel_buf(&input))?;
        let mut loaded = PictureModel {
            model,
            input,
            provider,
            side,
            length: vector as usize,
        };
        // The first prediction is much slower than the rest, and proves the output is read.
        let black = Rgb::new(side, side, vec![0; side * side * 3]);
        loaded
            .vector(&black.ok_or(VisionError::BadGeometry)?)
            .map_err(|e| VisionError::NotLoaded(without_paths(&e.to_string(), dir)))?;
        Ok(loaded)
    }

    /// Copies `picture` into the input.
    fn fill(&mut self, picture: &Rgb) -> Result<(), VisionError> {
        if (picture.width(), picture.height()) != (self.side, self.side) {
            return Err(VisionError::BadGeometry);
        }
        let stride = self.input.bytes_per_row();
        let mut copied = false;
        // SAFETY: the buffer is locked for writing for the whole copy and unlocked after. While it is locked, CoreVideo maps
        // it at its base address for `bytes_per_row × height` bytes, which the slice is no longer than; nothing else has the
        // buffer meanwhile.
        unsafe {
            let flags = cv::pixel_buffer::LockFlags::DEFAULT;
            if self.input.lock_base_addr(flags).0 != 0 {
                return Err(VisionError::Failed("could not lock the input".into()));
            }
            let base = self.input.base_address_mut().cast::<u8>();
            if !base.is_null() && stride >= self.side * 4 {
                let to = std::slice::from_raw_parts_mut(base, stride * self.side);
                let rows = picture.data().chunks_exact(self.side * 3);
                for (from, to) in rows.zip(to.chunks_exact_mut(stride)) {
                    for ([r, g, b], bgra) in from
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .zip(to.as_chunks_mut::<4>().0)
                    {
                        *bgra = [*b, *g, *r, 255];
                    }
                }
                copied = true;
            }
            self.input.unlock_lock_base_addr(flags);
        }
        if copied {
            Ok(())
        } else {
            Err(VisionError::Failed("could not write the input".into()))
        }
    }
}

impl Pictures for PictureModel {
    fn vector(&mut self, picture: &Rgb) -> Result<Vec<f32>, VisionError> {
        let _pool = objc::AutoreleasePoolPage::push();
        self.fill(picture)?;
        predict(&self.model, &self.provider, self.length)
    }
}

/// The words half with its tokenizer.
pub(crate) struct WordsModel {
    manifest: SearchManifest,
    tokens: Tokens,
    model: arc::R<ml::Model>,
}

// SAFETY: as for `PictureModel`.
unsafe impl Send for WordsModel {}

impl WordsModel {
    pub(crate) fn load(dir: &Path) -> Result<WordsModel, VisionError> {
        let manifest = search_manifest(dir)?;
        let tokens = Tokens::read(&dir.join(search::TABLE))?;
        let _pool = objc::AutoreleasePoolPage::push();
        let model = model(dir, search::WORDS, ml::ComputeUnits::Cpu)?;
        Ok(WordsModel {
            manifest,
            tokens,
            model,
        })
    }
}

impl Words for WordsModel {
    fn vector(&mut self, typed: &str) -> Result<Vec<f32>, VisionError> {
        let _pool = objc::AutoreleasePoolPage::push();
        let numbers = self.tokens.encode(&self.manifest.line(typed));
        let sizes = ns::Array::from_slice_retained(&[1, TOKENS as i64].map(ns::Number::with_i64));
        let mut ids = ml::MultiArray::with_shape(&sizes, ml::MultiArrayDType::I32)
            .map_err(|e| VisionError::Failed(message(e)))?;
        for (at, number) in numbers.into_iter().enumerate() {
            ids.set(&ns::Number::with_i64(i64::from(number)), at as isize);
        }
        let input = provider("ids", &ml::FeatureValue::with_multi_array(&ids))?;
        predict(&self.model, &input, self.manifest.vector as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_search_package;

    /// The package gives the original model's vectors for one picture and one line. By hand, with the package fetch.sh
    /// built: `SW_SEARCH_PACKAGE=<dir> cargo test -p sw-vision -- --ignored the_package_gives`.
    #[test]
    #[ignore = "needs the search package"]
    fn the_package_gives_the_pinned_vectors() {
        let dir = std::path::PathBuf::from(std::env::var_os("SW_SEARCH_PACKAGE").unwrap());
        let started = std::time::Instant::now();
        load_search_package(&dir).unwrap();
        println!("checked in {:?}", started.elapsed());
        // `pinned` in tools/models/search/lines.py makes the same picture.
        let data = (0..224 * 224u32)
            .flat_map(|k| {
                let (x, y) = (k % 224, k / 224);
                let hill =
                    |cx: u32, cy: u32| 255u32.saturating_sub(x.abs_diff(cx) + y.abs_diff(cy)) as u8;
                [hill(60, 60), hill(160, 90), hill(110, 180)]
            })
            .collect();
        let picture = Rgb::new(224, 224, data).unwrap();
        let mut pinned = include_str!("../search/pinned.tsv")
            .lines()
            .map(|l| l.split(' ').map(|n| n.parse::<f32>().unwrap()).collect());
        let mut agrees = |ours: Vec<f32>| {
            let theirs: Vec<f32> = pinned.next().unwrap();
            let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
            let cosine = dot(&ours, &theirs) / (dot(&ours, &ours) * dot(&theirs, &theirs)).sqrt();
            println!("cosine {cosine}");
            cosine > 0.98
        };
        let mut words = WordsModel::load(&dir).unwrap();
        for neural_engine in [true, false] {
            let started = std::time::Instant::now();
            let mut pictures = PictureModel::load(&dir, neural_engine).unwrap();
            println!("loaded in {:?}", started.elapsed());
            let started = std::time::Instant::now();
            let vector = pictures.vector(&picture).unwrap();
            println!("a picture in {:?}", started.elapsed());
            if neural_engine {
                assert!(agrees(vector));
                assert!(agrees(words.vector("red car").unwrap()));
            }
        }
    }
}
