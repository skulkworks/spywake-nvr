//! `GET /v0/cameras/{id}/sound/coverage` and `POST /v0/cameras/{id}/sound/delete` (capability `media.sound.recorded`): where a
//! camera has recorded sound, and deleting all of it. The video is never touched here.
use super::*;
use sw_api::{SoundCoverage, SoundCoverageQuery, SoundRange};

/// A break shorter than this is no break.
const JOIN_US: i64 = 2_000_000;
/// Most stretches in one answer.
const MOST: usize = 1_000;

/// The stretches of every storage location as one list, in order.
fn joined(mut all: Vec<(i64, i64)>) -> Result<SoundCoverage> {
    all.sort_unstable();
    let mut ranges: Vec<(i64, i64)> = vec![];
    for (start, end) in all {
        match ranges.last_mut() {
            Some(last) if start - last.1 < JOIN_US => last.1 = last.1.max(end),
            _ => ranges.push((start, end)),
        }
    }
    let truncated = ranges.len() > MOST;
    ranges.truncate(MOST);
    let time = |us: i64| us.try_into().map_err(|_| Error::Unavailable);
    let ranges = ranges
        .into_iter()
        .map(|(start, end)| {
            Ok(SoundRange {
                start_us: time(start)?,
                end_us: time(end)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(SoundCoverage { ranges, truncated })
}

/// Where a camera has recorded sound. Somebody who may not know of the camera hears that it isn't there, whatever else is
/// wrong with the request.
pub(super) async fn coverage(
    s: Arc<Shared>,
    proof: Proof,
    raw: &str,
    query: &str,
) -> Result<Response> {
    let id = Id::try_from(raw.to_owned()).ok();
    let asked = serde_urlencoded::from_str::<SoundCoverageQuery>(query).ok();
    let (Some(id), Some(q)) = (id.clone(), asked) else {
        s.read(move |c| {
            proof.read_only(c, |a| match &id {
                Some(id) => a.camera_access(id, false, true),
                None => Ok(()),
            })
        })
        .await?;
        return Err(Error::Rule("malformed"));
    };
    let (start, end) = (i64::from(q.start_us), i64::from(q.end_us));
    let name = s
        .read(move |c| proof.read_only(c, |a| a.sound_coverage(&id, start, end)))
        .await?;
    let kind = match q.stream {
        sw_api::Profile::Main => sw_media::StreamKind::Main,
        sw_api::Profile::Sub => sw_media::StreamKind::Sub,
    };
    let key = sw_media::StreamKey::new(&name, kind).map_err(|_| Error::Unavailable)?;
    let readers = s.recorder.archives()?;
    let found = s
        .footage
        .run(crate::media::archive::ARCHIVE_WAIT, move || {
            let mut all = vec![];
            let mut failed = 0;
            for reader in &readers {
                match reader.sound_coverage(&key, start, end, JOIN_US) {
                    Ok(ranges) => all.extend(ranges),
                    // The other locations still answer.
                    Err(error) => {
                        eprintln!("sound coverage skips a storage location: {error}");
                        failed += 1;
                    }
                }
            }
            if failed > 0 && failed == readers.len() {
                return Err(Error::Unavailable);
            }
            joined(all)
        })
        .await?;
    Ok(Json(found).into_response())
}

/// Delete all sound recorded at a camera until now. Accepted once it is written down: the recorder deletes it after that, also
/// after a restart and on a location that is away at the moment.
pub(super) async fn delete(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let id = path_id(&s, &proof, raw).await?;
    let checking = proof.clone();
    s.read(move |c| checking.read_only(c, |a| a.admin()))
        .await?;
    if !input.body.is_empty() {
        return Err(Error::Rule("malformed"));
    }
    let key = input.key()?;
    let (checking, camera) = (proof.clone(), id.clone());
    let name = s
        .read(move |c| checking.read_only(c, |a| a.recorded_as(&camera)))
        .await?;
    let readers = s.recorder.archives()?;
    // The index says it, so a drive that is away holds nothing up.
    let recorded_to = s
        .footage
        .run(crate::media::archive::ARCHIVE_WAIT, move || {
            let mut latest = None;
            for kind in [sw_media::StreamKind::Main, sw_media::StreamKind::Sub] {
                let key = sw_media::StreamKey::new(&name, kind).map_err(|_| Error::Unavailable)?;
                for reader in &readers {
                    let to = reader.recorded_to(&key).map_err(|_| Error::Unavailable)?;
                    latest = latest.max(to);
                }
            }
            Ok(latest)
        })
        .await?;
    s.database(move |c| {
        proof.authorize(c, |a| {
            a.delete_recorded_sound(&id, recorded_to, &input.receipt(&key)?)
        })
    })
    .await?;
    s.recorder.changed();
    Ok(StatusCode::ACCEPTED.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretches_of_several_locations_are_one_list_of_at_most_a_thousand() {
        const S: i64 = 1_000_000;
        let found = joined(vec![(10 * S, 12 * S), (0, 5 * S), (6 * S, 8 * S)]).unwrap();
        let ranges: Vec<(i64, i64)> = found
            .ranges
            .iter()
            .map(|r| (r.start_us.into(), r.end_us.into()))
            .collect();
        // A second between two is no break, two seconds are.
        assert_eq!(ranges, [(0, 8 * S), (10 * S, 12 * S)]);
        assert!(!found.truncated);
        let many = joined((0..1_001).map(|n| (n * 10 * S, n * 10 * S + S)).collect()).unwrap();
        assert_eq!((many.ranges.len(), many.truncated), (1_000, true));
    }
}
