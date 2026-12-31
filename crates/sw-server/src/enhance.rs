//! What enlarges a part of a picture (`/v0/cameras/{id}/enhanced`, `sw_serve::enhance`): the picture decoded from its group's key
//! at its full size, as a snapshot's rendition is, or read from the file a client sent, and the part enlarged by the package of
//! Enhance's model (`sw_vision::enhance`). Only a Mac runs that model so far; elsewhere there is no maker and no capability.
//!
//! **The model's file** is a package like the detector's, in `<data>/models/<name>/<version>/`, and comes from the same host by
//! the same rules ([`crate::model_pull`]): downloaded the first time somebody presses Enhance, never before. One put there by
//! hand is found at the next press. A download that fails is told once, and the press after that tries again.
//!
//! **In memory** it is only while it is used, and for [`IDLE`] after that.
//!
//! **Live detection comes first**: it runs on the same Neural Engine. The thread runs at the utility service class, below
//! recording and analysis ([`crate::frames::giving_way`]), gives the model small pieces, and before each it waits for a moment
//! in which no live picture is looked at, as a video check does ([`crate::background`]), but no longer than [`MOST_WAIT`]:
//! somebody is looking at the screen. It never runs beside a check or the search, which use the same engine.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// How long the model stays in memory after it was last used.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const IDLE: Duration = Duration::from_secs(180);
/// The longest the model's download may take; what came by then is kept for the next try.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MOST_FETCH: Duration = Duration::from_secs(600);
/// The longest a picture's second pass may take, for what the first one lost ([`sw_vision::enhance`]). At the pace
/// measured so far that is some 25 pieces on an M4: all of a part up to about 1000 pixels wide, however full of detail, and in
/// a larger one the small things, as a number plate.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MOST_DETAIL: Duration = Duration::from_secs(3);
/// What is left of the request's own time when the second pass ends, to make the file and send it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const TO_FINISH: Duration = Duration::from_secs(2);
/// The longest one piece waits for live detection.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MOST_WAIT: Duration = Duration::from_millis(100);

#[cfg(target_os = "macos")]
pub use mac::maker;

/// The maker for this computer; `None` where the model can't run.
#[cfg(not(target_os = "macos"))]
pub fn maker(
    _data: &std::path::Path,
    _room: Arc<crate::background::Room>,
    _neural_engine: bool,
) -> Option<Arc<dyn sw_serve::EnhanceMaker>> {
    None
}

/// What is set once `time` has passed, and what ends the wait for that when it is dropped.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn limit(time: Duration) -> (Arc<AtomicBool>, Sender<()>) {
    let over = Arc::new(AtomicBool::new(false));
    let (done, waits) = std::sync::mpsc::channel();
    let stop = over.clone();
    // Without the thread there is no limit.
    let _ = std::thread::Builder::new()
        .name("model pull limit".into())
        .spawn(move || {
            if waits.recv_timeout(time) == Err(RecvTimeoutError::Timeout) {
                stop.store(true, Ordering::Relaxed);
            }
        });
    (over, done)
}

/// Something kept in memory for a while after it was used.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Kept<T> {
    here: Arc<Mutex<Option<(T, Instant)>>>,
    idle: Duration,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl<T: Send + 'static> Kept<T> {
    fn new(idle: Duration) -> Kept<T> {
        Kept {
            here: Arc::default(),
            idle,
        }
    }

    /// Uses it, loaded first when it isn't there. One at a time.
    fn with<R, E>(
        &self,
        load: impl FnOnce() -> Result<T, E>,
        run: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut here = lock(&self.here);
        if here.is_none() {
            *here = Some((load()?, Instant::now()));
            let (kept, idle) = (Arc::downgrade(&self.here), self.idle);
            // Without the thread it stays, which costs memory only.
            let _ = std::thread::Builder::new()
                .name("enhance idle".into())
                .spawn(move || let_go(&kept, idle));
        }
        let Some((kept, used)) = here.as_mut() else {
            unreachable!("it was loaded above")
        };
        let done = run(kept);
        *used = Instant::now();
        done
    }
}

/// Waits until it hasn't been used for `idle`, and takes it out of memory.
fn let_go<T>(kept: &Weak<Mutex<Option<(T, Instant)>>>, idle: Duration) {
    while let Some(here) = kept.upgrade() {
        let mut here = lock(&here);
        let Some((_, used)) = here.as_ref() else {
            return;
        };
        let left = idle.saturating_sub(used.elapsed());
        if left.is_zero() {
            *here = None;
            return;
        }
        drop(here);
        std::thread::sleep(left);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use crate::analysis::models::{entries, versions};
    use crate::background::{Room, Turn, Who};
    use crate::model_pull::{Pulling, pull};
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use sw_serve::{Enhanced, NotEnhanced, Until};
    use sw_vision::enhance::{ENHANCE, Enlarged, Part, enhance_manifest, load_enhance_package};
    use sw_vision::{EnhanceModel, Photo, VisionError};

    /// The maker for the server with data directory `data`; `None` when there is neither a package of the model nor one to
    /// download for this Mac.
    pub fn maker(
        data: &Path,
        room: Arc<Room>,
        neural_engine: bool,
    ) -> Option<Arc<dyn sw_serve::EnhanceMaker>> {
        // A catalogue that can't be read is said by the detector's own pull.
        let pulling = Pulling::configured().ok();
        let offered = pulling.as_ref().and_then(|p| {
            let platform = p.machine.platform.as_deref()?;
            Some(p.catalogue.enhance_for(platform)?.name.clone())
        });
        if offered.is_none() && installed(data).is_empty() {
            return None;
        }
        Some(Arc::new(Maker {
            data: data.to_owned(),
            room,
            neural_engine,
            pulling: pulling.zip(offered),
            package: Mutex::default(),
            fetch: Arc::default(),
            model: Kept::new(IDLE),
        }))
    }

    /// The installed packages of the model, the newest first. Their files are not looked at.
    fn installed(data: &Path) -> Vec<PathBuf> {
        let names = entries(&data.join("models"));
        let mut found: Vec<(String, PathBuf)> = names
            .iter()
            .flat_map(|name| entries(name))
            .filter(|dir| sw_vision::package_kind(dir) == ENHANCE)
            .filter_map(|dir| Some((enhance_manifest(&dir).ok()?.version, dir)))
            .collect();
        found.sort_by(|a, b| versions(&b.0, &a.0));
        found.into_iter().map(|(_, dir)| dir).collect()
    }

    #[derive(Clone, Copy, Default, PartialEq)]
    enum Fetch {
        #[default]
        Idle,
        Running,
        Failed,
    }

    struct Maker {
        data: PathBuf,
        room: Arc<Room>,
        neural_engine: bool,
        /// Where packages come from, and the model's name there.
        pulling: Option<(Pulling, String)>,
        /// The package in use, its files checked.
        package: Mutex<Option<PathBuf>>,
        fetch: Arc<Mutex<Fetch>>,
        model: Kept<EnhanceModel>,
    }

    impl Maker {
        /// The package, checked the first time it is seen.
        fn package(&self) -> Option<PathBuf> {
            let mut package = lock(&self.package);
            if package.as_ref().is_none_or(|dir| !dir.is_dir()) {
                *package = installed(&self.data).into_iter().find(|dir| {
                    load_enhance_package(dir)
                        .inspect_err(|e| {
                            eprintln!("model package {} is not used: {e}", dir.display());
                        })
                        .is_ok()
                });
            }
            package.clone()
        }

        /// Starts the download on a thread of its own.
        fn start(&self, (pulling, name): (Pulling, String)) -> bool {
            let (data, fetch) = (self.data.clone(), self.fetch.clone());
            eprintln!("the model for Enhance, {name}, is not installed; downloading it");
            std::thread::Builder::new()
                .name("model pull".into())
                .spawn(move || {
                    let (stop, done) = limit(MOST_FETCH);
                    let pulled = std::panic::catch_unwind(|| {
                        pull::pull_with(
                            &data,
                            &pulling.catalogue,
                            &pulling.source,
                            &pulling.machine,
                            &name,
                            None,
                            &stop,
                            &mut |_| {},
                        )
                    });
                    drop(done);
                    let failed = match pulled {
                        Ok(Ok(_)) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(_) => Some("the pull failed unexpectedly".to_owned()),
                    };
                    match &failed {
                        None => eprintln!("the model for Enhance was downloaded and installed"),
                        Some(why) => eprintln!("the model for Enhance could not be fetched: {why}"),
                    }
                    *lock(&fetch) = failed.map_or(Fetch::Idle, |_| Fetch::Failed);
                })
                .is_ok()
        }

        /// Enlarges with the model, which is loaded first when it isn't in memory, and makes a file of the result.
        fn make(
            &self,
            part: [f64; 4],
            wide: Option<u32>,
            until: &Until,
            enlarge: impl FnOnce(
                &mut EnhanceModel,
                &dyn Fn() -> bool,
                &dyn Fn(Duration) -> bool,
            ) -> Result<Enlarged, VisionError>,
        ) -> Result<Enhanced, NotEnhanced> {
            let failed = |e: VisionError| NotEnhanced::Failed(e.to_string());
            let dir = self
                .package()
                .ok_or_else(|| NotEnhanced::Failed("the model's package is gone".to_owned()))?;
            // The turn of the piece at hand.
            let turn: RefCell<Option<Turn>> = RefCell::default();
            let wait = |is_over: &dyn Fn() -> bool| {
                turn.replace(None);
                let asked = Instant::now();
                while !is_over() {
                    let mine = self.room.turn(Who::Enhance).ok().or_else(|| {
                        let long = asked.elapsed() >= MOST_WAIT;
                        long.then(|| self.room.insist(Who::Enhance)).flatten()
                    });
                    if mine.is_some() {
                        turn.replace(mine);
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                false
            };
            let next = || wait(&|| until.is_over());
            // The second pass's end, from its first piece on.
            let end = std::cell::OnceCell::new();
            let more = |needs: Duration| {
                let end = end.get_or_init(|| {
                    let left = until.left().saturating_sub(TO_FINISH);
                    Instant::now() + left.min(MOST_DETAIL)
                });
                wait(&|| until.is_over() || Instant::now() + needs >= *end)
            };
            let load = || {
                let started = Instant::now();
                let model =
                    EnhanceModel::load(&dir, self.neural_engine, &next).or_else(|error| {
                        if !self.neural_engine || until.is_over() {
                            return Err(error);
                        }
                        eprintln!("Enhance runs on the graphics cores: {error}");
                        EnhanceModel::load(&dir, false, &next)
                    })?;
                let took = started.elapsed().as_millis();
                eprintln!("the model for Enhance was loaded in {took} ms");
                Ok(model)
            };
            let made = self.model.with(load, |model| enlarge(model, &next, &more));
            turn.replace(None);
            let mut made = made.map_err(failed)?;
            if let Some(wide) = wide {
                made = made.at_most(wide as usize);
            }
            if until.is_over() {
                return Err(NotEnhanced::Failed("nobody waits for it".to_owned()));
            }
            let (wide, high) = made.size();
            // At most 3840 on the long side.
            let side = |v: usize| u16::try_from(v).unwrap_or(u16::MAX);
            Ok(Enhanced {
                part,
                image: sw_serve::FrameImage {
                    width: side(wide),
                    height: side(high),
                    media_type: "image/jpeg",
                    bytes: made.jpeg().map_err(failed)?,
                },
            })
        }
    }

    impl sw_serve::EnhanceMaker for Maker {
        fn model(&self) -> sw_serve::EnhanceModel {
            if self.package().is_some() {
                return sw_serve::EnhanceModel::Ready;
            }
            let mut fetch = lock(&self.fetch);
            match (*fetch, &self.pulling) {
                (Fetch::Running, _) => sw_serve::EnhanceModel::Fetching,
                (Fetch::Idle, Some(pulling)) if self.start(pulling.clone()) => {
                    *fetch = Fetch::Running;
                    sw_serve::EnhanceModel::Fetching
                }
                // A failure is told once; the ask after it starts over.
                _ => {
                    *fetch = Fetch::Idle;
                    sw_serve::EnhanceModel::Failed
                }
            }
        }

        fn fits(&self, width: u16, height: u16, [x, y, w, h]: [f64; 4]) -> bool {
            Part { x, y, w, h }
                .cut(usize::from(width), usize::from(height))
                .is_none_or(|cut| cut.fits())
        }

        fn enhance(
            &self,
            units: &[sw_media::AccessUnit],
            target: usize,
            [x, y, w, h]: [f64; 4],
            wide: Option<u32>,
            decoder: sw_serve::Decoder,
            until: &Until,
        ) -> Result<Enhanced, NotEnhanced> {
            crate::frames::giving_way(|| {
                let aspect = units.first().map_or(16.0 / 9.0, |unit| {
                    f32::from(unit.parameters.width) / f32::from(unit.parameters.height.max(1))
                });
                let stop = || until.is_over();
                let picture = sw_vision::decode_group_until(units, target, aspect, &stop)
                    .map_err(|e| NotEnhanced::Failed(e.to_string()))?;
                // Snapshots and stills need no longer wait: the rest is the model's work.
                drop(decoder);
                let (width, height) = (usize::from(picture.width()), usize::from(picture.height()));
                let cut = Part { x, y, w, h }
                    .cut(width, height)
                    .ok_or_else(|| NotEnhanced::Failed("no part of the picture".to_owned()))?;
                if !cut.fits() {
                    return Err(NotEnhanced::TooLarge);
                }
                let part = cut.part(width, height);
                self.make(
                    [part.x, part.y, part.w, part.h],
                    wide,
                    until,
                    |model, next, more| model.enhance(&picture, &cut, next, more),
                )
            })
        }

        fn enhance_sent(
            &self,
            sent: &[u8],
            part: [f64; 4],
            wide: Option<u32>,
            until: &Until,
        ) -> Result<Enhanced, NotEnhanced> {
            crate::frames::giving_way(|| {
                let photo = Photo::from_jpeg(sent).ok_or(NotEnhanced::Unreadable)?;
                let (width, height) = photo.size();
                // The whole picture's size, by which the model is given it larger or smaller.
                let whole = |side: usize, share: f64| (side as f64 / share).round() as usize;
                let (width, height) = (whole(width, part[2]), whole(height, part[3]));
                self.make(part, wide, until, |model, next, more| {
                    model.enhance_photo(&photo, width, height, next, more)
                })
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::analysis::live::SharedRuntime;
        use sw_serve::{EnhanceMaker as _, EnhanceModel as Model};

        /// The states of the first press: nothing to download from, then a package put there by hand, found without a restart.
        #[test]
        fn a_package_put_there_by_hand_is_found_at_the_next_press() {
            let data = tempfile::tempdir().unwrap();
            let room = Room::new(SharedRuntime::default());
            let made = Maker {
                data: data.path().to_owned(),
                room,
                neural_engine: false,
                pulling: None,
                package: Mutex::default(),
                fetch: Arc::default(),
                model: Kept::new(IDLE),
            };
            assert_eq!(made.model(), Model::Failed);
            let dir = data.path().join("models/m/1");
            std::fs::create_dir_all(dir.join("model.mlmodelc")).unwrap();
            std::fs::write(dir.join("model.mlmodelc/model.mil"), "m").unwrap();
            let files = [("model.mlmodelc/model.mil".to_owned(), b"m".to_vec())];
            let manifest = serde_json::json!({
                "kind": ENHANCE, "name": "m", "version": "1", "family": "real-esrgan", "input": 208, "compute": ["ane"],
                "licence": "BSD-3-Clause", "source": "", "checkpoint_url": "", "checkpoint_sha256": "",
                "converter": {}, "built": "", "package_sha256": sw_vision::package_sha256(&files),
            });
            std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
            assert_eq!(made.model(), Model::Ready);
            // It isn't taken for a detector.
            assert!(crate::analysis::models::scan(data.path()).is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_is_stopped_after_its_time_and_not_once_it_is_done() {
        let time = Duration::from_millis(60);
        let ((slow, _waits), (quick, done)) = (limit(time), limit(time));
        drop(done);
        std::thread::sleep(time * 4);
        assert!(slow.load(Ordering::Relaxed));
        assert!(!quick.load(Ordering::Relaxed));
    }

    #[test]
    fn it_is_let_go_a_while_after_its_last_use_and_loaded_again() {
        let kept: Kept<u32> = Kept::new(Duration::from_millis(150));
        let loads = std::cell::Cell::new(0);
        let used = || {
            let load = || {
                loads.set(loads.get() + 1);
                Ok::<u32, ()>(loads.get())
            };
            kept.with(load, |n| Ok(*n))
        };
        assert_eq!((used(), used()), (Ok(1), Ok(1)));
        std::thread::sleep(Duration::from_millis(90));
        // Used again meanwhile: it stays.
        assert_eq!(used(), Ok(1));
        std::thread::sleep(Duration::from_millis(90));
        assert!(lock(&kept.here).is_some());
        std::thread::sleep(Duration::from_millis(200));
        assert!(lock(&kept.here).is_none());
        assert_eq!(used(), Ok(2));
    }
}
