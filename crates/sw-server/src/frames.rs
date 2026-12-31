//! What makes each camera's recent frame (`GET /v0/cameras/{id}/frame`, `sw_serve::frames`): the key picture
//! decoded with the analysis decoder and encoded with the stills' encoder, so a frame looks like a still of the same
//! camera.
//!
//! **Size.** The stream's own width, at most 640, with the height from the camera's display aspect (16:9 unless set):
//! 640×360 from the 640×480 and 704×480 sub streams of the cameras this was built for, 320×180 from a 320×240 one,
//! and 640×360 from a large main stream when a camera has no sub. 640 is the width analysis and the stills work at
//! (the decoder makes 640-wide pictures), wider than every thumbnail Settings shows except the zone editor's, so a
//! large stream costs no more to send than a sub stream; a smaller stream is never enlarged. The proportions are
//! those zones and masks are drawn over, as with the stills.
//! Quality 70, the event snapshots' (`sw-analysis`'s outputs).
//!
//! **Codecs.** What the analysis decoder takes: H.264, and HEVC whose parameters rule out reordered pictures. An HEVC
//! stream that allows reordering is refused by the decoder, so its camera has no frame (409 `no_frame`).
//!
//! **Main-stream renditions** (`sw_serve::renditions`): a snapshot's picture decoded from the main stream at full
//! size, from its group's key to the picture itself (`sw_vision::decode_group`, decode order, so reordered and open
//! groups decode too), and encoded at [`rendition_width`] with the same encoder and quality. On a Mac the thread runs at
//! the utility service class while it does, below recording's and analysis's default, so a rendition gives way to them;
//! the background class was not chosen because macOS holds it to the efficiency cores and throttles its disk reads,
//! which would put a 4K group past the time limit on a busy server. On Linux it runs at a nice value of 10.
//!
//! Test builds only: each frame made adds a line to `<data>/test-frame-decodes` (the key picture's sequence and the
//! display aspect, or `none`), so the API tests count decodes; with `SW_TEST_NO_FRAMES` set the server installs no
//! maker, as on a platform without a decoder; and with `SW_TEST_FRAME_HOLD` set each decode first creates
//! `<data>/test-frame-held` and waits (at most 30 s) until the test creates `<data>/test-frame-release`, so a test can
//! change things while a request waits for its frame.

use std::path::PathBuf;
use std::sync::Arc;
use sw_serve::{FrameImage, FrameMaker};

/// The frames' encoding quality: the event snapshots'.
const QUALITY: u8 = 70;

/// The renditions' encoding quality (full-size timed stills and snapshot renditions, 1920 wide): 60, chosen by
/// comparing real frames (about 10% smaller than 70).
const RENDITION_QUALITY: u8 = 60;

/// A frame's width: the stream's own (`coded`), made even as the encoder wants (an odd width rounds down), never
/// wider than the decoded picture (`decoded`, 640 from the analysis decoder) and at least 2. The height then follows
/// the display aspect, in the encoder.
fn frame_width(coded: u16, decoded: u16) -> u16 {
    (coded & !1).clamp(2, decoded.max(2))
}

/// A main-stream rendition's width: [`sw_serve::RENDITION_WIDTH`] at most, never wider than the decoded picture, nor
/// so wide that its height at the snapshot's `aspect` would be taller than it (so nothing is enlarged), and even.
fn rendition_width(decoded_width: u16, decoded_height: u16, aspect: f32) -> u16 {
    let by_height = (f64::from(decoded_height) * f64::from(aspect)).floor();
    // Saturates: a width past u16 is clamped by the other two bounds anyway.
    let by_height = by_height.clamp(0.0, f64::from(u16::MAX)) as u16;
    sw_serve::RENDITION_WIDTH.min(decoded_width).min(by_height) & !1
}

/// Encodes a decoded main-stream picture into a rendition WebP, unless `deadline` has already passed.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn encode_rendition(
    picture: &sw_vision::Picture,
    aspect: f32,
    deadline: std::time::Instant,
) -> Result<FrameImage, String> {
    if std::time::Instant::now() >= deadline {
        return Err("the rendition ran past its time limit".to_owned());
    }
    use sw_vision::StillEncoder;
    let width = rendition_width(picture.width(), picture.height(), aspect);
    let still = sw_vision::WebpEncoder::new()
        .encode(picture, width, RENDITION_QUALITY)
        .map_err(|e| e.to_string())?;
    Ok(FrameImage {
        width: still.width,
        height: still.height,
        media_type: still.media_type,
        bytes: still.bytes,
    })
}

/// The frame of a decoded key picture (`picture`, at the camera's display aspect) of a stream `coded` pixels wide:
/// [`frame_width`] wide, the height from the picture's display aspect.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn encoded(picture: &sw_vision::Picture, coded: u16) -> Result<FrameImage, String> {
    use sw_vision::StillEncoder;
    let width = frame_width(coded, picture.width());
    let still = sw_vision::WebpEncoder::new()
        .encode(picture, width, QUALITY)
        .map_err(|e| e.to_string())?;
    Ok(FrameImage {
        width: still.width,
        height: still.height,
        media_type: still.media_type,
        bytes: still.bytes,
    })
}

/// The frame maker for this platform; `None` where there is no decoder (and in a test build asked to have none).
pub fn maker(data: PathBuf) -> Option<Arc<dyn FrameMaker>> {
    if sw_serve::TEST_HOOKS && std::env::var_os("SW_TEST_NO_FRAMES").is_some() {
        return None;
    }
    platform(data)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn platform(data: PathBuf) -> Option<Arc<dyn FrameMaker>> {
    Some(Arc::new(Maker { data }))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform(_data: PathBuf) -> Option<Arc<dyn FrameMaker>> {
    None
}

/// Decodes with the platform's decoder and encodes WebP, a fresh decoder for each key picture: one decode per camera per key
/// picture at most, and none while nobody asks, so nothing is kept between frames.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct Maker {
    data: PathBuf,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl FrameMaker for Maker {
    fn make(
        &self,
        key: &sw_media::AccessUnit,
        display_aspect: Option<&str>,
    ) -> Result<FrameImage, String> {
        use sw_vision::Decoder;
        let aspect = display_aspect
            .and_then(crate::analysis_config::parse_aspect)
            .map(|a| crate::analysis_config::aspect_value(Some(a)));
        counted(&self.data, key.sequence, display_aspect);
        held(&self.data);
        #[cfg(target_os = "macos")]
        let decoder = sw_vision::VtDecoder::new(aspect);
        #[cfg(target_os = "linux")]
        let decoder = sw_vision::LinuxDecoder::new(aspect).map(|d| d.for_one_picture());
        let mut decoder = decoder.map_err(|e| e.to_string())?;
        let picture = decoder
            .decode(key)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the decoder gave no picture".to_owned())?;
        encoded(&picture, key.parameters.width)
    }

    fn rendition(
        &self,
        units: &[sw_media::AccessUnit],
        target: usize,
        aspect: f32,
        deadline: std::time::Instant,
    ) -> Result<FrameImage, String> {
        giving_way(|| {
            held(&self.data);
            held_rendition(&self.data);
            if std::time::Instant::now() >= deadline {
                return Err("the rendition ran past its time limit".to_owned());
            }
            let picture = sw_vision::decode_group(units, target, aspect, Some(deadline))
                .map_err(|e| e.to_string())?;
            encode_rendition(&picture, aspect, deadline)
        })
    }
}

/// Runs `work` below the priority of recording and analysis.
#[cfg(target_os = "macos")]
pub(crate) fn giving_way<T>(work: impl FnOnce() -> T) -> T {
    let _priority = Utility::enter();
    work()
}

/// Runs `work` below the priority of recording and analysis. On Linux a thread may give up priority but not take it
/// back, so the work has a thread of its own. When none can be made it runs where it is.
#[cfg(target_os = "linux")]
pub(crate) fn giving_way<T: Send>(work: impl Fn() -> T + Sync) -> T {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().spawn_scoped(scope, || {
            // SAFETY: plain numbers; 0 means the calling thread, and nothing else changes. Refused, the work runs at
            // the priority it had, as it does when the server already runs lower.
            unsafe {
                if libc::getpriority(libc::PRIO_PROCESS, 0) < 10 {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                }
            }
            work()
        });
        match thread {
            Ok(thread) => thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Err(_) => work(),
        }
    })
}

/// Runs `work` as it is: nothing is known of priorities on this kind of machine.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn giving_way<T>(work: impl FnOnce() -> T) -> T {
    work()
}

/// The calling thread at the utility service class until dropped, then back at the class it had.
#[cfg(target_os = "macos")]
struct Utility(Option<(libc::qos_class_t, libc::c_int)>);

#[cfg(target_os = "macos")]
impl Utility {
    fn enter() -> Utility {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut relative = 0;
        // SAFETY: both pointers are to locals that outlive the call, and `pthread_self` is the calling thread.
        let had = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
        } == 0;
        // SAFETY: changes only the calling thread's own service class.
        let set =
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) }
                == 0;
        Utility((had && set).then_some((class, relative)))
    }
}

#[cfg(target_os = "macos")]
impl Drop for Utility {
    fn drop(&mut self) {
        if let Some((class, relative)) = self.0 {
            // A thread that had no class set is put back at the default, the class the blocking pool's threads have.
            let class = match class {
                libc::qos_class_t::QOS_CLASS_UNSPECIFIED => libc::qos_class_t::QOS_CLASS_DEFAULT,
                other => other,
            };
            // SAFETY: changes only the calling thread's own service class.
            unsafe { libc::pthread_set_qos_class_self_np(class, relative) };
        }
    }
}

/// Test builds only: one line in `<data>/test-frame-decodes` for each frame made.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn counted(data: &std::path::Path, sequence: u64, aspect: Option<&str>) {
    if !sw_serve::TEST_HOOKS {
        return;
    }
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data.join("test-frame-decodes"))
    {
        let _ = writeln!(file, "{sequence} {}", aspect.unwrap_or("none"));
    }
}

/// Test builds with `SW_TEST_FRAME_HOLD` only: says the decode started (`<data>/test-frame-held`) and waits until the
/// test lets it go (`<data>/test-frame-release`), looking every 20 ms, for 30 s at most.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn held(data: &std::path::Path) {
    if !sw_serve::TEST_HOOKS || std::env::var_os("SW_TEST_FRAME_HOLD").is_none() {
        return;
    }
    let (started, release) = (
        data.join("test-frame-held"),
        data.join("test-frame-release"),
    );
    let _ = std::fs::write(&started, b"");
    for _ in 0..1_500 {
        if std::fs::remove_file(&release).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(&started);
}

/// Test builds with `SW_TEST_RENDITION_HOLD` only: holds only `Maker::rendition` (timed stills and snapshot
/// renditions), leaving `Maker::make` (preview frames) free so tests can confirm they are never blocked while a
/// low-priority decode is in flight.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn held_rendition(data: &std::path::Path) {
    if !sw_serve::TEST_HOOKS || std::env::var_os("SW_TEST_RENDITION_HOLD").is_none() {
        return;
    }
    let (started, release) = (
        data.join("test-rendition-held"),
        data.join("test-rendition-release"),
    );
    let _ = std::fs::write(&started, b"");
    for _ in 0..1_500 {
        if std::fs::remove_file(&release).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(&started);
}

#[cfg(test)]
mod tests {
    use super::{encode_rendition, encoded, frame_width, rendition_width};

    #[cfg(target_os = "linux")]
    #[test]
    fn work_that_gives_way_leaves_its_caller_at_its_own_priority() {
        // SAFETY: reads the calling thread's own nice value.
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let before = nice();
        assert_eq!(super::giving_way(nice), before.max(10));
        assert_eq!(nice(), before);
        // One that is lower already stays there.
        let low = std::thread::spawn(move || {
            // SAFETY: lowers this thread's own priority.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 15) };
            super::giving_way(nice)
        });
        assert_eq!(low.join().unwrap(), 15);
    }

    #[test]
    fn a_rendition_is_at_most_1920_wide_and_never_enlarged() {
        let wide = 16.0 / 9.0;
        // A 4K or 1080p main stream: 1920.
        assert_eq!(rendition_width(3840, 2160, wide), 1920);
        assert_eq!(rendition_width(1920, 1080, wide), 1920);
        // A smaller one keeps its own width.
        assert_eq!(rendition_width(1280, 720, wide), 1280);
        assert_eq!(rendition_width(1281, 720, wide), 1280);
        // Displayed wider than it is coded (a 4:3 stream shown at 16:9): the height bounds the width.
        assert_eq!(rendition_width(1440, 1080, wide), 1440);
        assert_eq!(rendition_width(960, 720, 2.0), 960);
        assert_eq!(rendition_width(2560, 720, wide), 1280);
        // Displayed narrower: the width bounds it, and the height follows.
        assert_eq!(rendition_width(2560, 1440, 4.0 / 3.0), 1920);
        assert_eq!(rendition_width(704, 480, 16.0 / 9.0), 704);
    }

    #[test]
    fn a_rendition_at_its_width_is_never_taller_than_the_decoded_picture() {
        use sw_vision::StillEncoder;
        for (w, h, aspect) in [
            (3840u16, 2160u16, 16.0f32 / 9.0),
            (2560, 720, 16.0 / 9.0),
            (1280, 960, 16.0 / 9.0),
            (704, 480, 16.0 / 9.0),
            (2560, 1440, 4.0 / 3.0),
        ] {
            let pixels = usize::from(w) * usize::from(h);
            let picture = sw_vision::Picture::from_nv12(
                0,
                0,
                w,
                h,
                aspect,
                vec![128; pixels],
                vec![128; pixels / 2],
            )
            .unwrap();
            let width = rendition_width(w, h, aspect);
            let still = sw_vision::WebpEncoder::new()
                .encode(&picture, width, 70)
                .unwrap();
            assert!(still.width <= w && still.height <= h, "{w}x{h} at {aspect}");
        }
    }

    /// If the native decode returned after the deadline, WebP encoding does not start.
    #[test]
    fn encode_rendition_skips_encoding_when_deadline_has_passed() {
        let picture = decoded(16.0 / 9.0);
        let passed = std::time::Instant::now() - std::time::Duration::from_millis(1);
        assert!(encode_rendition(&picture, 16.0 / 9.0, passed).is_err());
    }

    #[test]
    fn a_frame_keeps_the_stream_width_made_even_and_at_most_the_decoded_width() {
        assert_eq!(frame_width(320, 640), 320);
        // An odd width rounds down; the height then follows the display aspect in the encoder.
        assert_eq!(frame_width(321, 640), 320);
        assert_eq!(frame_width(639, 640), 638);
        // A wide main stream is never wider than the decoded picture, and a tiny one is at least 2.
        assert_eq!(frame_width(1920, 640), 640);
        assert_eq!(frame_width(1, 640), 2);
    }

    /// A stream's coded width, and the frame's width and height.
    type Size = (u16, (u16, u16));

    /// A decoded picture as the analysis decoder makes it: 640 wide, its height from `aspect`, grey.
    fn decoded(aspect: f32) -> sw_vision::Picture {
        let height = ((640.0 / aspect / 2.0).round() as u16) * 2;
        let pixels = 640 * usize::from(height);
        sw_vision::Picture::from_nv12(
            0,
            0,
            640,
            height,
            aspect,
            vec![128; pixels],
            vec![128; pixels / 2],
        )
        .unwrap()
    }

    #[test]
    fn a_frame_takes_its_height_from_the_display_aspect_at_the_width_it_keeps() {
        // The same stream widths as above, at 16:9 (the default) and 4:3: the height is the width over the aspect,
        // rounded to the nearest even number.
        let cases: [(f32, [Size; 5]); 2] = [
            (
                16.0 / 9.0,
                [
                    (320, (320, 180)),
                    (321, (320, 180)),
                    (639, (638, 358)),
                    (1920, (640, 360)),
                    (1, (2, 2)),
                ],
            ),
            (
                4.0 / 3.0,
                [
                    (320, (320, 240)),
                    (321, (320, 240)),
                    (639, (638, 478)),
                    (1920, (640, 480)),
                    (1, (2, 2)),
                ],
            ),
        ];
        for (aspect, sizes) in cases {
            let picture = decoded(aspect);
            for (coded, size) in sizes {
                let frame = encoded(&picture, coded).unwrap();
                assert_eq!(
                    (frame.width, frame.height),
                    size,
                    "{coded} wide at {aspect}"
                );
                assert_eq!(frame.media_type, "image/webp");
            }
        }
    }
}
