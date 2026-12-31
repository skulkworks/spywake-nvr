//! Preview and verify ordered changes against a caller-owned fleet.
use crate::{Error, Result, device::Driver, measure::Measurement, settings::*};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use uuid::Uuid;

/// Server inputs whose changes invalidate a review, including inherited settings.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Context {
    /// Server-side camera configuration version.
    pub version: u64,
    /// Effective inherited video settings at preview time.
    pub inherited: Settings,
}
/// A target resolved by the API after authorization.
pub struct Target<'a> {
    /// Server configuration revision and resolved policy now.
    pub context: Context,
    /// Hardware driver for the selected camera.
    pub driver: &'a dyn Driver,
}
/// Selected devices keyed by durable server ID.
pub type Fleet<'a> = BTreeMap<Uuid, Target<'a>>;
/// A requested field alongside its original value and advertised support.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    /// Requested setting.
    pub field: Field,
    /// Original read-back, absent if unknown.
    pub before: Option<Value>,
    /// Operator-requested value.
    pub requested: Value,
    /// Whether the selected driver can apply and verify this value.
    pub supported: bool,
}
/// Server-side review data for one device.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Review {
    /// Durable server camera ID.
    pub camera: Uuid,
    /// Selected ONVIF media profile token.
    pub profile: String,
    /// Server configuration used by this review.
    pub context: Context,
    /// Complete hardware settings and capability snapshot.
    pub snapshot: Snapshot,
    /// Individual requested changes and support decisions.
    pub fields: Vec<Change>,
    /// Estimated continuous video bytes per day with current settings.
    pub before_daily_bytes: Option<u64>,
    /// Estimated continuous video bytes per day after applying.
    pub after_daily_bytes: Option<u64>,
    /// Advice from the field review and estimation model.
    pub warnings: Vec<String>,
}
/// A reviewed plan. Store it server-side; clients apply by ID.
#[derive(Debug, Serialize, Deserialize)]
pub struct Plan {
    /// Wall-clock expiry in UTC microseconds.
    pub expires_us: i64,
    /// In reviewed application order.
    pub targets: Vec<Review>,
}
/// Terminal outcome for a single target.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Configuration push and verification in progress.
    Applying,
    /// A requested value cannot be safely applied.
    Unsupported,
    /// The reviewed inputs changed.
    Stale,
    /// Hardware could not be read before a write.
    Failed,
    /// Read-back and a new stream sample verified the change.
    Verified,
    /// The previous settings and stream were verified.
    Restored,
    /// The previous state could not be verified.
    RollbackFailed,
}
/// Callback and final result, including observations when available.
#[derive(Debug, Serialize)]
pub struct Outcome {
    /// Durable server camera ID.
    pub camera: Uuid,
    /// Current or final plan state.
    pub state: State,
    /// Explanation when authentication prevents safe restoration.
    pub reason: Option<&'static str>,
    /// Read-back differences from the expected complete snapshot after the attempted change.
    pub differences: BTreeMap<Field, Difference>,
    /// Fresh observation supporting the result.
    pub probe: Option<Measurement>,
}
/// A field missing, added or changed in read-back.
#[derive(Debug, Serialize)]
pub struct Difference {
    /// Expected setting after applying the reviewed values.
    pub expected: Option<Value>,
    /// Actual value read from the device.
    pub actual: Option<Value>,
}
fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64
}
fn daily(settings: &Settings) -> Option<u64> {
    if settings.get(&Field::Mode)?.text()? != "CBR" {
        return None;
    }
    let cap = settings.get(&Field::CapKbps)?.number()?;
    Some((cap * 10_800_000.).round() as u64)
}
/// Read capabilities and current values for all selected profiles, keeping unknown costs null.
pub async fn preview(
    fleet: &Fleet<'_>,
    profiles: &[(Uuid, String)],
    desired: &Settings,
) -> Result<Plan> {
    preview_measured(fleet, profiles, desired, &BTreeMap::new()).await
}
/// Include observed compressed video rates for current VBR storage estimates.
/// When a requested encoder change makes the future VBR rate unknown, its estimate stays absent.
pub async fn preview_measured(
    fleet: &Fleet<'_>,
    profiles: &[(Uuid, String)],
    desired: &Settings,
    rates: &BTreeMap<(Uuid, String), u64>,
) -> Result<Plan> {
    if profiles.is_empty() || desired.is_empty() {
        return Err(Error::Invalid);
    }
    let mut seen = BTreeSet::new();
    let mut targets = vec![];
    for (id, p) in profiles {
        if !seen.insert(id) {
            return Err(Error::Invalid);
        }
        let target = fleet.get(id).ok_or(Error::Invalid)?;
        let snapshot = target.driver.read(p).await?;
        let mut reviewed = desired.clone();
        if reviewed.contains_key(&Field::NtpServer)
            && snapshot.settings.get(&Field::NtpEnabled) == Some(&Value::Bool(false))
        {
            reviewed
                .entry(Field::NtpEnabled)
                .or_insert(Value::Bool(true));
        }
        let mut after = snapshot.settings.clone();
        after.extend(reviewed.clone());
        let fields: Vec<Change> = reviewed
            .iter()
            .map(|(f, v)| Change {
                field: *f,
                before: snapshot.settings.get(f).cloned(),
                requested: v.clone(),
                supported: snapshot.supports(*f, v),
            })
            .collect();
        let observed = rates
            .get(&(*id, p.clone()))
            .map(|bps| bps.saturating_mul(10_800));
        let before_daily_bytes = observed.or_else(|| daily(&snapshot.settings));
        let changes_rate = fields.iter().any(|c| {
            c.before.as_ref() != Some(&c.requested)
                && !matches!(c.field, Field::NtpServer | Field::NtpEnabled)
        });
        let supported = fields.iter().all(|c| c.supported);
        let after_daily_bytes = if !supported {
            None
        } else if changes_rate {
            daily(&after)
        } else {
            before_daily_bytes
        };
        let mut warnings = Vec::new();
        if !supported {
            warnings.push("unsupported_setting".into());
        }
        if after_daily_bytes.is_none() {
            warnings.push("daily_bytes_unknown".into());
        }
        targets.push(Review {
            camera: *id,
            profile: p.clone(),
            context: target.context.clone(),
            before_daily_bytes,
            after_daily_bytes,
            warnings,
            snapshot,
            fields,
        });
    }
    Ok(Plan {
        expires_us: now() + 300_000_000,
        targets,
    })
}
fn readback_differences(expected: &Settings, actual: &Settings) -> BTreeMap<Field, Difference> {
    expected
        .keys()
        .chain(actual.keys())
        .filter(|k| expected.get(k) != actual.get(k))
        .map(|k| {
            (
                *k,
                Difference {
                    expected: expected.get(k).cloned(),
                    actual: actual.get(k).cloned(),
                },
            )
        })
        .collect()
}
async fn verify(
    driver: &dyn Driver,
    p: &str,
    expected: &Settings,
    requested: &Settings,
    wire: Option<(&WidgetConfig, bool)>,
    differences: &mut BTreeMap<Field, Difference>,
    window: Duration,
) -> Result<Measurement> {
    let snapshot = driver.read(p).await?;
    *differences = readback_differences(expected, &snapshot.settings);
    let wire_matches = wire.is_none_or(|(original, restoring)| {
        snapshot.wire.as_ref().is_some_and(|actual| {
            if restoring {
                original == actual
            } else {
                original.unchanged(actual, requested)
            }
        })
    });
    if !differences.is_empty() || !wire_matches {
        return Err(Error::VerificationMismatch);
    }
    let m = driver.measure(p, window).await?;
    let codec = snapshot.settings.get(&Field::Codec).and_then(Value::text);
    let size = snapshot
        .settings
        .get(&Field::Resolution)
        .and_then(Value::size);
    if m.frames < 2
        || m.size.is_none()
        || m.largest_key_bytes.is_none()
        || codec.is_some_and(|s| s != m.codec)
        || size.is_some_and(|s| Some(s) != m.size)
    {
        return Err(Error::VerificationMismatch);
    }
    for (field, value) in requested {
        let ok = match field {
            Field::Codec => value.text() == Some(m.codec.as_str()),
            Field::Resolution => value.size() == m.size,
            Field::Fps => value
                .number()
                .zip(m.fps)
                .is_some_and(|(want, got)| (want - got).abs() <= want * 0.1),
            Field::CapKbps | Field::Mode => snapshot
                .settings
                .get(&Field::CapKbps)
                .and_then(Value::number)
                .zip(m.bitrate_bps)
                .is_some_and(|(cap, bps)| {
                    let ratio = bps as f64 / (cap * 1000.);
                    let cbr =
                        snapshot.settings.get(&Field::Mode).and_then(Value::text) == Some("CBR");
                    ratio <= 1.15 && (!cbr || ratio >= 0.85)
                }),
            Field::GopFrames => {
                let fps = snapshot
                    .settings
                    .get(&Field::Fps)
                    .and_then(Value::number)
                    .ok_or(Error::VerificationMismatch)?;
                let want = value.number().ok_or(Error::VerificationMismatch)? * 1e6 / fps;
                m.median_key_interval_us
                    .is_some_and(|v| (v as f64 - want).abs() <= want * 0.2)
                    && m.open_key_interval_us
                        .is_none_or(|v| v as f64 <= want * 1.5)
                    && m.longest_key_interval_us
                        .is_some_and(|v| v as f64 <= want * 1.5)
            }
            _ => true,
        };
        if !ok {
            return Err(Error::VerificationMismatch);
        }
    }
    Ok(m)
}
/// Runs reviewed plans. It holds no lock across plans: the caller serializes changes to each camera (the server holds
/// a lane for each camera a plan writes, from before the plan's first write until that camera's outcome is published),
/// so plans on cameras they don't share run at the same time, and one plan's targets run in its order.
#[derive(Default)]
pub struct Executor;
impl Executor {
    /// Recheck the entire review before any write. Recheck each device again immediately before writing.
    pub async fn apply(
        &self,
        plan: &Plan,
        fleet: &Fleet<'_>,
        window: Duration,
        mut progress: impl FnMut(&Outcome),
    ) -> Result<Vec<Outcome>> {
        if window.is_zero() || window > Duration::from_secs(60) {
            return Err(Error::Invalid);
        }
        if now() > plan.expires_us {
            return Err(Error::Expired);
        }
        if plan
            .targets
            .iter()
            .any(|r| fleet.get(&r.camera).is_none_or(|t| t.context != r.context))
        {
            return Err(Error::Stale);
        }
        let mut seen = BTreeSet::new();
        if plan.targets.is_empty() {
            return Err(Error::Invalid);
        }
        for r in &plan.targets {
            let mut fields = BTreeSet::new();
            if r.fields.is_empty()
                || !seen.insert(r.camera)
                || r.fields.iter().any(|c| {
                    !fields.insert(c.field)
                        || c.before.as_ref() != r.snapshot.settings.get(&c.field)
                        || c.supported != r.snapshot.supports(c.field, &c.requested)
                })
            {
                return Err(Error::Invalid);
            }
        }
        if plan
            .targets
            .iter()
            .flat_map(|r| &r.fields)
            .any(|c| !c.supported)
        {
            return Err(Error::Unsupported);
        }
        let mut preflight = BTreeMap::new();
        for r in &plan.targets {
            let result = fleet[&r.camera].driver.read(&r.profile).await;
            match result {
                Ok(s) if s != r.snapshot => return Err(Error::Stale),
                Err(Error::Stale) => return Err(Error::Stale),
                Err(e) => {
                    preflight.insert(r.camera, e);
                }
                _ => {}
            }
        }
        let mut outcomes = vec![];
        for r in &plan.targets {
            let driver = fleet[&r.camera].driver;
            let mut differences = BTreeMap::new();
            let mut reason = None;
            let (state, probe) = if let Some(&e) = preflight.get(&r.camera) {
                (initial_failure(e, &mut reason), None)
            } else {
                match driver.read(&r.profile).await {
                    Ok(s) if s == r.snapshot => {
                        progress(&Outcome {
                            camera: r.camera,
                            state: State::Applying,
                            reason: None,
                            probe: None,
                            differences: BTreeMap::new(),
                        });
                        apply_one(driver, r, window, &mut differences, &mut reason).await
                    }
                    Ok(_) | Err(Error::Stale) => (State::Stale, None),
                    Err(e) => (initial_failure(e, &mut reason), None),
                }
            };
            let outcome = Outcome {
                camera: r.camera,
                state,
                differences,
                reason,
                probe,
            };
            progress(&outcome);
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }
}
fn initial_failure(error: Error, reason: &mut Option<&'static str>) -> State {
    match error {
        Error::LoginUnknown
        | Error::BasicOnly
        | Error::UnsupportedEndpoint(_)
        | Error::Refused
        | Error::Locked => {
            *reason = Some("rollback not attempted, state unknown");
            State::RollbackFailed
        }
        _ => State::Failed,
    }
}
// Login uncertainty must never initiate another request. Only these failures have
// evidence independent of the credential (e.g. transport loss after a successful status).
fn may_restore(e: Error) -> bool {
    matches!(
        e,
        Error::VerificationMismatch
            | Error::Offline
            | Error::Unsupported
            | Error::SessionRefused
            | Error::Stale
    )
}
async fn apply_one(
    d: &dyn Driver,
    r: &Review,
    window: Duration,
    differences: &mut BTreeMap<Field, Difference>,
    reason: &mut Option<&'static str>,
) -> (State, Option<Measurement>) {
    let desired: Settings = r
        .fields
        .iter()
        .map(|c| (c.field, c.requested.clone()))
        .collect();
    let mut expected = r.snapshot.settings.clone();
    expected.extend(desired.clone());
    let old: Settings = r
        .fields
        .iter()
        .filter_map(|c| Some((c.field, c.before.clone()?)))
        .collect();
    const LIMIT: Duration = Duration::from_secs(90);
    let change = tokio::time::timeout(LIMIT, async {
        match d
            .write_reviewed(&r.profile, &desired, Some((&r.snapshot, false)))
            .await
        {
            Err(Error::Stale) => return Ok(None),
            result => result?,
        }
        verify(
            d,
            &r.profile,
            &expected,
            &desired,
            r.snapshot.wire.as_ref().map(|wire| (wire, false)),
            differences,
            window,
        )
        .await
        .map(Some)
    })
    .await
    .unwrap_or(Err(Error::Offline));
    match change {
        Ok(Some(m)) => return (State::Verified, Some(m)),
        Ok(None) => return (State::Stale, None),
        Err(e) if may_restore(e) => {}
        Err(_) => {
            *reason = Some("rollback not attempted, state unknown");
            return (State::RollbackFailed, None);
        }
    }
    // A lost acknowledgement or a codec switch can alter other fields as a side effect.
    tokio::time::timeout(LIMIT, async {
        let mut restore = old;
        match d.read(&r.profile).await {
            Ok(s) => {
                if differences.is_empty() {
                    *differences = readback_differences(&expected, &s.settings);
                }
                for (f, v) in &r.snapshot.settings {
                    if r.snapshot.wire.is_none()
                        && s.settings.get(f) != Some(v)
                        && r.snapshot.options.contains_key(f)
                    {
                        restore.insert(*f, v.clone());
                    }
                }
            }
            Err(e) if !may_restore(e) => {
                *reason = Some("rollback not attempted, state unknown");
                return (State::RollbackFailed, None);
            }
            Err(_) => {}
        }
        if let Err(e) = d
            .write_reviewed(&r.profile, &restore, Some((&r.snapshot, true)))
            .await
            && (e == Error::Stale || !may_restore(e))
        {
            *reason = Some("rollback stopped, state unknown");
            return (State::RollbackFailed, None);
        }
        match verify(
            d,
            &r.profile,
            &r.snapshot.settings,
            &restore,
            r.snapshot.wire.as_ref().map(|wire| (wire, true)),
            &mut BTreeMap::new(),
            window,
        )
        .await
        {
            Ok(m) => (State::Restored, Some(m)),
            Err(_) => (State::RollbackFailed, None),
        }
    })
    .await
    .unwrap_or((State::RollbackFailed, None))
}
