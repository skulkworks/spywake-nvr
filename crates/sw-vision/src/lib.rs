//! Portable vision traits, analysis picture, class map, model package reader, deterministic fakes, letterbox
//! geometry and output decoding for detectors, and the WebP still encoder, plus on macOS the VideoToolbox decoder,
//! the Core ML detector and what makes a recording playable in every browser, and on Linux the decoder for graphics
//! cards and the processor and the ONNX Runtime detector.

#![deny(unsafe_code)]
#![deny(missing_docs)]

// One of the places allowed `unsafe` (the others are `webp/libwebp.rs`, the WebP encoder's libwebp calls, and on Linux
// `linux/decode/vaapi.rs`, for one `Send`, and `linux/detect/vulkan.rs`, which asks Vulkan for the card's name): it calls
// VideoToolbox, CoreVideo, Metal and Core ML (`vt.rs`, `vt_encode.rs`, `gpu.rs`, `coreml.rs` and `enhance.rs` in non-test code). Outside it,
// only `picture.rs` names an Apple item (the decoder's pixel buffer), and only inside `cfg(target_os = "macos")`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod apple;
pub mod class_map;
// Only a Mac runs its model so far.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod enhance;
pub mod error;
pub mod fake;
#[cfg(target_os = "linux")]
pub mod linux;
// Letterbox geometry and output decoding, for the Core ML detector and the Linux one.
mod outputs;
pub mod package;
pub mod picture;
// Only a Mac makes one so far.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod playable;
pub mod search;
// Checks on what cameras send, made before a decoder sees it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod stream;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod test_mp4;
pub mod traits;
// The WebP still encoder (portable); its libwebp calls, in `webp/libwebp.rs`, are `unsafe`.
mod webp;

pub use class_map::*;
pub use error::*;
pub use package::*;
pub use picture::*;
pub use search::*;
pub use traits::*;
pub use webp::{WebpEncoder, webp_to_png};

#[cfg(target_os = "linux")]
pub use linux::OnnxDetector;

#[cfg(target_os = "macos")]
pub use apple::CoreMlDetector;
#[cfg(target_os = "macos")]
pub use apple::VtDecoder;
#[cfg(target_os = "macos")]
pub use apple::has_neural_engine;
#[cfg(target_os = "macos")]
pub use apple::{EnhanceModel, Photo};
#[cfg(target_os = "macos")]
pub use apple::{can_make_playable, make_playable};
#[cfg(target_os = "macos")]
pub use apple::{decode_group, decode_group_until};
#[cfg(target_os = "linux")]
pub use linux::{LinuxDecoder, decode_group};

/// Whether this machine has a Neural Engine: only Macs do.
#[cfg(not(target_os = "macos"))]
pub fn has_neural_engine() -> bool {
    false
}
