//! Restricted plans for the camera's clock and title. Each channel is one executor target.
use super::*;
use sw_api::VideoTextChannel;
use sw_camera::Error as CameraError;

pub(super) fn off() -> Settings {
    Settings::from([
        (Field::ClockOverlay, Value::Bool(false)),
        (Field::TitleOverlay, Value::Bool(false)),
    ])
}

pub(super) fn use_first_endpoint(reach: &mut Reach) {
    if reach.endpoint.is_none() {
        reach.endpoint = reach.baseline.endpoints[1]
            .as_deref()
            .and_then(|endpoint| url::Url::parse(endpoint).ok());
    }
}

#[derive(Clone)]
struct Profiles {
    channel: u32,
    streams: Vec<Profile>,
    endpoints: Vec<(url::Url, String)>,
}

#[derive(Clone)]
pub(super) struct Channel {
    profiles: Profiles,
    review: cam::Review,
}

impl Channel {
    pub(super) fn changes(&self) -> bool {
        !self.review.fields.is_empty()
    }
}

struct TextDriver {
    camera: Arc<Camera>,
    channels: Vec<Profiles>,
    binding: Option<(Arc<Shared>, Arc<Entry>)>,
}

impl TextDriver {
    fn channel(&self, token: &str) -> sw_camera::Result<&Profiles> {
        self.channels
            .iter()
            .find(|p| p.endpoints[0].1 == token)
            .ok_or(CameraError::Stale)
    }
}

#[async_trait::async_trait]
impl Driver for TextDriver {
    async fn read(&self, token: &str) -> sw_camera::Result<Snapshot> {
        let p = self.channel(token)?;
        self.camera.read_text(p.channel, &p.endpoints).await
    }

    async fn write(&self, _: &str, _: &Settings) -> sw_camera::Result<()> {
        Err(CameraError::Invalid)
    }

    async fn write_reviewed(
        &self,
        token: &str,
        values: &Settings,
        review: Option<(&Snapshot, bool)>,
    ) -> sw_camera::Result<()> {
        let (review, restoring) = review.ok_or(CameraError::Invalid)?;
        let (s, entry) = self.binding.as_ref().ok_or(CameraError::Invalid)?;
        let target = entry.targets.first().ok_or(CameraError::Stale)?;
        let p = self.channel(token)?;
        self.camera
            .write_text(p.channel, &p.endpoints, values, review, restoring, async {
                if current_context(s, entry, target.uuid).await != target.context {
                    return Err(CameraError::Stale);
                }
                Ok(())
            })
            .await
    }

    async fn measure(&self, token: &str, window: Duration) -> sw_camera::Result<Measurement> {
        for (_, other) in &self.channel(token)?.endpoints[1..] {
            let stream = self.camera.measure(other, window).await?;
            if stream.frames < 2 || stream.size.is_none() || stream.largest_key_bytes.is_none() {
                return Err(CameraError::VerificationMismatch);
            }
        }
        self.camera.measure(token, window).await
    }

    async fn keyframe(&self, token: &str) -> sw_camera::Result<()> {
        self.camera.keyframe(token).await
    }
}

pub(super) async fn preview(
    s: &Arc<Shared>,
    vault: &mut Vault<PairFiles>,
    scan: uuid::Uuid,
    reach: &Reach,
) -> (VideoOutcome, Vec<Channel>, i64) {
    let endpoints: Vec<_> = [Profile::Main, Profile::Sub]
        .into_iter()
        .zip(&reach.baseline.endpoints)
        .filter_map(|(stream, endpoint)| {
            Some((stream, url::Url::parse(endpoint.as_deref()?).ok()?))
        })
        .collect();
    let context = reach.context.clone();
    let read = connected(s, vault, scan, reach, false, move |camera, _| {
        let (endpoints, context) = (endpoints.clone(), context.clone());
        async move {
            let urls: Vec<_> = endpoints.iter().map(|(_, url)| url.clone()).collect();
            let profiles = camera.text_profiles(&urls).await?;
            let mut groups = BTreeMap::new();
            for ((stream, url), (channel, token)) in endpoints.into_iter().zip(profiles) {
                let group = groups.entry(channel).or_insert_with(|| Profiles {
                    channel,
                    streams: vec![],
                    endpoints: vec![],
                });
                group.streams.push(stream);
                group.endpoints.push((url, token));
            }
            let driver = TextDriver {
                camera,
                channels: groups.into_values().collect(),
                binding: None,
            };
            let targets: Vec<_> = driver
                .channels
                .iter()
                .map(|p| (uuid::Uuid::new_v4(), p.endpoints[0].1.clone()))
                .collect();
            let fleet = targets
                .iter()
                .map(|(id, _)| {
                    (
                        *id,
                        cam::Target {
                            context: context.clone(),
                            driver: &driver,
                        },
                    )
                })
                .collect();
            let plan = cam::preview(&fleet, &targets, &off()).await?;
            Ok((driver.channels, plan))
        }
    })
    .await;
    let (profiles, plan) = match read {
        Ok(result) => result,
        Err(warning) => {
            let mut outcome = failed_outcome(reach, &off(), warning);
            if matches!(warning, "no_management_address" | "unsupported_camera") {
                outcome.state = PlanState::Unsupported;
            }
            return (outcome, vec![], i64::MAX);
        }
    };
    let mut outcome = failed_outcome(reach, &off(), "");
    outcome.fields.clear();
    outcome.warnings.clear();
    let channels: Vec<_> = profiles
        .into_iter()
        .zip(plan.targets)
        .map(|(profiles, mut review)| {
            let fields = reviewed_outcome(reach, &review).fields;
            let supported = review.fields.iter().any(|change| change.supported);
            review.fields.retain(|change| {
                change.supported && change.before.as_ref() != Some(&change.requested)
            });
            outcome.channels.push(VideoTextChannel {
                channel: sw_api::Uint::exact(u64::from(profiles.channel) + 1),
                streams: profiles.streams.clone(),
                fields,
                state: if !supported {
                    PlanState::Unsupported
                } else if review.fields.is_empty() {
                    PlanState::Verified
                } else {
                    PlanState::Ready
                },
            });
            Channel { profiles, review }
        })
        .collect();
    outcome.state = if channels.iter().any(Channel::changes) {
        PlanState::Ready
    } else if outcome
        .channels
        .iter()
        .any(|c| matches!(c.state, PlanState::Verified))
    {
        PlanState::Verified
    } else {
        PlanState::Unsupported
    };
    (outcome, channels, plan.expires_us)
}

pub(super) async fn apply(s: &Arc<Shared>, entry: &Arc<Entry>) -> Result<()> {
    let Some(target) = entry.targets.first() else {
        return Err(Error::Unavailable);
    };
    let (channels, expires_us) = {
        let status = lock(&entry.status)?;
        (status.text.clone(), status.review_expires_us)
    };
    let reach = target.clone();
    let login = with_vault(s, async move |s, vault, scan| {
        connected(s, vault, scan, &reach, false, |camera, _| async move {
            Ok(camera)
        })
        .await
    })
    .await?;
    let lane = s.plans.lane(target.uuid);
    let _lane = lane.lock().await;
    let context = current_context(s, entry, target.uuid).await;
    let gate = s.recorder.gate(&target.archive_name, &target.login);
    let result = match (login, gate) {
        (_, _) if context != target.context => Err(PlanState::Stale),
        (Ok(camera), Some(gate)) => {
            execute(s, entry, target, &channels, expires_us, camera, gate).await
        }
        _ => Err(PlanState::Failed),
    };
    if let Err(state) = result {
        update(entry, &target.camera, |out| {
            for channel in &mut out.channels {
                if matches!(channel.state, PlanState::Ready | PlanState::Applying) {
                    channel.state = state.clone();
                }
            }
        });
    }
    let own = if saves_own() && own_values(entry)?.iter().any(|values| !values.is_empty()) {
        Some(own_save(write_own(s, entry, target, None).await))
    } else {
        None
    };
    let mut status = lock(&entry.status)?;
    let out = &mut status.outcomes[0];
    out.own_save = own;
    let complete = out
        .channels
        .iter()
        .all(|c| matches!(c.state, PlanState::Verified | PlanState::Unsupported));
    out.state = if complete {
        PlanState::Verified
    } else {
        PlanState::Failed
    };
    status.job = if complete {
        JobState::Complete
    } else {
        JobState::Failed
    };
    status.version += 1;
    status.finished_us = sw_control::now_us().ok();
    Ok(())
}

async fn execute(
    s: &Arc<Shared>,
    entry: &Arc<Entry>,
    target: &Reach,
    channels: &[Channel],
    expires_us: i64,
    camera: Arc<Camera>,
    gate: Arc<sw_ingest::CameraAuth>,
) -> std::result::Result<(), PlanState> {
    let driver = Gated::new(
        Arc::new(TextDriver {
            camera,
            channels: channels.iter().map(|c| c.profiles.clone()).collect(),
            binding: Some((s.clone(), entry.clone())),
        }),
        gate,
        target.uuid,
    );
    for channel in channels.iter().filter(|c| !c.changes()) {
        match driver.read(&channel.review.profile).await {
            Ok(snapshot) if snapshot == channel.review.snapshot => (),
            Ok(_) | Err(CameraError::Stale) => return Err(PlanState::Stale),
            Err(_) => return Err(PlanState::Failed),
        }
    }
    let targets: Vec<_> = channels
        .iter()
        .filter(|c| c.changes())
        .map(|c| c.review.clone())
        .collect();
    let fleet = targets
        .iter()
        .map(|r| {
            (
                r.camera,
                cam::Target {
                    context: target.context.clone(),
                    driver: &driver,
                },
            )
        })
        .collect();
    let window = crate::test_duration("SW_TEST_PLAN_WINDOW_MS").unwrap_or(WINDOW);
    s.plans
        .executor
        .apply(
            &cam::Plan {
                expires_us,
                targets,
            },
            &fleet,
            window,
            |outcome| {
                if let Some(index) = channels
                    .iter()
                    .position(|c| c.review.camera == outcome.camera)
                {
                    let channel = &channels[index];
                    if outcome.state == cam::State::Verified {
                        refresh(&s.plans, &target.camera, channel);
                        s.plans.verified(target.uuid, &entry.id);
                    }
                    update(entry, &target.camera, |out| {
                        let mut state = plan_state(outcome.state);
                        if matches!(state, PlanState::RollbackFailed)
                            && driver
                                .sent_for(&channel.review.profile)
                                .iter()
                                .all(|w| *w == Sent::NotWritten)
                        {
                            state = PlanState::Failed;
                        }
                        out.channels[index].state = state;
                    });
                }
            },
        )
        .await
        .map_err(|e| match e {
            CameraError::Stale | CameraError::Expired => PlanState::Stale,
            _ => PlanState::Failed,
        })?;
    Ok(())
}

fn refresh(plans: &Plans, camera: &Id, channel: &Channel) {
    let now = std::time::Instant::now();
    let mut refresh = plans
        .overlay_refresh
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for stream in &channel.profiles.streams {
        refresh.insert((camera.clone(), matches!(stream, Profile::Main)), now);
    }
}

/// Verified writes only, on each stream that shares their channel.
pub(super) fn own_values(entry: &Entry) -> Result<[Vec<ReadSetting>; 2]> {
    let status = lock(&entry.status)?;
    let mut values = [vec![], vec![]];
    for (channel, out) in status.text.iter().zip(&status.outcomes[0].channels) {
        if matches!(out.state, PlanState::Verified) {
            for stream in &out.streams {
                values[usize::from(matches!(stream, Profile::Sub))].extend(
                    channel
                        .review
                        .fields
                        .iter()
                        .flat_map(|c| leaves(c.field, Some(&c.requested))),
                );
            }
        }
    }
    Ok(values)
}
