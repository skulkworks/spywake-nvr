//! What the Linux server has of its own: decoding camera video, and the detector.

mod decode;
mod detect;

pub(crate) use decode::DecodedPicture;
pub use decode::{DecodesOn, Decoding, LinuxDecoder, decode_group, unreadable_reads};
pub use detect::{OnnxDetector, Precision, run_trial, silence_onnx_runtime};
