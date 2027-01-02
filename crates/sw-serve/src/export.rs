//! Preflight exact MP4 size and acquire each next fragment only when Hyper polls the body.
use crate::{
    Shared,
    http::{Proof, transient},
};
use axum::{body::Body, http::header, response::Response};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sw_api::{ExportGaps, Id, Profile};
use sw_control::{Error, Result};
use sw_media::{StreamKey, StreamKind};
use sw_store::{ExportLimits, ExportStream};
pub(crate) const MAX_BYTES: u64 = 4_294_967_296;
pub(crate) const MAX_DURATION: u64 = 3_600_000_000;
/// Most gaps a gaps=skip export leaves out, which keeps its X-Gaps header under 8 KiB.
pub(crate) const MAX_GAPS: u16 = 128;
/// How long a HEAD that answered 200 keeps its export's slot for the matching GET.
pub(crate) const RESERVATION: Duration = Duration::from_secs(10);
/// At most one export per principal and two in all. A slot is held by a running export, or reserved for a while by
/// a HEAD that answered 200, so the download it announced is not refused by an export that started in between.
#[derive(Default, Clone)]
pub(crate) struct Slots(Arc<Mutex<Held>>);
#[derive(Default)]
struct Held {
    running: BTreeSet<Id>,
    /// Principal → the export's path and query, and when the reservation lapses.
    reserved: BTreeMap<Id, (String, Instant)>,
}
impl Held {
    fn holds(&self, id: &Id) -> bool {
        self.running.contains(id) || self.reserved.contains_key(id)
    }
    fn count(&self) -> usize {
        self.running.len()
            + self
                .reserved
                .keys()
                .filter(|id| !self.running.contains(*id))
                .count()
    }
}
struct Permit {
    slots: Slots,
    id: Id,
    /// Whether dropping the permit frees `running[id]`; false once `reserve` has handed the slot to a reservation,
    /// since by then `running[id]` may be the GET's.
    armed: bool,
}
/// Which request claims a slot: only a GET takes a reservation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Head,
    Get,
}
impl Slots {
    /// Claims the principal's slot for the export at `key` (its path and query). A GET of the same key takes a
    /// reservation over without a new check; any other export by the principal (a HEAD of the same key included,
    /// which leaves the reservation's deadline as it was), or a third in all, is refused while it stands. A lapsed
    /// reservation counts for nothing.
    fn claim(&self, id: Id, key: &str, method: Method, now: Instant) -> Result<Permit> {
        let mut held = self.0.lock().map_err(|_| Error::Unavailable)?;
        held.reserved.retain(|_, (_, until)| *until > now);
        let mine = held.reserved.get(&id).is_some_and(|(k, _)| k == key);
        if mine && method == Method::Get && !held.running.contains(&id) {
            held.reserved.remove(&id);
        } else if held.count() >= 2 || held.holds(&id) {
            return Err(Error::Rule("rate_limited"));
        }
        held.running.insert(id.clone());
        Ok(Permit {
            slots: self.clone(),
            id,
            armed: true,
        })
    }
}
impl Slots {
    /// A GET refused because its camera was disabled or removed since the HEAD that reserved its slot: that
    /// reservation goes now rather than at its deadline, so the principal's next export is not refused for it. A
    /// reservation for another export of the principal stays.
    fn release(&self, id: &Id, key: &str) {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.reserved.get(id).is_some_and(|(k, _)| k == key) {
            held.reserved.remove(id);
        }
    }
}
impl Permit {
    /// Turns the running export into a reservation for `key` until `now` + RESERVATION: a HEAD that answered 200.
    /// The permit is disarmed in the same locked section, so dropping it later never frees a slot the GET has since
    /// taken.
    fn reserve(&mut self, key: String, now: Instant) {
        let mut held = self.slots.0.lock().unwrap_or_else(|e| e.into_inner());
        held.reserved
            .insert(self.id.clone(), (key, now + RESERVATION));
        held.running.remove(&self.id);
        self.armed = false;
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.slots
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .remove(&self.id);
    }
}
pub(crate) type Query = sw_api::ExportQuery;
struct Stream {
    /// The export slot stays with the response: ending the download frees it, even if a read is stuck on a drive.
    /// None for a HEAD, whose slot is reserved for the GET instead.
    _permit: Option<Permit>,
    /// Lent to a footage thread for each read.
    stream: Option<ExportStream>,
    shared: Arc<Shared>,
    proof: Proof,
    id: Id,
    /// Signals a committed change; authorization is rechecked only then or at the credential's deadline.
    changes: tokio::sync::watch::Receiver<u64>,
    /// The camera's lifecycle generation when the export was authorized: it ends at any change into or out of
    /// Disabled since, whatever the camera's state is by the time it looks.
    generation: u64,
    /// Whether the file has sound, so that the right to hear it has to last as long as the download.
    sound: bool,
    deadline: Option<tokio::time::Instant>,
    due: bool,
}
/// Longest wait for one fragment from the archive.
const CHUNK_WAIT: Duration = Duration::from_secs(10);
/// How long a busy database may delay an authorization recheck before the download is ended.
const RECHECK_WAIT: Duration = Duration::from_secs(5);
impl Stream {
    /// Recheck the grant when something changed or the credential reached its deadline. A busy database is retried for a while; a refusal ends the download.
    async fn authorize(&mut self) -> Result<()> {
        let due = std::mem::take(&mut self.due)
            || self.changes.has_changed().unwrap_or(true)
            || self
                .deadline
                .is_some_and(|d| tokio::time::Instant::now() >= d);
        if !due {
            return Ok(());
        }
        self.changes.borrow_and_update();
        let give_up = tokio::time::Instant::now() + RECHECK_WAIT;
        loop {
            let proof = self.proof.clone();
            let camera = self.id.clone();
            let (generation, sound) = (self.generation, self.sound);
            match self
                .shared
                .read(move |c| {
                    proof.recheck(c, |a| {
                        a.camera_access(&camera, false, true)?;
                        a.camera_video_since(&camera, generation)?;
                        if sound && !a.may_hear_recorded(&camera) {
                            return Err(Error::Rule("forbidden"));
                        }
                        Ok(a.expires_us())
                    })
                })
                .await
            {
                Ok(expires) => {
                    self.deadline = crate::events::at_server_time(expires);
                    return Ok(());
                }
                Err(e) if transient(&e) && tokio::time::Instant::now() < give_up => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}
/// `request` is the request's path and query, `head` whether it is a HEAD: one that answers 200 reserves the slot for
/// the GET of the same path and query for RESERVATION.
pub(crate) async fn export(
    shared: Arc<Shared>,
    proof: Proof,
    id: Id,
    q: Query,
    request: String,
    head: bool,
) -> Result<Response> {
    let auth = proof.clone();
    let camera = id.clone();
    // The principal is read even when the camera is refused, so a refused GET can let its HEAD's reservation go.
    let (principal, visiting, checked) = shared
        .read(move |c| {
            auth.read_only(c, |a| {
                let principal = a.session().principal_id.clone();
                let checked = (|| {
                    a.camera_access(&camera, false, true)?;
                    a.camera_video(&camera)?;
                    Ok((
                        a.archive_name(&camera)?,
                        a.lifecycle_generation(&camera)?,
                        a.may_hear_recorded(&camera),
                    ))
                })();
                Ok((principal, a.visiting(), checked))
            })
        })
        .await?;
    let (name, generation, hears) = match checked {
        Ok(found) => found,
        Err(error) => {
            if !head && matches!(error, Error::Rule("camera_disabled" | "not_found")) {
                shared.exports.release(&principal, &request);
            }
            return Err(error);
        }
    };
    let asked = match q.sound {
        None | Some(0) => false,
        Some(1) => true,
        Some(_) => return Err(Error::Rule("invalid_value")),
    };
    // Whoever may not hear it gets the file without, and is told so.
    let sound = asked && hears;
    let (start, end) = (i64::from(q.start_us), i64::from(q.end_us));
    if start >= end {
        return Err(Error::Rule("invalid_value"));
    }
    let most = crate::http::limits(visiting)?;
    let longest = u64::from(most.export_max_duration_us);
    // Skipping gaps, the duration limit counts the exported pictures; the span may be as long as a recorded binding.
    let skip = q.gaps == Some(ExportGaps::Skip);
    let span = if skip {
        sw_api::PLAYBACK_MAX_DURATION_US
    } else {
        longest
    };
    if end.abs_diff(start) > span {
        return Err(Error::Rule("too_large"));
    }
    let method = if head { Method::Head } else { Method::Get };
    let mut permit = shared
        .exports
        .claim(principal, &request, method, Instant::now())?;
    let readers = shared.recorder.archives()?;
    let key = StreamKey::new(
        &name,
        match q.stream {
            Profile::Main => StreamKind::Main,
            Profile::Sub => StreamKind::Sub,
        },
    )
    .map_err(|_| Error::Unavailable)?;
    let limits = ExportLimits {
        duration_us: longest,
        bytes: u64::from(most.export_max_bytes),
        gaps: usize::from(MAX_GAPS),
    };
    // Preflight reads the index and init boxes on the footage threads, with the same limit as each fragment. A format
    // change comes back as where it is (`Err(at_us)`), for the refusal's X-Format-Change-Us.
    let preflight = shared
        .footage
        .clone()
        .run(CHUNK_WAIT, move || {
            // The location holding footage at the start answers; a start inside a frame is fine. A location that
            // cannot be read is logged and skipped, and gives unavailable only if no other location answers.
            let mut unreadable = false;
            for reader in readers {
                let preflight = reader.bind(&key, start, end).and_then(|r| {
                    let export = if skip {
                        r.export_skipping_gaps(limits)
                    } else {
                        r.export(limits)
                    }?;
                    if sound {
                        export.with_sound(limits, sw_store::SoundFit::Whole)
                    } else {
                        Ok(export)
                    }
                });
                match preflight {
                    Err(sw_store::Error::RangeGap) => continue,
                    Err(sw_store::Error::LimitExceeded) => return Err(Error::Rule("too_large")),
                    Err(sw_store::Error::Pruned) => return Err(Error::Rule("expired")),
                    Err(sw_store::Error::FormatChange { at_us }) => return Ok(Err(at_us)),
                    Err(error) => {
                        eprintln!("export skips a storage location that cannot be read: {error}");
                        unreadable = true;
                    }
                    Ok(stream) => return Ok(Ok(stream)),
                }
            }
            Err(if unreadable {
                Error::Unavailable
            } else {
                Error::Rule("range_gap")
            })
        })
        .await?;
    let stream = match preflight {
        Ok(stream) => stream,
        Err(at_us) => {
            // The range before the change, [start_us, at_us), is one the camera recorded in one format.
            let mut refused = crate::http::error(Error::Rule("format_change"));
            refused
                .headers_mut()
                .insert("x-format-change-us", at_us.into());
            return Ok(refused);
        }
    };
    // The camera's lifecycle again immediately before the headers: a camera disabled or removed during the preflight
    // (or since a HEAD reserved this GET's slot), even if made Active again since, answers 409 camera_disabled or 404.
    let (auth, camera) = (proof.clone(), id.clone());
    let still_hears = shared
        .read(move |c| {
            auth.read_only(c, |a| {
                a.camera_access(&camera, false, true)?;
                a.camera_video_since(&camera, generation)?;
                Ok(a.may_hear_recorded(&camera))
            })
        })
        .await?;
    if stream.sound().is_some() && !still_hears {
        // The right to hear it was taken away meanwhile: from the beginning, for the file without.
        drop((permit, stream));
        return Box::pin(export(shared, proof, id, q, request, head)).await;
    }
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CONTENT_LENGTH, stream.content_length)
        .header("X-Start-Us", stream.start_us)
        .header("X-End-Us", stream.end_us);
    if skip {
        let gaps = stream
            .gaps
            .iter()
            .map(|(a, b)| format!("{a}-{b}"))
            .collect::<Vec<_>>()
            .join(",");
        response = response.header("X-Gaps", gaps);
    }
    let included = stream.sound().is_some();
    if asked {
        let said = match () {
            () if included => "included",
            () if hears => "none",
            () => "withheld",
        };
        response = response.header("X-Sound", said);
    }
    let changes = shared.recorder.access();
    let permit = if head {
        permit.reserve(request, Instant::now());
        drop(permit);
        None
    } else {
        Some(permit)
    };
    let state = Stream {
        _permit: permit,
        stream: Some(stream),
        shared,
        proof,
        id,
        changes,
        generation,
        sound: included,
        deadline: None,
        due: true,
    };
    let chunks = futures_util::stream::try_unfold(state, |mut s| async move {
        s.authorize().await?;
        let mut export = s.stream.take().ok_or(Error::Unavailable)?;
        let (chunk, export) = s
            .shared
            .footage
            .run(CHUNK_WAIT, move || {
                let chunk = export.next_chunk().map_err(|_| Error::Unavailable);
                Ok((chunk, export))
            })
            .await?;
        s.stream = Some(export);
        let chunk = chunk?;
        // A fragment prepared while the camera was disabled or removed, or the grant withdrawn, is never sent: the
        // check runs again immediately before the handoff.
        s.shared.footage.hold_prepared().await;
        s.authorize().await?;
        Ok::<_, Error>(chunk.map(|bytes| (bytes, s)))
    });
    response
        .body(Body::from_stream(chunks))
        .map_err(|_| Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        Id::try_from(format!("00000000-0000-4000-8000-0000000000{n:02}")).unwrap()
    }
    const A: &str = "/v0/cameras/c/export?stream=main&start_us=0&end_us=30000000";
    const B: &str = "/v0/cameras/c/export?stream=main&start_us=30000000&end_us=60000000";
    use Method::{Get, Head};

    /// A HEAD of `key` by principal `n` that answered 200.
    fn reserved(slots: &Slots, n: u8, key: &str, t: Instant) {
        slots
            .claim(id(n), key, Head, t)
            .unwrap()
            .reserve(key.into(), t);
    }

    #[test]
    fn a_second_export_between_head_and_get_is_refused_and_the_get_takes_the_reservation() {
        let slots = Slots::default();
        let t = Instant::now();
        reserved(&slots, 1, A, t);
        // The same principal, another export: refused while the reservation stands.
        assert!(matches!(
            slots.claim(id(1), B, Get, t),
            Err(Error::Rule("rate_limited"))
        ));
        // Another principal may still export: two in all.
        let other = slots.claim(id(2), B, Get, t).unwrap();
        // A third principal may not: the reservation counts.
        assert!(matches!(
            slots.claim(id(3), B, Get, t),
            Err(Error::Rule("rate_limited"))
        ));
        // The GET of the same export takes the reservation with no new check, though two slots are in use.
        let get = slots
            .claim(id(1), A, Get, t + Duration::from_secs(9))
            .unwrap();
        // Running, it still holds the principal's slot.
        assert!(matches!(
            slots.claim(id(1), A, Get, t),
            Err(Error::Rule("rate_limited"))
        ));
        drop(get);
        drop(other);
        assert!(slots.claim(id(3), B, Get, t).is_ok());
    }

    #[test]
    fn an_unclaimed_reservation_lapses_after_ten_seconds() {
        let slots = Slots::default();
        let t = Instant::now();
        reserved(&slots, 1, A, t);
        reserved(&slots, 2, A, t);
        assert!(matches!(
            slots.claim(id(3), B, Get, t + Duration::from_millis(9_999)),
            Err(Error::Rule("rate_limited"))
        ));
        let later = t + RESERVATION;
        let _b = slots.claim(id(1), B, Get, later).unwrap();
        let _c = slots.claim(id(3), B, Get, later).unwrap();
    }

    #[test]
    fn a_get_for_another_range_does_not_take_the_reservation() {
        let slots = Slots::default();
        let t = Instant::now();
        reserved(&slots, 1, A, t);
        assert!(matches!(
            slots.claim(id(1), B, Get, t),
            Err(Error::Rule("rate_limited"))
        ));
        // The reservation is still there for its own GET.
        assert!(slots.claim(id(1), A, Get, t).is_ok());
    }

    #[test]
    fn a_repeated_head_is_refused_and_leaves_the_reservation_as_it_was() {
        let slots = Slots::default();
        let t = Instant::now();
        reserved(&slots, 1, A, t);
        // Only a GET takes the reservation: a HEAD of the same export is refused, the deadline stays at t + 10 s.
        assert!(matches!(
            slots.claim(id(1), A, Head, t + Duration::from_secs(8)),
            Err(Error::Rule("rate_limited"))
        ));
        assert!(matches!(
            slots.claim(id(1), B, Get, t + Duration::from_millis(9_999)),
            Err(Error::Rule("rate_limited"))
        ));
        assert!(slots.claim(id(1), B, Get, t + RESERVATION).is_ok());
        // Before it lapses, the GET still takes it.
        reserved(&slots, 2, A, t);
        assert!(
            slots
                .claim(id(2), A, Get, t + Duration::from_secs(9))
                .is_ok()
        );
    }

    #[test]
    fn a_get_that_takes_the_reservation_before_the_head_lets_go_keeps_its_slot() {
        let slots = Slots::default();
        let t = Instant::now();
        let mut head = slots.claim(id(1), A, Head, t).unwrap();
        head.reserve(A.into(), t);
        // The GET arrives before the HEAD's permit is dropped (its response still on the way out).
        let get = slots.claim(id(1), A, Get, t).unwrap();
        drop(head);
        // The GET still holds the principal's slot: another export by it is refused, and it counts toward two.
        assert!(matches!(
            slots.claim(id(1), B, Get, t),
            Err(Error::Rule("rate_limited"))
        ));
        let _other = slots.claim(id(2), B, Get, t).unwrap();
        assert!(matches!(
            slots.claim(id(3), B, Get, t),
            Err(Error::Rule("rate_limited"))
        ));
        drop(get);
        assert!(slots.claim(id(1), B, Get, t).is_ok());
    }

    #[test]
    fn a_refused_get_releases_its_own_reservation_and_no_other() {
        let slots = Slots::default();
        let t = Instant::now();
        reserved(&slots, 1, A, t);
        // Another export's refusal leaves the reservation where it was.
        slots.release(&id(1), B);
        assert!(slots.claim(id(1), B, Method::Head, t).is_err());
        // Its own GET refused (the camera disabled or removed since the HEAD): the principal may export again at once.
        slots.release(&id(1), A);
        assert!(slots.claim(id(1), B, Method::Head, t).is_ok());
    }

    #[test]
    fn a_failed_head_frees_its_slot() {
        let slots = Slots::default();
        let t = Instant::now();
        // A HEAD whose preflight fails drops its permit before it can become a reservation.
        drop(slots.claim(id(1), A, Head, t).unwrap());
        // Nothing is held: the same export may be asked again, and another export takes the slot.
        drop(slots.claim(id(1), A, Head, t).unwrap());
        assert!(slots.claim(id(1), B, Get, t).is_ok());
    }
}
