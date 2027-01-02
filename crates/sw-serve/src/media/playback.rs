//! Order position, credit and lane-lifecycle barriers on the same writer as their pictures.
use super::*;
use sw_api::Playback;
impl Session {
    pub(super) async fn playback(
        &mut self,
        w: &mut Writer,
        lane: NonZeroU16,
        request: Uint,
        action: Playback,
    ) -> Result<bool> {
        let Some(b) = self.lanes.get_mut(&lane.get()).filter(|b| !b.closed) else {
            return rejected(w, request, "not_found").await.map(|()| false);
        };
        if b.ending.is_some() && !matches!(action, Playback::Credit { .. } | Playback::Pause) {
            // The lane reached its end and is draining its tracks: credit and pause are accepted while it drains
            // (pause clears the epoch so the next poll closes it); other playback commands close it now and find no
            // lane.
            self.close_lane(w, lane.get(), "ended").await?;
            return rejected(w, request, "not_found").await.map(|()| false);
        }
        let Some(a) = b.archive.as_mut() else {
            return rejected(w, request, "invalid_value").await.map(|()| false);
        };
        if action.validate().is_err() {
            return rejected(w, request, "invalid_value").await.map(|()| false);
        }
        match action {
            Playback::Pause => {
                a.pause();
                let superseded = a.pending.take();
                paused(b);
                if let Some((old, _)) = superseded {
                    rejected(w, old, "superseded").await?;
                }
                reply(w, MediaReply::Accepted { request }).await?;
                Ok(true)
            }
            Playback::Credit {
                for_request,
                pictures,
            } => {
                if a.request != Some(for_request) {
                    return rejected(w, request, "conflict").await.map(|()| false);
                }
                let sum = a.credit.saturating_add(pictures);
                if sum > 64 {
                    return rejected(w, request, "invalid_value").await.map(|()| false);
                }
                a.credit = sum;
                reply(w, MediaReply::Accepted { request }).await?;
                Ok(true)
            }
            Playback::Scrub { .. } if a.scrub => {
                if let Some((old, _)) = a.pending.replace((request, action)) {
                    rejected(w, old, "superseded").await?;
                }
                Ok(true)
            }
            _ => self.position(w, lane, request, action).await,
        }
    }
    async fn position(
        &mut self,
        w: &mut Writer,
        lane: NonZeroU16,
        request: Uint,
        action: Playback,
    ) -> Result<bool> {
        let reads = self.shared.stored_reads();
        let b = self.lanes.get_mut(&lane.get()).ok_or(Error::Unavailable)?;
        let a = b.archive.as_mut().ok_or(Error::Unavailable)?;
        let result = a.position(b.spec.clone(), request, action).await;
        if !self.fence(w, lane.get(), Some(request)).await? {
            return Ok(false);
        }
        let b = self.lanes.get_mut(&lane.get()).ok_or(Error::Unavailable)?;
        let a = b.archive.as_mut().ok_or(Error::Unavailable)?;
        match result {
            Ok(plan) => {
                positioned(b, &plan, reads);
                // Another play starts afresh, also where its first picture follows the last one's.
                if let Some(sound) = b.archive.as_mut().and_then(|a| a.sound.as_mut()) {
                    sound.skip();
                }
                let Some(a) = b.archive.as_mut() else {
                    return Err(Error::Unavailable);
                };
                if let Some((old, _)) = a.pending.take() {
                    rejected(w, old, "superseded").await?;
                }
                // Checked again at each reply it sends: a change signalled while the superseded
                // command's rejection went out rejects this one and closes the lane.
                if !self.fence(w, lane.get(), Some(request)).await? {
                    return Ok(false);
                }
                reply(
                    w,
                    MediaReply::Positioned {
                        lane,
                        request,
                        precision: plan.precision,
                        target_us: plan.pos.wall_us.try_into()?,
                        sequence: plan.pos.sequence.try_into()?,
                        preroll_pictures: plan.preroll.try_into()?,
                    },
                )
                .await?;
                if self.fence(w, lane.get(), None).await? {
                    gaps(w, lane, request, plan.gaps).await?;
                }
                Ok(true)
            }
            Err(Error::Rule(code)) => {
                rejected(w, request, code).await?;
                if a.lost() {
                    return self
                        .close_lane(w, lane.get(), "range_gap")
                        .await
                        .map(|()| false);
                }
                match code {
                    "unsupported_feature" => self.close_lane(w, lane.get(), "unsupported").await?,
                    // The lane's archive failed or stopped answering: resolve the command, then end that lane only.
                    "unavailable" => self.close_lane(w, lane.get(), "unavailable").await?,
                    _ => {}
                }
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
    pub(super) async fn deliver(&mut self, w: &mut Writer, id: u16) -> Result<()> {
        let lane = NonZeroU16::new(id).ok_or(Error::Unavailable)?;
        // Where a recorded tracks lane reads the store; looked up once a delivery, used only at a reset.
        let reads = self.shared.stored_reads();
        // A lane that is gone, closed or no longer reading has nothing to deliver; that is not a socket error.
        let Some(a) = self
            .lanes
            .get_mut(&id)
            .filter(|b| !b.closed)
            .and_then(|b| b.archive.as_mut())
        else {
            return Ok(());
        };
        let request = a.request.ok_or(Error::Unavailable)?;
        let key_only = a.key_only;
        let batch = a.read().await;
        if !self.fence(w, id, None).await? {
            return Ok(());
        }
        let delivered = !batch.items.is_empty();
        for (n, mut item) in batch.items.into_iter().enumerate() {
            if n > 0 {
                // Test builds hold the delivery here, between two records of one batch.
                if cfg!(feature = "test-fixtures") {
                    flush(w).await?;
                    self.shared.footage.hold_delivery().await;
                }
            }
            // Every record is checked against a signalled change before it goes out; without
            // one this reads only the in-memory watch.
            if !self.fence(w, id, None).await? {
                return Ok(());
            }
            gaps(w, lane, request, std::mem::take(&mut item.gaps)).await?;
            let ended = item.ended;
            let b = self.lanes.get_mut(&id).ok_or(Error::Unavailable)?;
            let Some(out) = recorded_messages(b, id, item, key_only, &reads)? else {
                return self.close_lane(w, id, "unsupported").await;
            };
            for message in out {
                if !self.fence(w, id, None).await? {
                    return Ok(());
                }
                // Hearing may have been taken back a moment ago, with the pictures going on.
                if message.sound && !self.lanes.get(&id).is_some_and(Binding::hears) {
                    continue;
                }
                feed(w, message.record).await?;
            }
            if ended {
                flush(w).await?;
                return self.end_lane(w, id).await;
            }
        }
        flush(w).await?;
        // Test builds hold the lane here, after the batch's last record.
        self.shared.footage.hold_after_delivery(id).await;
        let b = self.lanes.get_mut(&id).ok_or(Error::Unavailable)?;
        after_delivery(b);
        let recorder = &self.shared.recorder;
        let key = &b.key;
        if let Some(a) = b.archive.as_mut() {
            a.settle(&batch.end, delivered, || {
                recorder.live(&key.to_string()).ok().flatten()
            });
        }
        match batch.end {
            archive::End::More | archive::End::Waiting => {}
            archive::End::Ended => return self.end_lane(w, id).await,
            archive::End::Failed(Error::Rule("unavailable")) => {
                return self.close_lane(w, id, "unavailable").await;
            }
            archive::End::Failed(_) => return self.close_lane(w, id, "range_gap").await,
        }
        if let Some(a) = b.archive.as_mut()
            && a.request.is_none()
            && let Some((new, action)) = a.pending.take()
        {
            self.position(w, lane, new, action).await?;
        }
        Ok(())
    }
}
/// The lane was paused. Its picture stays on screen, and the records of the paused epoch up to it may follow the reply
/// (near now they were not stored yet when the picture went out), until the next positioning command; none past
/// it. A lane draining at its end drops its epoch, so it closes at once.
pub(super) fn paused(b: &mut Binding) {
    let ending = b.ending.is_some();
    if let Some(s) = b.stored.as_mut() {
        if ending {
            s.stop();
        } else {
            s.hold();
        }
    }
}
/// A delivery's pictures were sent: the lane's tracks take in finished reads and start the next. A seek, step or scrub
/// that delivered its picture leaves it on screen, and its tracks read only what it needs.
pub(super) fn after_delivery(b: &mut Binding) {
    let still = b.archive.as_ref().is_some_and(|a| a.request.is_none());
    if let Some(s) = b.stored.as_mut() {
        if still {
            s.hold();
        }
        s.pump();
    }
}
/// A positioning command landed (before its Positioned goes out): the barrier, so no track record of the old epoch
/// follows Positioned, then the first store read of the epoch that starts at the plan's key, so it runs during the
/// client's round trip and the footage read. Pictures never wait for it.
pub(super) fn positioned(b: &mut Binding, plan: &archive::Plan, reads: Option<stored::Reads>) {
    let key_only = b.archive.as_ref().is_some_and(|a| a.key_only);
    if let Some(s) = b.stored.as_mut() {
        s.stop();
        s.prepare(plan.key_us, key_only, reads);
    }
}
/// A record of a recorded lane, and whether it is one of its sound.
pub(super) struct Out {
    pub record: axum::body::Bytes,
    pub sound: bool,
}
impl From<axum::body::Bytes> for Out {
    fn from(record: axum::body::Bytes) -> Self {
        Self {
            record,
            sound: false,
        }
    }
}
/// The records of some of a lane's sound in its epoch. One that can't be encoded is left out, and the next starts afresh.
fn sound_messages(b: &mut Binding, heard: Vec<archive::Heard>) -> Vec<Out> {
    let Some(sound) = b.archive.as_mut().and_then(|a| a.sound.as_mut()) else {
        return vec![];
    };
    let mut out = vec![];
    for heard in heard {
        let sent = sound.record(b.epoch, heard);
        match picture::sound(&b.spec, b.epoch, sent) {
            Ok(record) => out.push(Out {
                record,
                sound: true,
            }),
            Err(_) => sound.skip(),
        }
    }
    out
}
/// What one recorded picture sends on its lane, in order: the sound from before it, Timing when it starts a new epoch (with
/// the detector period while the epoch carries tracks), the sound that starts with it, the picture, then the lane's track
/// records now due, at most `stored::RECORDS_PER_TURN`. A new epoch also starts the lane's tracks afresh from the picture's
/// time. `None` when the client cannot decode the picture.
pub(super) fn recorded_messages(
    b: &mut Binding,
    id: u16,
    mut item: archive::Delivery,
    key_only: bool,
    reads: &Option<stored::Reads>,
) -> Result<Option<Vec<Out>>> {
    let pts = item.unit.wall_us;
    let key = item.unit.key;
    let mut out = Vec::with_capacity(2);
    if item.reset {
        // Silence that began before this picture is told in the epoch it starts, so from there on.
        for heard in &mut item.sounds {
            if let archive::Heard::End(at) = heard {
                *at = pts.max(*at);
            }
        }
        // What was heard before it belongs to the epoch that ends here.
        let older =
            |h: &archive::Heard| matches!(h, archive::Heard::Block(p, _) if p.wall_us < pts);
        let n = item.sounds.iter().take_while(|h| older(h)).count();
        let before = item.sounds.drain(..n).collect();
        if b.epoch > 0 {
            out.extend(sound_messages(b, before));
        }
    }
    if item.reset {
        b.epoch = b.epoch.checked_add(1).ok_or(Error::Unavailable)?;
        if let Some(s) = b.stored.as_mut() {
            s.reset(pts, key_only, reads.clone());
        }
    }
    let Ok(data) = picture::encode(
        &b.spec,
        b.epoch,
        item.unit,
        item.reset,
        false,
        item.live_edge,
    ) else {
        return Ok(None);
    };
    if item.reset {
        let period = b.stored.as_ref().map_or(0, |s| s.period());
        out.push(picture::timing(id, b.epoch, period, 0)?.into());
    }
    out.extend(sound_messages(b, item.sounds));
    out.push(data.into());
    if let Some(s) = b.stored.as_mut() {
        s.sent(pts, key);
        s.pump();
    }
    out.extend(stored_messages(b).into_iter().map(Out::from));
    Ok(Some(out))
}
async fn gaps(
    w: &mut Writer,
    lane: NonZeroU16,
    request: Uint,
    ranges: Vec<(i64, i64)>,
) -> Result<()> {
    for (start, end) in ranges {
        reply(
            w,
            MediaReply::Gap {
                request,
                lane,
                start_us: start.try_into()?,
                end_us: end.try_into()?,
            },
        )
        .await?;
    }
    Ok(())
}
