use async_trait::async_trait;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use sw_camera::{
    Error, Result,
    device::Driver,
    measure::Measurement,
    plan::{self, Context, Executor, Fleet, State, Target},
    settings::{Field, Options, Settings, Snapshot, Support, Value},
};
use uuid::Uuid;

#[derive(Default)]
struct StateDriver {
    quality: Mutex<f64>,
    reads: AtomicUsize,
    writes: AtomicUsize,
    fail_first: AtomicBool,
    offline: AtomicBool,
    lock_on_write: AtomicBool,
    hang: AtomicBool,
    write_error: Mutex<Option<Error>>,
    measure_error: Mutex<Option<Error>>,
}
#[async_trait]
impl Driver for StateDriver {
    async fn read(&self, _: &str) -> Result<Snapshot> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if self.offline.load(Ordering::Relaxed) {
            return Err(Error::Offline);
        }
        let q = *self.quality.lock().unwrap();
        Ok(Snapshot {
            wire: None,
            settings: Settings::from([
                (Field::Quality, Value::Number(q)),
                (Field::Codec, Value::Text("H264".into())),
                (Field::Resolution, Value::Size([640, 480])),
            ]),
            options: Options::from([(
                Field::Quality,
                Support::Range {
                    min: 0.,
                    max: 6.,
                    integer: true,
                },
            )]),
        })
    }
    async fn write(&self, _: &str, v: &Settings) -> Result<()> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        if let Some(e) = *self.write_error.lock().unwrap() {
            return Err(e);
        }
        if self.hang.load(Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        if self.lock_on_write.load(Ordering::Relaxed) {
            return Err(Error::Locked);
        }
        *self.quality.lock().unwrap() = v[&Field::Quality].number().unwrap();
        if self.fail_first.swap(false, Ordering::Relaxed) {
            return Err(Error::Offline);
        }
        Ok(())
    }
    async fn measure(&self, _: &str, _: Duration) -> Result<Measurement> {
        if let Some(e) = *self.measure_error.lock().unwrap() {
            return Err(e);
        }
        Ok(Measurement {
            codec: "H264".into(),
            size: Some([640, 480]),
            frames: 12,
            largest_key_bytes: Some(9),
            ..Default::default()
        })
    }
    async fn keyframe(&self, _: &str) -> Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn recheck_local_inputs_before_contact_and_rollback_ambiguous_acknowledgements() {
    let d = StateDriver::default();
    let id = Uuid::new_v4();
    let mut fleet = Fleet::from([(
        id,
        Target {
            context: Context {
                version: 1,
                inherited: Settings::new(),
            },
            driver: &d,
        },
    )]);
    let selected = vec![(id, String::from("profile"))];
    let desired = Settings::from([(Field::Quality, Value::Number(5.))]);
    let mut review = plan::preview_measured(
        &fleet,
        &selected,
        &desired,
        &std::collections::BTreeMap::from([((id, "profile".to_owned()), 2000000)]),
    )
    .await
    .unwrap();
    assert_eq!(review.targets[0].before_daily_bytes, Some(21600000000));
    assert_eq!(review.targets[0].after_daily_bytes, None);
    let exec = Executor;
    let window = Duration::from_secs(1);
    fleet.get_mut(&id).unwrap().context.version = 2;
    assert_eq!(
        exec.apply(&review, &fleet, window, |_| {})
            .await
            .unwrap_err(),
        Error::Stale
    );
    assert_eq!(d.reads.load(Ordering::Relaxed), 1);
    assert_eq!(d.writes.load(Ordering::Relaxed), 0);
    fleet.get_mut(&id).unwrap().context.version = 1;
    let expires = review.expires_us;
    review.expires_us = 0;
    assert_eq!(
        exec.apply(&review, &fleet, window, |_| {})
            .await
            .unwrap_err(),
        Error::Expired
    );
    review.expires_us = expires;
    *d.quality.lock().unwrap() = 2.;
    assert_eq!(
        exec.apply(&review, &fleet, window, |_| {})
            .await
            .unwrap_err(),
        Error::Stale
    );
    *d.quality.lock().unwrap() = 0.;
    d.fail_first.store(true, Ordering::Relaxed);
    let mut events = vec![];
    let out = exec
        .apply(&review, &fleet, window, |o| events.push(o.state))
        .await
        .unwrap();
    assert_eq!(events, [State::Applying, State::Restored]);
    assert!(out[0].probe.is_some());
    assert_eq!(*d.quality.lock().unwrap(), 0.);
    let unsupported = plan::preview(
        &fleet,
        &selected,
        &Settings::from([(Field::Quality, Value::Number(99.))]),
    )
    .await
    .unwrap();
    let prior = d.reads.load(Ordering::Relaxed);
    assert_eq!(
        exec.apply(&unsupported, &fleet, window, |_| {})
            .await
            .unwrap_err(),
        Error::Unsupported
    );
    assert_eq!(d.reads.load(Ordering::Relaxed), prior);
    d.offline.store(true, Ordering::Relaxed);
    assert_eq!(
        exec.apply(&review, &fleet, window, |_| {}).await.unwrap()[0].state,
        State::Failed
    );
    d.offline.store(false, Ordering::Relaxed);
    d.lock_on_write.store(true, Ordering::Relaxed);
    let writes = d.writes.load(Ordering::Relaxed);
    assert_eq!(
        exec.apply(&review, &fleet, window, |_| {}).await.unwrap()[0].state,
        State::RollbackFailed
    );
    assert_eq!(d.writes.load(Ordering::Relaxed), writes + 1);
}

#[tokio::test(start_paused = true)]
async fn apply_and_restore_have_separate_ninety_second_limits() {
    let d = StateDriver::default();
    let id = Uuid::new_v4();
    let fleet = Fleet::from([(
        id,
        Target {
            context: Context {
                version: 1,
                inherited: Settings::new(),
            },
            driver: &d,
        },
    )]);
    let p = plan::preview(
        &fleet,
        &[(id, "p0".into())],
        &Settings::from([(Field::Quality, Value::Number(4.))]),
    )
    .await
    .unwrap();
    d.hang.store(true, Ordering::Relaxed);
    let start = tokio::time::Instant::now();
    let out = Executor
        .apply(&p, &fleet, Duration::from_secs(1), |_| {})
        .await
        .unwrap();
    assert_eq!(out[0].state, State::RollbackFailed);
    assert_eq!(d.writes.load(Ordering::Relaxed), 2);
    assert_eq!(start.elapsed(), Duration::from_secs(180));
}

#[tokio::test]
async fn an_unsupported_sibling_rejects_every_target_before_hardware_io() {
    let d = StateDriver::default();
    let a = Uuid::from_u128(1);
    let b = Uuid::from_u128(2);
    let fleet = Fleet::from([a, b].map(|id| {
        (
            id,
            Target {
                context: Context {
                    version: 1,
                    inherited: Settings::new(),
                },
                driver: &d,
            },
        )
    }));
    let selected = [(a, "p0".into()), (b, "p0".into())];
    let mut plan = plan::preview(
        &fleet,
        &selected,
        &Settings::from([(Field::Quality, Value::Number(5.))]),
    )
    .await
    .unwrap();
    plan.targets[1].fields[0].requested = Value::Number(100.);
    plan.targets[1].fields[0].supported = false;
    let reads = d.reads.load(Ordering::Relaxed);
    assert_eq!(
        Executor
            .apply(&plan, &fleet, Duration::from_secs(1), |_| panic!(
                "unexpected progress"
            ))
            .await
            .unwrap_err(),
        Error::Unsupported
    );
    assert_eq!(d.reads.load(Ordering::Relaxed), reads);
    assert_eq!(d.writes.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn unresolved_login_ends_apply_or_verify_without_restoration_requests() {
    for error in [
        Error::LoginUnknown,
        Error::Protocol,
        Error::BasicOnly,
        Error::UnsupportedEndpoint(Some(1)),
        Error::Locked,
        Error::Refused,
    ] {
        for on_write in [true, false] {
            let d = StateDriver::default();
            let id = Uuid::new_v4();
            let fleet = Fleet::from([(
                id,
                Target {
                    context: Context {
                        version: 1,
                        inherited: Settings::new(),
                    },
                    driver: &d,
                },
            )]);
            let p = plan::preview(
                &fleet,
                &[(id, "p".into())],
                &Settings::from([(Field::Quality, Value::Number(4.))]),
            )
            .await
            .unwrap();
            *(if on_write {
                &d.write_error
            } else {
                &d.measure_error
            })
            .lock()
            .unwrap() = Some(error);
            let out = Executor
                .apply(&p, &fleet, Duration::from_secs(1), |_| {})
                .await
                .unwrap();
            assert_eq!(out[0].state, State::RollbackFailed);
            assert_eq!(out[0].reason, Some("rollback not attempted, state unknown"));
            assert_eq!(d.writes.load(Ordering::Relaxed), 1);
            assert_eq!(
                d.reads.load(Ordering::Relaxed),
                if on_write { 3 } else { 4 }
            );
        }
    }
}
