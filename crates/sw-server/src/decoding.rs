//! The decoder that turns a camera's video into analysis pictures on this machine.
//!
//! A Mac has one way, VideoToolbox. On Linux each camera is decoded on a graphics card or on the processor
//! (`sw_vision::LinuxDecoder`): which one, and why not the card, goes to the log when it changes and to the local status
//! ([`status`]).

use sw_analysis::runtime::UnreadableReads;
use sw_vision::{Decoder, VisionError};

/// Makes `camera`'s decoder, whose pictures are at `aspect` (width over height, 16:9 when `None`).
#[cfg(target_os = "macos")]
pub fn decoder(_camera: &str, aspect: Option<f32>) -> Result<Box<dyn Decoder>, VisionError> {
    Ok(Box::new(sw_vision::VtDecoder::new(aspect)?))
}

/// The count of decoder pictures that could not be read, where the platform's decoder keeps one.
#[cfg(target_os = "macos")]
pub fn unreadable_reads() -> Option<UnreadableReads> {
    Some(std::sync::Arc::new(sw_vision::apple::unreadable_reads))
}

/// Where each camera is decoded, for the local status; null where there is only one way.
#[cfg(not(target_os = "linux"))]
pub fn status() -> serde_json::Value {
    serde_json::Value::Null
}

#[cfg(target_os = "linux")]
pub use linux::{decoder, status, unreadable_reads};

#[cfg(target_os = "linux")]
mod linux {
    use super::{Decoder, UnreadableReads, VisionError};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use sw_vision::LinuxDecoder;
    use sw_vision::linux::{DecodesOn, Decoding};

    /// Every camera being decoded, by id, with the token of the decoder that says so.
    static CAMERAS: Mutex<BTreeMap<String, (Arc<()>, Decoding)>> = Mutex::new(BTreeMap::new());

    fn cameras() -> MutexGuard<'static, BTreeMap<String, (Arc<()>, Decoding)>> {
        CAMERAS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps a camera's entry for as long as its decoder lives.
    struct Entry {
        camera: String,
        token: Arc<()>,
    }

    impl Entry {
        fn set(&self, now: &Decoding) {
            eprintln!("camera {}: {}", self.camera, sentence(now));
            cameras().insert(self.camera.clone(), (Arc::clone(&self.token), now.clone()));
        }
    }

    impl Drop for Entry {
        fn drop(&mut self) {
            let mut cameras = cameras();
            // A camera added again can have its new decoder before the old one has gone.
            if cameras
                .get(&self.camera)
                .is_some_and(|(token, _)| Arc::ptr_eq(token, &self.token))
            {
                cameras.remove(&self.camera);
            }
        }
    }

    fn sentence(now: &Decoding) -> String {
        let on = match &now.on {
            DecodesOn::Card(name) => name.as_str(),
            DecodesOn::Processor => "the processor",
        };
        match &now.because {
            Some(because) => format!("video is decoded on {on} ({because})"),
            None => format!("video is decoded on {on}"),
        }
    }

    pub fn decoder(camera: &str, aspect: Option<f32>) -> Result<Box<dyn Decoder>, VisionError> {
        let entry = Entry {
            camera: camera.to_owned(),
            token: Arc::default(),
        };
        let decoder = LinuxDecoder::new(aspect)?.on_change(move |now| entry.set(now));
        Ok(Box::new(decoder))
    }

    pub fn unreadable_reads() -> Option<UnreadableReads> {
        Some(Arc::new(sw_vision::linux::unreadable_reads))
    }

    pub fn status() -> serde_json::Value {
        cameras()
            .iter()
            .map(|(id, (_, now))| {
                let on = match &now.on {
                    DecodesOn::Card(name) => name.as_str(),
                    DecodesOn::Processor => "processor",
                };
                (
                    id.clone(),
                    serde_json::json!({"on": on, "because": now.because}),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The status follows a camera's newest decoder, and forgets the camera with it.
        #[test]
        fn a_camera_is_in_the_status_while_its_decoder_lives() {
            let entry = || Entry {
                camera: "a-test-camera".to_owned(),
                token: Arc::default(),
            };
            let on = |on, because: Option<&str>| Decoding {
                on,
                because: because.map(str::to_owned),
            };
            let (old, new) = (entry(), entry());
            old.set(&on(DecodesOn::Card("A card".to_owned()), None));
            assert_eq!(
                status()["a-test-camera"],
                serde_json::json!({"on": "A card", "because": null})
            );
            let processor = on(DecodesOn::Processor, Some("no graphics card"));
            new.set(&processor);
            drop(old);
            assert_eq!(
                status()["a-test-camera"],
                serde_json::json!({"on": "processor", "because": "no graphics card"})
            );
            assert_eq!(
                sentence(&processor),
                "video is decoded on the processor (no graphics card)"
            );
            drop(new);
            assert!(status().get("a-test-camera").is_none());
        }
    }
}

/// Elsewhere there is no decoder.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn decoder(_camera: &str, _aspect: Option<f32>) -> Result<Box<dyn Decoder>, VisionError> {
    Err(VisionError::Unsupported(
        "no analysis decoder on this platform".to_owned(),
    ))
}

/// Elsewhere there is no decoder.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn unreadable_reads() -> Option<UnreadableReads> {
    None
}
