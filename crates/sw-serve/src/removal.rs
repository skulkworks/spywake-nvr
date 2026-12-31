//! Camera removal: the footage figures that the count and the removal's
//! progress read from each footage location, and the hook that orders a removal with the notification sender. Nothing
//! here deletes: the pruner and the analysis sweep do.
use crate::RemovalGuard;
use std::sync::Arc;
use sw_api::{FootageCount, Id, LocationCount, RemovalFootage, RemovalLocation, Uint};
use sw_control::Result;
use sw_store::{ArchiveReader, StatusReader, StreamFigures};

/// An open footage location as the recorder publishes it.
#[derive(Clone)]
pub struct OpenLocation {
    /// The storage location.
    pub id: Id,
    /// Its archive's reader.
    pub reader: ArchiveReader,
    /// Its status, for whether it is mounted and whether its index is being checked; `None` for a read-only reader
    /// opened while the server is stopped, which nothing is checking.
    pub status: Option<StatusReader>,
}

/// Why a location's figures are a lower bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// The location is not open or not mounted: nothing was counted on it.
    Away,
    /// Its index is being rebuilt or checked: what it holds so far.
    Checking,
}

/// A removed (or to be removed) camera's footage on one configured location.
#[derive(Debug, Clone)]
pub struct LocationFigures {
    /// The storage location.
    pub id: Id,
    /// Its display name.
    pub name: String,
    /// What its index holds of the camera.
    pub figures: StreamFigures,
    /// Damaged files of the camera kept in its quarantine folder.
    pub quarantined: u64,
    /// Why the figures are a lower bound, if they are.
    pub bound: Option<Bound>,
}

/// Reads the footage of archive name `archive` on every configured footage location (`configured`, by ID with its
/// name), from the open ones (`open`): indexed reads and a read-only quarantine listing, no file walk.
pub fn measure(
    configured: &[(Id, String)],
    open: &[OpenLocation],
    archive: &str,
) -> Vec<LocationFigures> {
    crate::test_hooks! {
        // Test builds only: a count that takes longer than its bound, while this file exists.
        if let Some(hold) = std::env::var_os("SW_TEST_MEASURE_STALL") {
            while std::path::Path::new(&hold).exists() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    configured
        .iter()
        .map(|(id, name)| {
            let mut out = LocationFigures {
                id: id.clone(),
                name: name.clone(),
                figures: StreamFigures::default(),
                quarantined: 0,
                bound: Some(Bound::Away),
            };
            let Some(location) = open.iter().find(|l| l.id == *id) else {
                return out;
            };
            let status = match location
                .status
                .as_ref()
                .map(StatusReader::status)
                .transpose()
            {
                Ok(status) => status,
                Err(error) => {
                    eprintln!(
                        "storage location {}: its status could not be read: {error}",
                        id.as_str()
                    );
                    return out;
                }
            };
            // Away only when a look answered and saw the drive not mounted; with no answer standing (no look has
            // answered yet, or the drive does not answer) the location is being checked.
            if status.as_ref().is_some_and(|s| s.answered && !s.online) {
                return out;
            }
            match location.reader.stream_figures(archive) {
                Ok(figures) => out.figures = figures,
                Err(error) => {
                    eprintln!(
                        "storage location {}: a camera's footage could not be counted: {error}",
                        id.as_str()
                    );
                    return out;
                }
            }
            // The quarantine count comes from the drive's prober, never from the drive here; a reader opened
            // while the server is stopped has no prober and lists the folder itself.
            let quarantined = match &status {
                Some(s) => s
                    .quarantined
                    .as_ref()
                    .map(|counts| counts.get(archive).copied().unwrap_or(0)),
                None => Some(location.reader.quarantined(archive).unwrap_or_else(|error| {
                    eprintln!(
                        "storage location {}: its quarantine folder could not be listed: {error}",
                        id.as_str()
                    );
                    0
                })),
            };
            out.quarantined = quarantined.unwrap_or(0);
            if status.as_ref().is_some_and(|s| !s.online) || quarantined.is_none() {
                out.bound = Some(Bound::Checking);
                return out;
            }
            out.bound = status
                .is_some_and(|s| s.recovery_pending > 0 || s.recovery_walk || s.remount_check)
                .then_some(Bound::Checking);
            out
        })
        .collect()
}

/// How long a removal's count or its POST waits for [`measure`] before answering without it.
pub(crate) const MEASURE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// [`measure`] on a blocking thread, waited for at most [`MEASURE_WAIT`]. Past it, the answer is what is known
/// without measuring: every open location is being checked, with the quarantine counts its prober last found, and
/// every other is away, so the figures are a lower bound (`at_least`), never a request that hangs.
pub(crate) async fn measure_within(
    configured: Vec<(Id, String)>,
    open: Vec<OpenLocation>,
    archive: String,
) -> Vec<LocationFigures> {
    let unmeasured = |configured: &[(Id, String)], open: &[OpenLocation], archive: &str| {
        configured
            .iter()
            .map(|(id, name)| {
                let location = open.iter().find(|l| l.id == *id);
                LocationFigures {
                    id: id.clone(),
                    name: name.clone(),
                    figures: StreamFigures::default(),
                    // The prober's last quarantine counts, which need no drive.
                    quarantined: location
                        .and_then(|l| l.status.as_ref()?.cached_quarantined())
                        .and_then(|counts| counts.get(archive).copied())
                        .unwrap_or(0),
                    bound: Some(if location.is_some() {
                        Bound::Checking
                    } else {
                        Bound::Away
                    }),
                }
            })
            .collect::<Vec<_>>()
    };
    let fallback = unmeasured(&configured, &open, &archive);
    let measuring = tokio::task::spawn_blocking(move || measure(&configured, &open, &archive));
    match tokio::time::timeout(MEASURE_WAIT, measuring).await {
        Ok(Ok(figures)) => figures,
        Ok(Err(_)) | Err(_) => fallback,
    }
}

/// DELETE /storage/{id} of a footage location: refused with 409 `removal_in_progress`, naming the
/// camera, while the location still holds footage of a camera whose removal is not complete, so no pruning of that
/// removal runs on it after its deletion is answered. Read in the deletion's own transaction: a removing camera's
/// footage only shrinks, and a removal committed later finds the location gone. A location that is not open or not
/// mounted runs no pruner, so it can be deleted, which is how a removal waiting for a drive that never comes back
/// ends; one whose status or index cannot be read, or that is being checked, is refused as well while a
/// removal is pending. Its deletion is answered only once the recorder has shut its archive down.
pub(crate) fn refuse_while_removing(
    a: &sw_control::Authorized<'_>,
    recorder: &crate::Recorder,
    location: &Id,
) -> Result<()> {
    match removal_hold(a, recorder, location)? {
        sw_control::Dropping::Free => Ok(()),
        sw_control::Dropping::Holds(error) => Err(error),
        sw_control::Dropping::Unsettled => Err(checking(a)?),
    }
}

/// The refusal for a location that is being checked while a removal is pending.
fn checking(a: &sw_control::Authorized<'_>) -> Result<sw_control::Error> {
    let first = a
        .pending_removals()?
        .into_iter()
        .next()
        .ok_or(sw_control::Error::Unavailable)?;
    let name = a.removal_name(&first.camera)?;
    Ok(sw_control::Error::Detail {
        code: "removal_in_progress",
        message: format!(
            "This location is being checked, and {name} is being removed: try again shortly. It can be deleted \
             once the check has finished and none of that footage is left on it."
        ),
        field: None,
    })
}

/// [`refuse_while_removing`]'s look, which only reads: whether the location may go, holds footage of a camera being
/// removed (the refusal), or can't be settled yet because it is being checked. The import preview makes the same look
/// for each footage location a file drops.
pub(crate) fn removal_hold(
    a: &sw_control::Authorized<'_>,
    recorder: &crate::Recorder,
    location: &Id,
) -> Result<sw_control::Dropping> {
    use sw_control::Dropping;
    let open = recorder.locations()?;
    let open = open.iter().find(|l| l.id == *location);
    // An archive still retiring (a move off a drive that does not answer) is not open, yet not shut down either: it
    // is unresolved, as an unanswered look is.
    let retiring = open.is_none() && recorder.retiring()?.contains(location);
    if open.is_none() && !retiring {
        return Ok(Dropping::Free);
    }
    let removals = a.pending_removals()?;
    if removals.is_empty() {
        return Ok(Dropping::Free);
    }
    // Only a drive that is truly not mounted may go; one whose status or index cannot be read, or that is being
    // checked (recovery pending, its recovery walk or remount check), may still hold footage of the removal that it
    // has not indexed yet.
    let checking = || Ok(Dropping::Unsettled);
    let Some(open) = open else {
        return checking();
    };
    match open.status.as_ref().map(StatusReader::status).transpose() {
        // Not mounted only when a look answered and saw it so; a look still pending, or one the drive has not
        // answered, is being checked.
        Ok(Some(status)) if !status.answered => return checking(),
        Ok(Some(status)) if !status.online => return Ok(Dropping::Free),
        Ok(Some(status))
            if status.recovery_pending > 0 || status.recovery_walk || status.remount_check =>
        {
            return checking();
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!(
                "storage location {}: its status could not be read: {error}",
                location.as_str()
            );
            return checking();
        }
    }
    for removal in &removals {
        let here = match open.reader.stream_figures(&removal.stream_name) {
            Ok(figures) => figures,
            Err(error) => {
                eprintln!(
                    "storage location {}: a camera's footage could not be counted: {error}",
                    location.as_str()
                );
                return checking();
            }
        };
        if here.segments > 0 || here.bytes > 0 {
            let name = a.removal_name(&removal.camera)?;
            return Ok(Dropping::Holds(sw_control::Error::Detail {
                code: "removal_in_progress",
                message: format!(
                    "This location still holds footage of {name}, which is being removed. It can be deleted once \
                     that footage is gone from it."
                ),
                field: None,
            }));
        }
    }
    Ok(Dropping::Free)
}

fn uint(n: u64) -> Result<Uint> {
    Ok(n.try_into()?)
}

fn reason(bound: Option<Bound>) -> Option<String> {
    bound.map(|b| match b {
        Bound::Away => "away".to_owned(),
        Bound::Checking => "checking".to_owned(),
    })
}

/// The count's footage: each location's figures and their totals. The recorded time of the totals is the
/// union of the locations' (main on one location and sub on another for the same hour count it once);
/// bytes, segments and quarantined files add up per location.
pub fn footage_count(locations: &[LocationFigures]) -> Result<FootageCount> {
    let mut list = vec![];
    for l in locations {
        list.push(LocationCount {
            location_id: l.id.clone(),
            name: l.name.clone(),
            recorded_us: uint(l.figures.recorded_us)?,
            bytes: uint(l.figures.bytes)?,
            first_us: l.figures.first_us.map(TryInto::try_into).transpose()?,
            last_us: l.figures.last_us.map(TryInto::try_into).transpose()?,
            quarantined: uint(l.quarantined)?,
            at_least: l.bound.is_some(),
            reason: reason(l.bound),
        });
    }
    let sum =
        |f: fn(&LocationFigures) -> u64| locations.iter().fold(0u64, |n, l| n.saturating_add(f(l)));
    let (recorded, _) = sw_store::join_ranges(
        locations
            .iter()
            .flat_map(|l| l.figures.intervals.iter().copied())
            .collect(),
    );
    Ok(FootageCount {
        recorded_us: uint(recorded)?,
        bytes: uint(sum(|l| l.figures.bytes))?,
        first_us: locations
            .iter()
            .filter_map(|l| l.figures.first_us)
            .min()
            .map(TryInto::try_into)
            .transpose()?,
        last_us: locations
            .iter()
            .filter_map(|l| l.figures.last_us)
            .max()
            .map(TryInto::try_into)
            .transpose()?,
        quarantined: uint(sum(|l| l.quarantined))?,
        at_least: locations.iter().any(|l| l.bound.is_some()),
        locations: list,
    })
}

/// The `removal` entry's footage: what is left on each location and its state, `deleting`,
/// `away`, `checking` or `done`.
pub fn footage_left(locations: &[LocationFigures]) -> Result<RemovalFootage> {
    let mut list = vec![];
    for l in locations {
        let state = match l.bound {
            Some(Bound::Away) => "away",
            Some(Bound::Checking) => "checking",
            None if l.figures.segments > 0 => "deleting",
            None => "done",
        };
        list.push(RemovalLocation {
            location_id: l.id.clone(),
            name: l.name.clone(),
            segments_left: uint(l.figures.segments)?,
            bytes_left: uint(l.figures.bytes)?,
            state: state.to_owned(),
        });
    }
    let sum =
        |f: fn(&LocationFigures) -> u64| locations.iter().fold(0u64, |n, l| n.saturating_add(f(l)));
    Ok(RemovalFootage {
        segments_left: uint(sum(|l| l.figures.segments))?,
        bytes_left: uint(sum(|l| l.figures.bytes))?,
        at_least: locations.iter().any(|l| l.bound.is_some()),
        quarantined: uint(sum(|l| l.quarantined))?,
        locations: list,
    })
}

/// The whole count from the footage figures, the analysis store's figures (`None` when it could not be
/// read) and the rules the removal changes.
pub fn count(
    footage: &[LocationFigures],
    analysis: Option<&sw_analysis_store::CameraFigures>,
    rules: sw_api::RuleChanges,
) -> Result<sw_api::RemovalCount> {
    let events = match analysis {
        Some(f) => sw_api::EventCount {
            count: Some(uint(f.incidents)?),
            first_us: f.first_us.map(TryInto::try_into).transpose()?,
            last_us: f.last_us.map(TryInto::try_into).transpose()?,
            at_least: false,
        },
        None => sw_api::EventCount {
            count: None,
            first_us: None,
            last_us: None,
            at_least: true,
        },
    };
    Ok(sw_api::RemovalCount {
        footage: footage_count(footage)?,
        events,
        pictures: sw_api::PictureCount {
            bytes: analysis.map(|f| uint(f.picture_bytes)).transpose()?,
        },
        rules,
    })
}

/// Orders a camera's removal with the notification sender. Awaited before the removal is committed, it
/// counts the removal on every channel's request gate and takes each gate, so no request is between its last checks
/// and its start; the [`RemovalGuard`] it gives is held through the commit and then let go, without dropping a request
/// already in flight.
pub type CameraRemoval = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = RemovalGuard> + Send>>
        + Send
        + Sync,
>;

/// What the count needs from the analysis store: its figures for the camera, `None` when the store could not be read.
pub(crate) fn analysis_figures(
    s: &crate::Shared,
    camera: &Id,
) -> Option<sw_analysis_store::CameraFigures> {
    let routes = s
        .analysis
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()?;
    match (routes.reader)().and_then(|r| r.camera_figures(camera.as_str())) {
        Ok(mut figures) => {
            if let Some(timed) = routes.timed_reader.as_ref()
                && let Ok(bytes) = timed().and_then(|r| r.camera_picture_bytes(camera.as_str()))
            {
                figures.picture_bytes = figures.picture_bytes.saturating_add(bytes);
            }
            Some(figures)
        }
        Err(error) => {
            eprintln!("a camera's events could not be counted: {error}");
            None
        }
    }
}
