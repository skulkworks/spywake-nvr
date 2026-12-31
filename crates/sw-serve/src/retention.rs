//! The retention estimate: what a change to the cameras' retention would make the clean-up
//! delete, from each footage location's index and the analysis store as they are now. POST /retention-previews and
//! the import preview both answer it from here.
//!
//! The clean-up's own choice runs on a copy of each stream's rows ([`sw_store::ArchiveReader::retention_estimate`]),
//! once with the stream's limits on that location as they are and once with the change's. An event goes when the
//! camera's earliest footage, over both streams and every footage location, rises past it: the analysis retention's
//! floor. The count is by the retention pass's own condition
//! ([`sw_analysis_store::StoreReader::incidents_before_floor`]), from the floor the footage left now gives, over the
//! locations configured now, to the one the change leaves, over the locations the change leaves: footage on a location
//! it drops is no longer the server's. A location the change adds or moves holds footage not known until the server
//! opens it, so then the events are unknown.
use crate::removal::OpenLocation;
use sw_analysis_store::StoreReader;
use sw_api::{
    Id, Profile, RetentionCamera, RetentionEstimate, RetentionGap, RetentionLocation,
    RetentionStream,
};
use sw_control::{Result, RetentionScope, ScopedCamera, StreamLimits};
use sw_media::{StreamKey, StreamKind};
use sw_store::{Limits, Proposal, StatusReader};

/// How old the server's last status sample may be for the estimate to go by it.
pub(crate) const SAMPLE_MAX_AGE_US: i64 = 5_000_000;

/// Why a location's footage can't be counted now, `None` when it can, from the server's last status sample
/// (`sample`, its locations; `None` when there is none recent enough), as GET /status reports the location: never from
/// the archive itself, whose status read takes the lock the server records with. Not open, or not mounted, is away;
/// its footage partial (its index being recovered or checked), not in the sample yet, or no recent sample, is being
/// checked.
fn gap(open: bool, id: &Id, sample: Option<&[sw_api::Space]>) -> Option<RetentionGap> {
    if !open {
        return Some(RetentionGap::Away);
    }
    match sample.and_then(|sample| sample.iter().find(|s| s.id == *id)) {
        None => Some(RetentionGap::Checking),
        Some(s) if !s.mounted => Some(RetentionGap::Away),
        Some(s) => s.footage_partial.then_some(RetentionGap::Checking),
    }
}

/// The locations of the server's last status sample, if it was taken in the last [`SAMPLE_MAX_AGE_US`].
pub(crate) fn recent_sample(
    status: Option<sw_api::Status>,
    now_us: i64,
) -> Option<Vec<sw_api::Space>> {
    status
        .filter(|s| now_us.saturating_sub(i64::from(s.at_us)) <= SAMPLE_MAX_AGE_US)
        .map(|s| s.storage)
}

fn limits((age_us, bytes): StreamLimits) -> Limits {
    Limits { age_us, bytes }
}

fn profile(kind: StreamKind) -> Profile {
    match kind {
        StreamKind::Main => Profile::Main,
        StreamKind::Sub => Profile::Sub,
    }
}

/// One stream's footage going, summed over the locations.
#[derive(Default)]
struct Going {
    recorded_us: u64,
    bytes: u64,
    first_us: Option<i64>,
    last_us: Option<i64>,
}

/// The time now as the clean-up's age cutoff reads it: whole seconds, in microseconds.
pub(crate) fn clean_up_now() -> Result<i64> {
    Ok(sw_control::now_us()? / 1_000_000 * 1_000_000)
}

/// Estimates what `scope` makes the clean-up delete, on every configured footage location (`configured`, by ID with
/// its name) from the open ones (`open`), each judged by the server's last status sample (`sample`, from
/// [`recent_sample`]), with the time now `now_us` (from [`clean_up_now`]), and counts the events with `analysis` when
/// it opens. Reads indexes: run it on a blocking thread.
pub(crate) fn estimate(
    scope: &RetentionScope,
    configured: &[(Id, String)],
    open: &[OpenLocation],
    sample: Option<&[sw_api::Space]>,
    analysis: Option<&dyn Fn() -> std::result::Result<StoreReader, sw_analysis_store::StoreError>>,
    now_us: i64,
) -> Result<RetentionEstimate> {
    let mut incomplete = vec![];
    let mut readable = vec![];
    for (id, name) in configured {
        let location = open.iter().find(|l| l.id == *id);
        match (gap(location.is_some(), id, sample), location) {
            (None, Some(location)) => readable.push(location),
            (gap, _) => incomplete.push(RetentionLocation {
                location_id: id.clone(),
                name: name.clone(),
                reason: gap.unwrap_or(RetentionGap::Away),
            }),
        }
    }
    let reader = match analysis {
        Some(open) if incomplete.is_empty() => match open() {
            Ok(reader) => Some(reader),
            Err(error) => {
                eprintln!("the retention estimate could not read the events: {error}");
                None
            }
        },
        _ => None,
    };
    // Each camera's footage going and its floors now and after, gathered location by location.
    let mut gathered: Vec<([Going; 2], Option<i64>, Option<i64>)> =
        scope.cameras.iter().map(|_| Default::default()).collect();
    for location in &readable {
        // A location the change drops or moves: the clean-up there doesn't change, and its footage is no part of the
        // floor after.
        let kept = scope.proposed.contains(&location.id) && !scope.unsettled.contains(&location.id);
        let watch = location.status.as_ref().map(StatusReader::check_watch);
        let checks = || match &watch {
            Some(w) => w.hold(|asked| (asked, w.settled())),
            // A reader opened while the server is stopped: nothing checks its footage.
            None => (0, true),
        };
        let read = |i: usize| {
            let camera: &ScopedCamera = &scope.cameras[i];
            let proposals = [StreamKind::Main, StreamKind::Sub]
                .into_iter()
                .map(|kind| {
                    let set = camera
                        .limits
                        .iter()
                        .find(|l| l.location == location.id && l.kind == kind);
                    Ok(Proposal {
                        stream: StreamKey::new(&camera.archive, kind).map_err(|_| {
                            Unread::Failed("an archive name is not a stream".into())
                        })?,
                        current: limits(set.map_or((0, 0), |l| l.current)),
                        proposed: limits(
                            set.map_or((0, 0), |l| if kept { l.proposed } else { l.current }),
                        ),
                    })
                })
                .collect::<std::result::Result<Vec<_>, Unread>>()?;
            location
                .reader
                .retention_estimate(&proposals, now_us)
                .map_err(|error| Unread::Failed(error.to_string()))
        };
        let found = match read_location(checks, scope.cameras.len(), read) {
            Ok(found) => found,
            Err(unread) => {
                // Counted as a location being checked, as the removal count does with an index it can't read: none
                // of its footage is counted, and no camera's events are.
                match unread {
                    Unread::Failed(error) => eprintln!(
                        "storage location {}: the retention estimate could not read its index: {error}",
                        location.id.as_str()
                    ),
                    Unread::Checking => eprintln!(
                        "storage location {}: a footage check was due or started while the retention estimate read it",
                        location.id.as_str()
                    ),
                }
                let name = configured
                    .iter()
                    .find(|(id, _)| *id == location.id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_default();
                incomplete.push(RetentionLocation {
                    location_id: location.id.clone(),
                    name,
                    reason: RetentionGap::Checking,
                });
                continue;
            }
        };
        for ((going, floor_now, floor_after), estimates) in gathered.iter_mut().zip(found) {
            for (i, e) in estimates.iter().enumerate() {
                let g = &mut going[i];
                g.recorded_us = g.recorded_us.saturating_add(e.recorded_us);
                g.bytes = g.bytes.saturating_add(e.bytes);
                g.first_us = min(g.first_us, e.first_us);
                g.last_us = g.last_us.max(e.last_us);
                *floor_now = min(*floor_now, e.earliest_current);
                if kept {
                    *floor_after = min(*floor_after, e.earliest_proposed);
                }
            }
        }
    }
    let mut cameras = vec![];
    for (camera, (going, floor_now, floor_after)) in scope.cameras.iter().zip(gathered) {
        let settled = scope.unsettled.is_empty();
        let events = match (&reader, settled && incomplete.is_empty()) {
            (Some(reader), true) => match (floor_now, floor_after) {
                // No footage now: nothing the change deletes moves the floor.
                (None, _) => Some(0),
                // All of it would go: the floor then comes from the analysis retention's own age, not the footage.
                (Some(_), None) => None,
                (Some(now), Some(after)) => {
                    match reader.incidents_before_floor(camera.camera.as_str(), now, after) {
                        Ok(n) => Some(n),
                        Err(error) => {
                            eprintln!(
                                "the retention estimate could not count a camera's events: {error}"
                            );
                            None
                        }
                    }
                }
            },
            _ => None,
        };
        let streams = camera
            .changed
            .iter()
            .map(|kind| {
                let g = &going[usize::from(matches!(kind, StreamKind::Sub))];
                Ok(RetentionStream {
                    stream: profile(*kind),
                    recorded_us: g.recorded_us.try_into()?,
                    bytes: g.bytes.try_into()?,
                    first_us: g.first_us.map(TryInto::try_into).transpose()?,
                    last_us: g.last_us.map(TryInto::try_into).transpose()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        cameras.push(RetentionCamera {
            camera_id: camera.camera.clone(),
            streams,
            events: events.map(TryInto::try_into).transpose()?,
        });
    }
    // A location left out makes the estimate incomplete for every camera, counted before or after it.
    if !incomplete.is_empty() {
        for c in &mut cameras {
            c.events = None;
        }
    }
    Ok(RetentionEstimate {
        at_us: now_us.try_into()?,
        incomplete,
        cameras,
    })
}

fn min(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Why a location's figures were not kept.
#[derive(Debug, PartialEq, Eq)]
enum Unread {
    /// A footage check was queued or running before the first read, or started or was asked for by the last one: it
    /// can bring older footage into the index, so what was read doesn't stand.
    Checking,
    /// A read failed.
    Failed(String),
}

/// Reads one location for each of `count` cameras with `read`, keeping every figure or none. `checks` gives the
/// location's footage checks asked for so far, and whether every one of them has finished (none queued or running):
/// they must be settled before the first read, and settled at the same count after the last one.
fn read_location<T>(
    checks: impl Fn() -> (u64, bool),
    count: usize,
    mut read: impl FnMut(usize) -> std::result::Result<T, Unread>,
) -> std::result::Result<Vec<T>, Unread> {
    let (before, settled) = checks();
    if !settled {
        return Err(Unread::Checking);
    }
    let found = (0..count)
        .map(&mut read)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if checks() != (before, true) {
        return Err(Unread::Checking);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A check already queued when the location's reads begin, which finishes between two cameras'
    /// reads, leaves the count unchanged and settled by the end; the location is still left out.
    #[test]
    fn a_check_queued_before_the_reads_leaves_the_location_out() {
        // One check asked for and not yet finished.
        let (asked, done) = (Cell::new(1u64), Cell::new(0u64));
        let checks = || (asked.get(), asked.get() == done.get());
        let read = |i: usize| {
            if i == 0 {
                done.set(1);
            }
            Ok(i)
        };
        assert_eq!(read_location(checks, 2, read), Err(Unread::Checking));
    }

    /// Settled before and after, at the same count: every figure is kept. A check asked for during the reads, or a
    /// read that fails, keeps none.
    #[test]
    fn a_location_counts_only_when_its_checks_stand_and_every_read_succeeds() {
        let (asked, done) = (Cell::new(3u64), Cell::new(3u64));
        let checks = || (asked.get(), asked.get() == done.get());
        assert_eq!(read_location(checks, 2, Ok), Ok(vec![0, 1]));
        let started = |i: usize| {
            if i == 1 {
                asked.set(4);
                done.set(4);
            }
            Ok(i)
        };
        assert_eq!(read_location(checks, 2, started), Err(Unread::Checking));
        let failing = |i: usize| match i {
            0 => Ok(i),
            _ => Err(Unread::Failed("unreadable".into())),
        };
        assert_eq!(
            read_location(|| (5, true), 2, failing),
            Err(Unread::Failed("unreadable".into()))
        );
    }
}
