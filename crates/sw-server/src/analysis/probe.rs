//! The image directory's probes: threads of their own look at the directory every
//! [`IMAGE_LOOK`], one look at a time each, and keep their last answers, which the server's status, the diagnostics and
//! the picture reads take from the cache. A drive that does not answer holds only these threads: the service loop, the
//! start, the API and the shutdown never wait for it. They run from the start, whether or not any camera is analysed.
//! Each is a [`sw_store::drive::Probe`], as the footage drives' are: a look that has gone
//! [`sw_store::drive::NOT_ANSWERING_AFTER`] without an answer shows what it looks at as not answering.
//!
//! The directory's health (its marker) has a probe of its own, and the optional figures (the pictures' bytes, counted
//! from the store's rows, and the directory's space and drive identity) another: figures that
//! are slow to read leave themselves stale or unknown, and never hold the health that the picture reads go by. The
//! figures' look checks the marker itself through the directory it opens, and reads the space and identity through
//! that same descriptor.
use super::store::{ImageWait, ImageWaits, note_image_wait};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use sw_analysis_store::{ImageDirectory, StoreReader, TimedReader, TimedStillsSummary};
use sw_store::drive::{Identity, Look, Probe};

/// How often the probes look at the image directory.
const IMAGE_LOOK: Duration = Duration::from_secs(10);

/// The image directory's health as the probe last found it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImagesHealth {
    /// Not looked at yet since the start (or the look has not answered yet).
    #[default]
    Pending,
    /// It holds the store's marker.
    Verified,
    /// Its volume is not mounted, or it is mounted but not verified as the store's.
    Away,
    /// The look in progress has gone unanswered too long: the drive does not answer.
    NotAnswering,
}

impl ImagesHealth {
    /// `pending`, `verified`, `away` or `not_answering`, for the diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            ImagesHealth::Pending => "pending",
            ImagesHealth::Verified => "verified",
            ImagesHealth::Away => "away",
            ImagesHealth::NotAnswering => "not_answering",
        }
    }

    /// Not there for the stills, for the storage component: away, or not answering.
    pub fn away(self) -> bool {
        matches!(self, ImagesHealth::Away | ImagesHealth::NotAnswering)
    }
}

/// The probes' last answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probed {
    /// The directory's health.
    pub health: ImagesHealth,
    /// Free bytes on its filesystem, measured on the directory itself while it is verified: `None` while the figures'
    /// look has not answered (or has gone unanswered too long).
    pub free: Option<u64>,
    /// Total bytes of its filesystem, likewise.
    pub total: Option<u64>,
    /// The identity of its filesystem, likewise.
    pub drive: Option<Identity>,
    /// Bytes of the stills and event pictures the store keeps, from its rows, whether or not the directory is there:
    /// `None` until the figures' look has answered, or while it has gone unanswered too long.
    pub bytes: Option<u64>,
    /// Per-camera stored timed-still figures (count, bytes, newest_us) from the store's rows.
    pub timed_stills: BTreeMap<String, TimedStillsSummary>,
}

/// The optional figures' last answer. A look that fails gives one with nothing in it, so a failure never brings an
/// expired answer back.
#[derive(Clone, Debug, Default)]
struct Figures {
    /// Free and total bytes and the drive's identity, read through the directory checked for its marker; `None` when
    /// it does not hold it.
    space: Option<(u64, u64, Option<Identity>)>,
    bytes: Option<u64>,
    timed_stills: BTreeMap<String, TimedStillsSummary>,
    /// How many times the health had found the directory gone when the look began ([`Losses`]): its space and
    /// identity stand only while that has not changed.
    losses: u64,
}

/// How many times the health has lost the directory: found it gone (away, or not answering) after it was verified.
/// Shared by the health's look, the figures' look and the readers: space and identity measured before the latest loss
/// are never shown, so a filesystem put in the directory's place is never grouped under the one before it.
/// A directory not verified yet since the start (empty or missing at the first start, before the first
/// picture writes the marker) has not been lost, and a loss is counted once however many readers see it, so neither
/// holds back the figures measured once the directory is verified.
#[derive(Clone, Debug, Default)]
struct Losses(Arc<Mutex<LossCount>>);

#[derive(Debug, Default)]
struct LossCount {
    /// The health has found the directory verified since the last loss (or the start).
    verified: bool,
    losses: u64,
}

impl Losses {
    /// Counts a loss when `health` finds the directory gone after it was verified.
    fn saw(&self, health: ImagesHealth) {
        let mut count = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match health {
            ImagesHealth::Verified => count.verified = true,
            ImagesHealth::Away | ImagesHealth::NotAnswering if count.verified => {
                count.verified = false;
                count.losses += 1;
            }
            _ => {}
        }
    }

    fn now(&self) -> u64 {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).losses
    }
}

/// The two probes, shared with their readers. The figures' probe is optional: `None` when its thread could not be
/// started, and then the figures are null while the health is probed as ever.
#[derive(Clone)]
pub struct Probes {
    health: Probe<ImagesHealth>,
    figures: Option<Probe<Figures>>,
    losses: Losses,
}

/// The probes' last answers, shared with their readers: empty (every reader finds them pending) until they start.
pub type ProbeCache = Arc<OnceLock<Probes>>;

/// The probes' threads: stopped when this is dropped (never waited for: a look that does not answer ends with the
/// process).
pub struct ImagesProbe {
    probes: Probes,
}

impl ImagesProbe {
    /// Starts the probes of the store at `db` with its pictures in `root`, their first looks at once, their answers
    /// kept in `cache` (which the picture reads' gate shares). `waits` takes why the directory waits, as the pack
    /// check's does, and a change is logged.
    pub fn spawn(
        db: PathBuf,
        root: PathBuf,
        waits: ImageWaits,
        cache: ProbeCache,
    ) -> std::io::Result<ImagesProbe> {
        let every = IMAGE_LOOK.min(super::upkeep::repair_retry());
        let (health_db, health_root) = (db.clone(), root.clone());
        let losses = Losses::default();
        let (health_losses, figures_losses) = (losses.clone(), losses.clone());
        let mut reader: Option<StoreReader> = None;
        let health = Probe::spawn("images-probe", every, move || {
            let health = look(&health_db, &health_root, &mut reader, &waits)?;
            health_losses.saw(health);
            Some(health)
        })?;
        let mut reader: Option<StoreReader> = None;
        let mut timed_reader: Option<TimedReader> = None;
        let timed_db = db.with_file_name("timed-stills.sqlite");
        let started = if sw_serve::thread_refused("images-figures") {
            Err(std::io::Error::other("injected refusal"))
        } else {
            Probe::spawn("images-figures", every, move || {
                let losses = figures_losses.now();
                Some(
                    figures(&db, &timed_db, &root, &mut reader, &mut timed_reader).map_or(
                        Figures {
                            losses,
                            ..Figures::default()
                        },
                        |f| Figures { losses, ..f },
                    ),
                )
            })
        };
        // Optional: a thread that cannot be started leaves the figures null and nothing else.
        let figures = match started {
            Ok(figures) => Some(figures),
            Err(error) => {
                eprintln!(
                    "the image directory's figures are not read (its bytes, space and drive stay unknown; its health is still checked): {error}"
                );
                None
            }
        };
        let probes = Probes {
            health,
            figures,
            losses,
        };
        let _ = cache.set(probes.clone());
        Ok(ImagesProbe { probes })
    }

    /// The last answers.
    pub fn last(&self) -> Probed {
        probed(&self.probes)
    }
}

impl Drop for ImagesProbe {
    fn drop(&mut self) {
        self.probes.health.stop();
        if let Some(figures) = &self.probes.figures {
            figures.stop();
        }
    }
}

/// The directory's health at the last answer in `cache`, which the picture reads go by.
pub fn health(cache: &ProbeCache) -> ImagesHealth {
    cache
        .get()
        .map_or_else(ImagesHealth::default, |p| health_of(p.health.last()))
}

fn health_of(look: Look<ImagesHealth>) -> ImagesHealth {
    match look {
        Look::Pending => ImagesHealth::Pending,
        Look::Answered(health) => health,
        Look::NotAnswering => ImagesHealth::NotAnswering,
    }
}

/// The health, with the figures' last answer.
fn probed(probes: &Probes) -> Probed {
    let health = health_of(probes.health.last());
    // A health look that has gone unanswered too long is a loss too: the readers are the ones that see it.
    probes.losses.saw(health);
    let figures = probes.figures.as_ref().and_then(|f| f.last().answer());
    combine(health, figures, probes.losses.now())
}

/// The health with the figures' answer (`None` while their look is pending or has gone unanswered too long): no space
/// or identity while the directory is not verified, or when they were measured before the health's latest loss of the
/// directory (`losses`); the pictures' bytes, counted from the store's rows, stand either way.
fn combine(health: ImagesHealth, figures: Option<Figures>, losses: u64) -> Probed {
    let figures = figures.unwrap_or_default();
    let space = figures
        .space
        .filter(|_| health == ImagesHealth::Verified && figures.losses == losses);
    Probed {
        health,
        free: space.map(|s| s.0),
        total: space.map(|s| s.1),
        drive: space.and_then(|s| s.2),
        bytes: figures.bytes,
        timed_stills: figures.timed_stills,
    }
}

/// One look at the directory's health: its state through a reader of the store (opened again after a failure), and a
/// change in why it waits recorded and logged; the answer is the probe's to keep. A store that cannot be read leaves
/// the last answer.
fn look(
    db: &Path,
    root: &Path,
    reader: &mut Option<StoreReader>,
    waits: &ImageWaits,
) -> Option<ImagesHealth> {
    sw_serve::test_hooks! { super::store::stall_hook(); }
    if reader.is_none() {
        *reader = StoreReader::open(db, root).ok();
    }
    let Some(state) = reader.as_ref().and_then(|r| r.image_directory_state().ok()) else {
        *reader = None;
        return None;
    };
    let wait = state.explain(root).map(|message| ImageWait {
        state: state.code(),
        message,
    });
    if note_image_wait(waits, wait.clone()) {
        match wait {
            Some(w) => eprintln!(
                "analysis pictures are not stored: {}; tracks, incidents and notifications carry on",
                w.message
            ),
            None => eprintln!("analysis pictures are stored again: the image directory is back"),
        }
    }
    Some(if state == ImageDirectory::Verified {
        ImagesHealth::Verified
    } else {
        ImagesHealth::Away
    })
}

/// One look at the optional figures through a reader of the store of its own (opened again after a failure): the
/// pictures' bytes from its rows, and, through the directory opened and found holding the store's marker, the space
/// and identity of its filesystem. `None` when the store cannot be read: the probe then publishes empty figures.
fn figures(
    db: &Path,
    timed_db: &Path,
    root: &Path,
    reader: &mut Option<StoreReader>,
    timed_reader: &mut Option<TimedReader>,
) -> Option<Figures> {
    sw_serve::test_hooks! {
        super::store::figures_stall_hook();
        if super::store::figures_fail_hook() {
            *reader = None;
            *timed_reader = None;
            return None;
        }
    }
    if reader.is_none() {
        *reader = StoreReader::open(db, root).ok();
    }
    let read = reader.as_ref().and_then(|r| {
        let bytes = r.picture_bytes().ok()?;
        Some((bytes, r.image_volume().ok()?))
    });
    let Some((analysis_bytes, volume)) = read else {
        *reader = None;
        return None;
    };
    if timed_reader.is_none() {
        *timed_reader = TimedReader::open(timed_db, root).ok();
    }
    let (timed_bytes, timed_stills) = match timed_reader
        .as_ref()
        .and_then(|r| Some((r.picture_bytes().ok()?, r.timed_stills_summary().ok()?)))
    {
        Some(pair) => pair,
        None => {
            *timed_reader = None;
            (0, BTreeMap::new())
        }
    };
    let bytes = analysis_bytes.saturating_add(timed_bytes);
    let (marker, id) = volume.marker();
    let space = sw_store::drive::open_marked(root, marker, id)
        .ok()
        .and_then(|dir| {
            let (free, total) = sw_store::drive::space(&dir).ok()?;
            Some((free, total, sw_store::drive::identity(&dir)))
        });
    Some(Figures {
        space,
        bytes: Some(bytes),
        timed_stills,
        ..Figures::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(losses: u64) -> Figures {
        Figures {
            space: Some((10, 30, sw_store::drive::identity_of(Path::new("/")))),
            bytes: Some(5),
            timed_stills: BTreeMap::new(),
            losses,
        }
    }

    /// Once the health has found the directory gone (away, or not answering), space and identity
    /// measured before that are never shown again, even once the directory is verified again; the pictures' bytes,
    /// from the store's rows, still are. A measurement begun after the loss shows them.
    #[test]
    fn a_loss_of_the_directory_drops_the_space_and_identity_measured_before_it() {
        let losses = Losses::default();
        let before = measured(losses.now());
        let shown = combine(ImagesHealth::Verified, Some(before.clone()), losses.now());
        assert_eq!(
            (shown.free, shown.total, shown.bytes),
            (Some(10), Some(30), Some(5))
        );
        assert!(shown.drive.is_some());

        losses.saw(ImagesHealth::Verified);
        assert_eq!(losses.now(), 0, "a verified look is no loss");
        for gone in [ImagesHealth::Away, ImagesHealth::NotAnswering] {
            losses.saw(ImagesHealth::Verified);
            let at = losses.now();
            losses.saw(gone);
            assert_eq!(losses.now(), at + 1, "{gone:?} after verified is a loss");
        }
        let after_loss = combine(ImagesHealth::Verified, Some(before), losses.now());
        assert_eq!(
            (
                after_loss.free,
                after_loss.total,
                after_loss.drive,
                after_loss.bytes
            ),
            (None, None, None, Some(5))
        );

        let remeasured = combine(
            ImagesHealth::Verified,
            Some(measured(losses.now())),
            losses.now(),
        );
        assert_eq!((remeasured.free, remeasured.bytes), (Some(10), Some(5)));
        assert!(remeasured.drive.is_some());
    }

    /// Its re-check: a directory not verified yet since the start (an empty or missing one at the
    /// first start, before the first picture writes the marker) has not been lost, so the figures measured once it is
    /// verified are shown at once; and a loss is counted once however many readers see it, so a reader polling the
    /// status while the directory is away never puts the figures measured after it out of step.
    #[test]
    fn a_directory_not_verified_yet_has_not_been_lost_and_a_loss_counts_once() {
        let losses = Losses::default();
        for before in [
            ImagesHealth::Pending,
            ImagesHealth::Away,
            ImagesHealth::NotAnswering,
            ImagesHealth::Away,
        ] {
            losses.saw(before);
        }
        assert_eq!(losses.now(), 0, "never verified, so never lost");
        let first = measured(losses.now());
        losses.saw(ImagesHealth::Verified);
        let shown = combine(ImagesHealth::Verified, Some(first), losses.now());
        assert_eq!(
            (shown.free, shown.total, shown.bytes),
            (Some(10), Some(30), Some(5))
        );
        assert!(shown.drive.is_some());

        // Gone: the health's look and three readers see it; one loss.
        for _ in 0..4 {
            losses.saw(ImagesHealth::Away);
        }
        losses.saw(ImagesHealth::NotAnswering);
        assert_eq!(losses.now(), 1, "one loss, however often it is seen");
        // A look begun while it is away, answered once it is back, is shown.
        let while_away = measured(losses.now());
        losses.saw(ImagesHealth::Verified);
        let shown = combine(ImagesHealth::Verified, Some(while_away), losses.now());
        assert_eq!(shown.free, Some(10));
        // Lost again after being verified again: a second loss.
        losses.saw(ImagesHealth::NotAnswering);
        losses.saw(ImagesHealth::NotAnswering);
        assert_eq!(losses.now(), 2);
    }

    /// A figures' answer that a failed look gave (empty) shows nothing, and with no answer (the look
    /// pending, or gone unanswered too long) nothing is shown either.
    #[test]
    fn a_failed_or_missing_figures_answer_shows_nothing() {
        let empty = Figures::default();
        let shown = combine(ImagesHealth::Verified, Some(empty), 0);
        assert_eq!((shown.free, shown.drive, shown.bytes), (None, None, None));
        let shown = combine(ImagesHealth::Verified, None, 0);
        assert_eq!((shown.free, shown.drive, shown.bytes), (None, None, None));
    }
}
