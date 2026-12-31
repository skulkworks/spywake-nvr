//! What a zone, a mask, a higher confidence or an alert rule would have done to a day that has been (POST /trials): the
//! camera's stored tracks worked out again by `sw-replay` with everything as saved, and with the change. "As saved" is
//! always worked out too, never read from the stored events, so both counts come from the same method.
//!
//! No video is read and no detector runs for that, so what can only add to what was found (a lower confidence, a smaller
//! mask, another model) can't be told from it, and is said to be so rather than guessed. When asked to, a trial goes on to
//! look at the day's video ([`crate::checks`]): at all of it for those, or around the events the tracks can't tell about.
//! Both counts of a day looked at again come from that look, never one of them from what was found live.

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use std::collections::{BTreeMap, BTreeSet};
use sw_analysis::camera::CameraConfig;
use sw_analysis_store::{SettingsRow, StoreReader, StoredDay};
use sw_api::{
    Id, Item, Mask, MaskAppliesTo, NewTrial, NotificationRule, Point, PutMask, PutZone, TimeUs,
    Trial, TrialAlso, TrialChanged, TrialConfidence, TrialCounts, TrialDot, TrialGap,
    TrialGapReason, TrialMask, TrialModel, TrialRule, TrialRuleCount, TrialVerdict, TrialZone,
    Uint, Zone,
};
use sw_control::{Authorized, Error, ModeHistory, ResourceKind, Result};
use sw_geom::{CellMask, Polygon, Us};
use sw_media::StreamKind;
use sw_replay::video::{self, Change, Span};
use sw_replay::{Alert, Day, Event, How, Unknown, Verdict, alerts, motion_under, place};
use sw_replay::{regroup, verdicts};
use sw_serve::{Prepared, TrialMaker, TrialResult, TrialWork, Tried};
use sw_track::report::ZoneRule;
use uuid::Uuid;

use crate::analysis::written::Settings;
use crate::analysis_config::{self, CameraAnalysis, Overrides, all, camera_config};
use crate::checks::{Checks, Plan, Seen, Unanswered};
use crate::kept_video::KeptVideo;

/// The server being away for less than this isn't worth telling: a restart.
const AWAY_US: Us = 60_000_000;
/// Points looked at across and down the picture to see whether a mask still covers what it did, and how many may be left
/// out before it doesn't: less than a thousandth of the picture is a hand's wobble.
const GRID: (u16, u16) = (160, 90);
const UNCOVERED_POINTS: usize = 12;
/// The squares of a stored motion grid.
const SQUARES: (u16, u16) = (20, 12);
/// How long after a moment has been looked at an event of it can still turn up: something recognised counts from before it
/// was sure, and plain motion is told of when it is over, after ten minutes at most.
const OBJECT_SLACK_US: Us = 10_000_000;
const MOTION_SLACK_US: Us = 660_000_000;

/// Works trials out with the server's own settings.
pub struct Maker {
    settings: crate::config::Settings,
    zone: TimeZone,
    checks: Checks,
}

impl Maker {
    /// `zone`: the server's time zone, whose days are tried.
    pub fn new(settings: crate::config::Settings, zone: TimeZone, checks: Checks) -> Maker {
        Maker {
            settings,
            zone,
            checks,
        }
    }
}

/// The day a trial is about.
#[derive(Clone)]
struct When {
    day: String,
    from: Us,
    to: Us,
    zone: TimeZone,
}

impl When {
    /// A day that is over.
    fn parse(text: &str, zone: &TimeZone, now_us: Us) -> Result<When> {
        let date: Date = text.parse().map_err(|_| Error::Rule("malformed"))?;
        let next = date.tomorrow().map_err(|_| Error::Rule("invalid_value"))?;
        let (from, to) = (
            sw_serve::local_midnight_us(date, zone)?,
            sw_serve::local_midnight_us(next, zone)?,
        );
        if to > now_us {
            return Err(Error::Detail {
                code: "invalid_value",
                message: "That day isn’t over yet.".into(),
                field: Some("day".into()),
            });
        }
        Ok(When {
            day: date.to_string(),
            from,
            to,
            zone: zone.clone(),
        })
    }

    fn has(&self, at: Us) -> bool {
        (self.from..self.to).contains(&at)
    }

    fn day_of(&self, at: Us) -> Option<String> {
        let at = Timestamp::from_microsecond(at).ok()?;
        Some(self.zone.to_datetime(at).date().to_string())
    }
}

/// A camera with its saved settings, as its analysis takes them.
struct Saved {
    id: Id,
    config: sw_analysis::CameraConfig,
    motion_notifies: bool,
}

impl Saved {
    fn of(camera: &CameraAnalysis) -> Result<Saved> {
        Ok(Saved {
            id: camera.id.clone(),
            config: camera_config(camera, &Overrides::default()).map_err(|_| Error::Unavailable)?,
            motion_notifies: camera.values.motion_notifies,
        })
    }
}

/// A camera's day, with what was in force then.
struct Past {
    day: Day,
    gaps: Vec<TrialGap>,
    /// The settings in force at the start of the day and each change in it.
    settings: Vec<(Us, Settings)>,
    /// The lowest confidences in force.
    min: f32,
    oldest: Option<Us>,
}

impl Past {
    fn read(reader: &StoreReader, camera: &Saved, when: &When) -> Result<Past> {
        let id = camera.id.as_str();
        let stored = reader
            .day(id, when.from, when.to)
            .map_err(|_| Error::Unavailable)?;
        let settings = parsed(&stored.settings);
        let tracker = &camera.config.tracker;
        let lowest = |of: fn(&Settings) -> f64, saved: f32| {
            settings
                .iter()
                .map(|(_, s)| of(s) as f32)
                .min_by(f32::total_cmp)
                .unwrap_or(saved)
        };
        let strong = lowest(|s| s.strong_confidence, tracker.strong);
        let min = lowest(|s| s.min_confidence, tracker.min_confidence);
        Ok(Past {
            gaps: gaps(&camera.id, &stored, &settings, when)?,
            oldest: reader.oldest_event(id).map_err(|_| Error::Unavailable)?,
            day: Day::new(stored, strong),
            settings,
            min,
        })
    }

    /// The day with everything as saved, whatever was in force then.
    fn as_saved(&self, camera: &Saved) -> How {
        let mut how = How::as_it_was(camera.config.incidents);
        how.masks = camera.config.detection_masks.clone();
        self.raise(
            &mut how,
            camera.config.tracker.min_confidence,
            camera.config.tracker.strong,
        );
        how
    }

    /// Takes away what is under these confidences, where they are higher than what was in force.
    fn raise(&self, how: &mut How, min: f32, strong: f32) {
        how.min_confidence = (min > self.min).then_some(min);
        how.strong_confidence = (strong > self.day.strong).then_some(strong);
    }

    /// The day's events, those that began in it.
    fn events(&self, how: &How, unknown: Unknown, when: &When) -> Vec<Event> {
        let mut events = regroup(&self.day, how, unknown);
        events.retain(|e| when.has(e.state.activity_start_us));
        events
    }

    fn tried(&self, camera: &Id, event: &Event, verdict: TrialVerdict) -> Tried {
        Tried {
            verdict,
            at_us: event.state.activity_start_us,
            end_us: event.state.activity_end_us,
            camera: camera.clone(),
            classes: event.state.classes.clone(),
            stored: self.day.stored_as(&event.state),
            picture: None,
        }
    }
}

fn parsed(rows: &[SettingsRow]) -> Vec<(Us, Settings)> {
    rows.iter()
        .filter_map(|r| Some((r.from_us, serde_json::from_str(&r.settings).ok()?)))
        .collect()
}

/// When nothing was looked at in the day.
fn gaps(
    camera: &Id,
    stored: &StoredDay,
    settings: &[(Us, Settings)],
    when: &When,
) -> Result<Vec<TrialGap>> {
    let mut spans: Vec<(Us, Us, TrialGapReason)> = Vec::new();
    for (n, (from, s)) in settings.iter().enumerate() {
        if !s.detection {
            let to = settings.get(n + 1).map_or(when.to, |next| next.0);
            spans.push((*from, to, TrialGapReason::DetectionOff));
        }
    }
    for r in &stored.restarts {
        if let Some(last) = r.last_us
            && r.started_us - last >= AWAY_US
        {
            spans.push((last, r.started_us, TrialGapReason::ServerOff));
        }
    }
    spans.sort_by_key(|s| s.0);
    spans
        .into_iter()
        .map(|(from, to, reason)| (from.max(when.from), to.min(when.to), reason))
        .filter(|(from, to, _)| from < to)
        .map(|(from, to, reason)| {
            Ok(TrialGap {
                camera_id: camera.clone(),
                start_us: TimeUs::try_from(from)?,
                end_us: TimeUs::try_from(to)?,
                reason,
            })
        })
        .collect()
}

/// Since when what is saved has been so, when that is during the day or after it: `is` says whether written settings have it
/// as saved, or that they don't have it at all (`None`).
fn changed(
    reader: &StoreReader,
    camera: &Id,
    past: &Past,
    when: &When,
    is: impl Fn(&Settings) -> Option<bool>,
) -> Result<Option<TrialChanged>> {
    let Some((_, first)) = past.settings.first() else {
        return Ok(None);
    };
    let later = parsed(
        &reader
            .settings_since(camera.as_str(), when.to, 1_000)
            .map_err(|_| Error::Unavailable)?,
    );
    let mut state = is(first);
    let mut since = None;
    for (at, s) in past.settings.iter().skip(1).chain(&later) {
        let now = is(s);
        if now == Some(true) && state != Some(true) {
            since = Some((*at, state.is_none()));
        }
        state = now;
    }
    since
        .map(|(at, made)| {
            Ok(TrialChanged {
                at_us: TimeUs::try_from(at)?,
                made,
            })
        })
        .transpose()
}

fn count(n: usize) -> Result<Uint> {
    Ok(Uint::try_from(n as u64)?)
}

fn uuid(id: &Id) -> Result<Uuid> {
    Uuid::parse_str(id.as_str()).map_err(|_| Error::Rule("malformed"))
}

/// The parts of an answer every trial has, counted from its events.
#[derive(Clone)]
struct Answer<'a> {
    id: Id,
    when: &'a When,
    camera_ids: Vec<Id>,
    counted: TrialCounts,
    /// Whether anything is saved to compare with.
    compared: bool,
    oldest: Option<Us>,
    gaps: Vec<TrialGap>,
    events: Vec<Tried>,
}

impl Answer<'_> {
    fn result(mut self) -> Result<TrialResult> {
        self.events.sort_by_key(|e| e.at_us);
        let of = |v: TrialVerdict| self.events.iter().filter(|e| e.verdict == v).count();
        let (stays, goes) = (of(TrialVerdict::Stays), of(TrialVerdict::Goes));
        let (new, unsure) = (of(TrialVerdict::New), of(TrialVerdict::Unsure));
        Ok(TrialResult {
            trial: Trial {
                id: self.id,
                day: self.when.day.clone(),
                start_us: TimeUs::try_from(self.when.from)?,
                end_us: TimeUs::try_from(self.when.to)?,
                oldest_day: self.oldest.and_then(|at| self.when.day_of(at)),
                camera_ids: self.camera_ids,
                counted: self.counted,
                before: self
                    .compared
                    .then(|| count(stays + goes + unsure))
                    .transpose()?,
                after: count(stays + new + unsure)?,
                stays: count(stays)?,
                goes: count(goes)?,
                new: count(new)?,
                unsure: count(unsure)?,
                also: None,
                rules: vec![],
                dots: vec![],
                unknown: self.gaps,
                changed: None,
                uncovered: false,
                stays_unsure: false,
                mode_unknown_until_us: None,
                check: None,
            },
            events: self.events,
            check: None,
        })
    }
}

/// Everything saved that a trial is compared with.
struct Kept {
    cameras: Vec<CameraAnalysis>,
    ids: Vec<Id>,
    plan: sw_control::recording::RecordingPlan,
    /// The detector's setting, for a trial that looks at the video.
    detector: Option<sw_api::DetectorSetting>,
}

impl Kept {
    /// The camera, which the caller has checked is there.
    fn camera(&self, id: &Id) -> Result<&CameraAnalysis> {
        self.cameras
            .iter()
            .find(|c| &c.id == id)
            .ok_or(Error::Rule("not_found"))
    }
}

/// A name no saved zone or mask has: a trial is asked for before the name is typed.
fn stand_in() -> String {
    format!("trial {}", Uuid::new_v4())
}

impl TrialMaker for Maker {
    fn prepare(&self, a: &mut Authorized<'_>, new: &NewTrial) -> Result<Prepared> {
        let when = When::parse(&new.day, &self.zone, sw_control::now_us()?)?;
        let kept = self.kept(a, new.video)?;
        let c = &new.change;
        let asked = serde_json::to_string(new)?;
        let look = |camera: &Id| self.look(&kept, camera, asked.clone());
        let (about, look, work) = match (&c.zone, &c.mask, &c.confidence, &c.rule, &c.model) {
            (Some(zone), None, None, None, None) if !new.video => {
                let (about, work) = zone_trial(a, &kept, when, zone)?;
                (about, None, work)
            }
            (None, None, None, Some(rule), None) if !new.video => {
                let (about, work) = rule_trial(a, &kept, when, rule)?;
                (about, None, work)
            }
            (None, Some(mask), None, None, None) => {
                let look = look(&mask.value.camera_id)?;
                let (about, work) = mask_trial(&kept, when, mask, look.clone())?;
                (about, look, work)
            }
            (None, None, Some(confidence), None, None) => {
                let look = look(&confidence.camera_id)?;
                let (about, work) = confidence_trial(&kept, when, confidence, look.clone())?;
                (about, look, work)
            }
            (None, None, None, None, Some(model)) => {
                let look = look(&model.camera_id)?;
                let (about, work) = model_trial(&kept, when, model, look.clone())?;
                (about, look, work)
            }
            (Some(_), ..) | (_, _, _, Some(_), _) if new.video => {
                return Err(Error::Detail {
                    code: "invalid_value",
                    message: "The stored tracks answer this: there is nothing to look at.".into(),
                    field: Some("video".into()),
                });
            }
            _ => return Err(Error::Rule("malformed")),
        };
        Ok(match look {
            // Beside the trial from the tracks alone, which is asked for with every change of the same thing.
            Some(look) => Prepared {
                about: format!("video of {about}"),
                same: Some(look.same),
                work,
            },
            None => Prepared {
                about,
                same: None,
                work,
            },
        })
    }

    fn checks(&self) -> bool {
        true
    }
}

impl Maker {
    /// Everything saved, the detector's setting with it when video is to be looked at.
    fn kept(&self, a: &mut Authorized<'_>, video: bool) -> Result<Kept> {
        let plan = a
            .recording_plan(None, &self.settings)?
            .ok_or(Error::Rule("not_found"))?;
        let cameras = analysis_config::cameras(a, &plan)?;
        let detector = if video {
            let installation = a.installation().clone();
            let item = a.resource(ResourceKind::Analysis, &installation)?;
            let settings: sw_api::AnalysisSettings = serde_json::from_value(item.value)?;
            Some(settings.detector)
        } else {
            None
        };
        Ok(Kept {
            ids: cameras.iter().map(|c| c.id.clone()).collect(),
            cameras,
            plan,
            detector,
        })
    }

    /// What the measuring command looks at ([`crate::check_speed`]): the hour of the last day with the most events of all
    /// that have their video, of any camera or of `only`, with a lower confidence or with `model`. How
    /// many events it had, too.
    pub(crate) fn busiest_hour(
        &self,
        a: &mut Authorized<'_>,
        reader: &StoreReader,
        only: Option<&str>,
        model: Option<&str>,
    ) -> Result<(Plan, usize)> {
        const HOUR_US: Us = 3_600_000_000;
        let kept = self.kept(a, true)?;
        // Away from what is being written now.
        let end = sw_control::now_us()? - HOUR_US / 12;
        let mut best: Option<((bool, usize, Us), Look, Span)> = None;
        for camera in &kept.cameras {
            if only.is_some_and(|only| only != camera.id.as_str()) {
                continue;
            }
            let Some(look) = self.look(&kept, &camera.id, String::new())? else {
                continue;
            };
            let video = look
                .videos
                .iter()
                .filter_map(|(_, v)| v.stretches(end - 24 * HOUR_US, end).ok())
                .max_by_key(|kept| video::length(kept, (end - 24 * HOUR_US, end)));
            let Some(video) = video else { continue };
            for hour in 0..24 {
                let at = (end - (hour + 1) * HOUR_US, end - hour * HOUR_US);
                let length = video::length(&video, at);
                if length < HOUR_US / 12 {
                    continue;
                }
                let day = reader
                    .day(camera.id.as_str(), at.0, at.1)
                    .map_err(|_| Error::Unavailable)?;
                let events = day.incidents.len();
                let worth = (length > HOUR_US / 10 * 9, events, length);
                if best.as_ref().is_none_or(|(b, ..)| worth > *b) {
                    best = Some((worth, look.clone(), at));
                }
            }
        }
        let Some(((_, events, _), look, (from, to))) = best else {
            return Err(not_looked(
                "no_video",
                "There is no hour with video in the last day.",
            ));
        };
        let when = When {
            day: String::new(),
            from,
            to,
            zone: self.zone.clone(),
        };
        let with = match model {
            Some(model) => With::Model(model.to_owned()),
            None => With::Confidence {
                min: look.camera.values.min_confidence * 0.6,
                strong: look.camera.values.strong_confidence * 0.6,
            },
        };
        Ok((look.plan(&when, with, None, false, vec![])?, events))
    }

    /// What a look again needs of the configuration ([`crate::look_again`]): of `only`, or of every camera.
    pub(crate) fn as_saved(&self, a: &mut Authorized<'_>, only: Option<&Id>) -> Result<Vec<Look>> {
        let kept = self.kept(a, true)?;
        let ids = kept.ids.iter().filter(|id| only.is_none_or(|o| o == *id));
        let mut looks = Vec::new();
        for id in ids {
            looks.extend(self.look(&kept, id, String::new())?);
        }
        Ok(looks)
    }

    /// The server's time zone.
    pub(crate) fn zone(&self) -> &TimeZone {
        &self.zone
    }

    /// What it takes to look at the camera's video, when that is asked for. `asked`: the question, as text.
    fn look(&self, kept: &Kept, camera: &Id, asked: String) -> Result<Option<Look>> {
        let Some(detector) = &kept.detector else {
            return Ok(None);
        };
        // An unknown camera is told by the change's own checks.
        let Some(camera) = kept.cameras.iter().find(|c| &c.id == camera) else {
            return Ok(None);
        };
        let mut videos = Vec::new();
        for profile in kept.plan.profiles.iter().filter(|p| p.camera == camera.id) {
            let video = KeptVideo::of(&kept.plan, profile, self.settings.segment_seconds)?;
            videos.extend(video.map(|v| (profile.kind, v)));
        }
        let saved = Settings::of(camera);
        Ok(Some(Look {
            same: serde_json::to_string(&(asked, saved, &detector.model, detector.compute))?,
            checks: self.checks.clone(),
            camera: camera.clone(),
            videos,
            detector: detector.clone(),
        }))
    }
}

/// What a look at a camera's video needs of the configuration.
#[derive(Clone)]
pub(crate) struct Look {
    /// Everything the answer depends on.
    same: String,
    checks: Checks,
    camera: CameraAnalysis,
    /// Where each stream is kept.
    videos: Vec<(StreamKind, KeptVideo)>,
    detector: sw_api::DetectorSetting,
}

/// What a look changes on its second side.
enum With {
    Confidence { min: f64, strong: f64 },
    Masks(Vec<Item<Mask>>),
    Model(String),
}

/// Why a day can't be looked at again.
fn not_looked(reason: &'static str, message: &str) -> Error {
    Error::Invalid {
        reason,
        message: message.into(),
        field: None,
    }
}

impl Look {
    /// The camera.
    pub(crate) fn camera(&self) -> &Id {
        &self.camera.id
    }

    /// Its picture's width over its height, 16:9 when `None`.
    pub(crate) fn aspect(&self) -> Option<f32> {
        let aspect = self.camera.aspect;
        aspect.map(|a| analysis_config::aspect_value(Some(a)))
    }

    /// Where models run.
    pub(crate) fn compute(&self) -> sw_api::Compute {
        self.detector.compute
    }

    /// Where each of its streams is kept.
    pub(crate) fn videos(&self) -> &[(StreamKind, KeptVideo)] {
        &self.videos
    }

    /// The model the cameras run on, or would.
    pub(crate) fn model(&self) -> Option<String> {
        let equipment = self.checks.equipment();
        equipment
            .running()
            .or_else(|| self.detector.model.clone())
            .or_else(|| equipment.default_model(self.detector.compute))
    }

    /// The stream to look at for `day` and what is kept of it, its warm-up included. Kept all the time or only around
    /// events, whichever has more of the day; the small one when they are alike, which is quicker to read. One that can't
    /// be read now has none.
    pub(crate) fn video(&self, day: Span) -> Option<(StreamKind, KeptVideo, Vec<Span>)> {
        let of = |(kind, video): &(StreamKind, KeptVideo)| {
            let kept = video.stretches(day.0 - video::WARM_US, day.1).ok()?;
            Some((video::length(&kept, day), *kind, video.clone(), kept))
        };
        let found = self.videos.iter().filter_map(of);
        found
            .max_by_key(|(us, kind, ..)| (*us, *kind == StreamKind::Sub))
            .filter(|(us, ..)| *us > 0)
            .map(|(_, kind, video, kept)| (kind, video, kept))
    }

    /// The settings to look at stream `kind` with.
    fn config(
        &self,
        kind: StreamKind,
        mut camera: CameraAnalysis,
        overrides: &Overrides,
    ) -> Result<CameraConfig> {
        camera.osd = self.checks.equipment().overlays(camera.id.as_str(), kind);
        camera.tiles = 0;
        let mut config = camera_config(&camera, overrides).map_err(|_| Error::Unavailable)?;
        // Neither stills nor things left behind are asked about.
        config.preview = None;
        config.left_zones.clear();
        Ok(config)
    }

    /// The settings as saved, for stream `kind`.
    pub(crate) fn saved(&self, kind: StreamKind) -> Result<CameraConfig> {
        self.config(kind, self.camera.clone(), &Overrides::default())
    }

    /// The plan of a look at `when` with `with` on its second side: at the whole day, or at `events`. It lists events of
    /// one sort, with only `motion` or not, and `stored` are the day's of that sort, which have their pictures.
    fn plan(
        &self,
        when: &When,
        with: With,
        events: Option<&[Span]>,
        motion: bool,
        stored: Vec<Span>,
    ) -> Result<Plan> {
        let day = (when.from, when.to);
        let Some((kind, video, kept)) = self.video(day) else {
            return Err(not_looked("no_video", "No video was kept of that day."));
        };
        let model = self
            .model()
            .ok_or_else(|| not_looked("no_model", "There is no detector model to look with."))?;
        let mut camera = self.camera.clone();
        let no_close_up = camera.tiles > 0;
        let config = |camera: &CameraAnalysis, overrides: &Overrides| {
            self.config(kind, camera.clone(), overrides)
        };
        let saved = config(&camera, &Overrides::default())?;
        let (changed, other) = match with {
            With::Confidence { min, strong } => {
                let overrides = Overrides {
                    min_confidence: Some(min),
                    strong_confidence: Some(strong),
                    ..Overrides::default()
                };
                (config(&camera, &overrides)?, model.clone())
            }
            With::Masks(masks) => {
                camera.masks = masks;
                (config(&camera, &Overrides::default())?, model.clone())
            }
            With::Model(other) => (saved.clone(), other),
        };
        Ok(Plan {
            camera: camera.id.as_str().to_owned(),
            aspect: self.aspect(),
            stretches: match events {
                Some(events) => video::stretches(events, &kept),
                None => vec![(day.0 - video::WARM_US, day.1)],
            },
            whole_day: events.is_none(),
            video,
            day,
            kept,
            sides: [(saved, model), (changed, other)],
            compute: self.detector.compute,
            motion,
            stored,
            no_close_up,
        })
    }
}

/// Queues the look `plan` is of, and makes its answer as it stands the trial's.
fn look_at(
    checks: &Checks,
    plan: Plan,
    judge: impl Fn(&Plan, &Seen) -> Result<(TrialResult, Unanswered)> + Send + Sync + 'static,
) -> Result<TrialResult> {
    let job = checks.add(plan, Box::new(judge))?;
    // Nobody could find it to end it.
    let now =
        sw_serve::VideoCheck::now(&*job).inspect_err(|_| sw_serve::VideoCheck::cancel(&*job))?;
    Ok(TrialResult {
        trial: now.trial.clone(),
        events: vec![],
        check: Some(job),
    })
}

/// A day's events of one sort, from the two looks at its video.
fn looked_at(
    seen: &Seen,
    plan: &Plan,
    camera: &Id,
    when: &When,
    live: &[(Uuid, bool, Span)],
    motion: bool,
) -> Vec<Tried> {
    let (ids, spans): (Vec<Uuid>, Vec<Span>) = live
        .iter()
        .filter(|(_, m, _)| *m == motion)
        .map(|(id, _, span)| (*id, *span))
        .unzip();
    let slack = if motion {
        MOTION_SLACK_US
    } else {
        OBJECT_SLACK_US
    };
    let [before, after] = &seen.found;
    video::compare(before, after, motion, &spans, seen.settled_us(plan, slack))
        .into_iter()
        .filter(|(found, _)| when.has(found.start_us))
        .map(|(found, change)| {
            let at = (found.start_us, found.end_us);
            let stored = video::closest(spans.iter().copied(), at).map(|n| ids[n]);
            Tried {
                verdict: match change {
                    Change::Stays => TrialVerdict::Stays,
                    Change::Goes => TrialVerdict::Goes,
                    Change::New => TrialVerdict::New,
                },
                at_us: found.start_us,
                end_us: found.end_us,
                camera: camera.clone(),
                classes: found.classes.clone(),
                stored,
                picture: Some(found.id)
                    .filter(|id| stored.is_none() && seen.pictures.contains_key(id)),
            }
        })
        .collect()
}

/// The events the tracks can't tell about, from the looks at their video: `events` with the verdicts of those marked in
/// `asked` that were looked at put right. Before that they stay as they were; where the look can't tell either they might go.
fn put_right(
    events: &[Tried],
    asked: &[bool],
    motion: bool,
    plan: &Plan,
    seen: &Seen,
) -> (Vec<Tried>, Unanswered) {
    let mut events = events.to_vec();
    let mut unanswered = Unanswered::default();
    let [before, after] = &seen.found;
    for (e, _) in events.iter_mut().zip(asked).filter(|(_, asked)| **asked) {
        let at = (e.at_us, e.end_us);
        let within = |s: &Span| s.0 <= at.0 && at.1 <= s.1;
        let answer = match plan.stretches.iter().position(within) {
            Some(n) if n >= seen.done => continue,
            Some(_) => video::answer(at, motion, &seen.looked, before, after),
            None => video::Answer::NoVideo,
        };
        e.verdict = match answer {
            video::Answer::Stays => TrialVerdict::Stays,
            video::Answer::Goes => TrialVerdict::Goes,
            video::Answer::NoVideo => {
                unanswered.no_video += 1;
                TrialVerdict::Unsure
            }
            video::Answer::NotFound => {
                unanswered.not_found += 1;
                TrialVerdict::Unsure
            }
        };
    }
    (events, unanswered)
}

/// The stored events of a day: which, whether only motion, and when.
fn stored_spans(day: &Day) -> Vec<(Uuid, bool, Span)> {
    day.stored
        .iter()
        .filter(|i| i.kind == "object" || i.kind == "motion")
        .map(|i| {
            let span = (i.activity_start_us, i.activity_end_us);
            (i.uuid, i.kind == "motion", span)
        })
        .collect()
}

fn only_spans(stored: &[(Uuid, bool, Span)], motion: bool) -> Vec<Span> {
    let of = stored.iter().filter(|(_, m, _)| *m == motion);
    of.map(|(_, _, span)| *span).collect()
}

/// A trial of another model: nothing but the day's video can tell.
fn model_trial(
    kept: &Kept,
    when: When,
    new: &TrialModel,
    look: Option<Look>,
) -> Result<(String, TrialWork)> {
    let camera = Saved::of(kept.camera(&new.camera_id)?)?;
    let Some(look) = look else {
        return Err(needs_video("model"));
    };
    let about = format!("model {}", camera.id.as_str());
    let model = new.model.clone();
    let work = move |reader: &StoreReader, trial: Id| {
        look.checks
            .equipment()
            .detector(&model, look.detector.compute)
            .map_err(|_| Error::Detail {
                code: "invalid_value",
                message: "That model isn’t installed.".into(),
                field: Some("change.model.model".into()),
            })?;
        let past = Past::read(reader, &camera, &when)?;
        whole_day(
            &look,
            trial,
            when,
            past,
            &camera.id,
            With::Model(model),
            None,
        )
    };
    Ok((about, Box::new(work)))
}

/// What a mask's trial has beside its counts.
struct OfMask {
    counted: TrialCounts,
    dots: Vec<TrialDot>,
}

/// The trial that looks at all of the day's video.
fn whole_day(
    look: &Look,
    trial: Id,
    when: When,
    past: Past,
    camera: &Id,
    with: With,
    mask: Option<OfMask>,
) -> Result<TrialResult> {
    let stored = stored_spans(&past.day);
    let counted = mask.as_ref().map_or(TrialCounts::Events, |m| m.counted);
    let motion = counted == TrialCounts::Motion;
    let plan = look.plan(&when, with, None, motion, only_spans(&stored, motion))?;
    let (camera, oldest, gaps) = (camera.clone(), past.oldest, past.gaps);
    look_at(&look.checks, plan, move |plan, seen| {
        let of = |motion| looked_at(seen, plan, &camera, &when, &stored, motion);
        let mut result = Answer {
            id: trial.clone(),
            when: &when,
            camera_ids: vec![camera.clone()],
            counted,
            compared: true,
            oldest,
            gaps: gaps.clone(),
            events: of(motion),
        }
        .result()?;
        if let Some(mask) = &mask {
            result.trial.also = Some(also(!motion, &of(!motion))?);
            result.trial.dots.clone_from(&mask.dots);
        }
        Ok((result, Unanswered::default()))
    })
}

/// A mask's effect on the events it wasn't mainly asked about.
fn also(motion: bool, events: &[Tried]) -> Result<TrialAlso> {
    let of = |v: TrialVerdict| count(events.iter().filter(|e| e.verdict == v).count());
    let new = events.iter().filter(|e| e.verdict == TrialVerdict::New);
    Ok(TrialAlso {
        counted: if motion {
            TrialCounts::Motion
        } else {
            TrialCounts::Events
        },
        before: count(events.len() - new.count())?,
        goes: of(TrialVerdict::Goes)?,
        unsure: of(TrialVerdict::Unsure)?,
        new: of(TrialVerdict::New)?,
    })
}

fn saved_rules(a: &mut Authorized<'_>) -> Result<Vec<Item<NotificationRule>>> {
    all(|cursor| a.resources(ResourceKind::NotificationRule, 200, cursor))
}

/// Every zone or mask of every camera, as the checks of a write take them.
fn existing<T: Clone>(
    cameras: &[CameraAnalysis],
    of: fn(&CameraAnalysis) -> &[Item<T>],
) -> Vec<(Id, T)> {
    cameras
        .iter()
        .flat_map(|c| of(c).iter().map(|i| (i.id.clone(), i.value.clone())))
        .collect()
}

fn zone_trial(
    a: &mut Authorized<'_>,
    kept: &Kept,
    when: When,
    new: &TrialZone,
) -> Result<(String, TrialWork)> {
    let value = PutZone {
        name: stand_in(),
        ..new.value.clone()
    };
    // The outline tried gets an id of its own, so one pass over the day answers for it and for the saved one.
    let tried = Uuid::new_v4();
    let id = new.id.clone();
    let write = id
        .clone()
        .map_or_else(|| tried.to_string().try_into(), Ok)?;
    let zones: Vec<(Id, Zone)> = existing(&kept.cameras, |c| &c.zones);
    sw_control::validate_zone(&write, &value, &zones, &kept.ids)?;
    if id
        .as_ref()
        .is_some_and(|id| !zones.iter().any(|(z, _)| z == id))
    {
        return Err(Error::Rule("not_found"));
    }
    let analysis = kept.camera(&value.camera_id)?;
    let camera = Saved::of(analysis)?;
    let saved = id.as_ref().map(uuid).transpose()?;
    let polygon = outline(&value.polygon)?;
    let mut rules = camera.config.zones.clone();
    rules.push(ZoneRule {
        id: tried,
        polygon: polygon.clone(),
        classes: value.classes.clone(),
    });
    let was = id.as_ref().and_then(|id| {
        let z = analysis.zones.iter().find(|z| &z.id == id)?;
        Some((z.value.polygon.clone(), z.value.classes.clone()))
    });
    // The saved rules that ask about this zone on this camera.
    let asking: Vec<Item<NotificationRule>> = match &id {
        Some(id) => saved_rules(a)?
            .into_iter()
            .filter(|r| {
                r.value.enabled
                    && r.value.zones.contains(id)
                    && (r.value.cameras.is_empty() || r.value.cameras.contains(&camera.id))
            })
            .collect(),
        None => vec![],
    };
    let about = format!("zone {}", id.as_ref().unwrap_or(&camera.id).as_str());
    let modes = a.mode_history()?;
    let unknown = mode_unknown_until(&modes, &when, asking.iter().map(|r| &r.value))?;
    let work = move |reader: &StoreReader, trial: Id| {
        let past = Past::read(reader, &camera, &when)?;
        let how = How {
            zones: Some(rules),
            ..past.as_saved(&camera)
        };
        let events = past.events(&how, Unknown::Passes, &when);
        let mut found = Vec::new();
        let mut dots = Vec::with_capacity(events.len());
        for e in &events {
            let before = saved.is_some_and(|z| e.state.zones.contains(&z));
            let after = e.state.zones.contains(&tried);
            let verdict = match (before, after) {
                (true, true) => Some(TrialVerdict::Stays),
                (true, false) => Some(TrialVerdict::Goes),
                (false, true) => Some(TrialVerdict::New),
                (false, false) => None,
            };
            found.extend(verdict.map(|v| past.tried(&camera.id, e, v)));
            // One in the zone is marked where it was in it.
            let within = after.then_some(&polygon);
            dots.extend(dot(&past.day, e, within, Some(after)));
        }
        let mut counts = Vec::with_capacity(asking.len());
        for rule in &asking {
            let (Some(saved), name) = (saved, rule.value.name.clone()) else {
                continue;
            };
            let sent = |zone: Uuid| -> Result<usize> {
                let mut matched = crate::notify::to_match(rule.id.as_str(), &rule.value)?;
                let mut others = past.day.stored.clone();
                let (saved, zone) = (saved.to_string(), zone.to_string());
                let other = others.iter_mut().map(|o| &mut o.zones);
                for z in std::iter::once(&mut matched.zones).chain(other).flatten() {
                    if *z == saved {
                        z.clone_from(&zone);
                    }
                }
                Ok(sent_by(&matched, &camera, &events, &others, &modes)?.len())
            };
            counts.push(TrialRuleCount {
                id: rule.id.clone(),
                name,
                before: count(sent(saved)?)?,
                after: count(sent(tried)?)?,
            });
        }
        let changed = match (&id, &was) {
            (Some(id), Some((polygon, classes))) => {
                changed(reader, &camera.id, &past, &when, |s| {
                    let z = s.zones.iter().find(|z| &z.id == id)?;
                    Some(&z.polygon == polygon && &z.classes == classes)
                })?
            }
            _ => None,
        };
        let mut result = Answer {
            id: trial,
            when: &when,
            camera_ids: vec![camera.id.clone()],
            counted: TrialCounts::Events,
            compared: id.is_some(),
            oldest: past.oldest,
            gaps: past.gaps,
            events: found,
        }
        .result()?;
        result.trial.rules = counts;
        result.trial.mode_unknown_until_us = unknown;
        result.trial.dots = dots;
        result.trial.changed = changed;
        Ok(result)
    };
    Ok((about, Box::new(work)))
}

fn outline(points: &[Point]) -> Result<Polygon> {
    analysis_config::polygon(points).map_err(|_| Error::Rule("invalid_value"))
}

fn dot(day: &Day, event: &Event, within: Option<&Polygon>, held: Option<bool>) -> Option<TrialDot> {
    let at = place(day, &event.state, within)?;
    Some(TrialDot {
        x: f64::from(at.x),
        y: f64::from(at.y),
        held,
    })
}

/// The dots of `events`, whose places on the picture are `places`: whether each goes under the mask.
fn dots_of(places: &[Option<TrialDot>], events: &[Tried]) -> Vec<TrialDot> {
    let held = |e: &Tried| match e.verdict {
        TrialVerdict::Goes => Some(true),
        TrialVerdict::Unsure => None,
        _ => Some(false),
    };
    let both = places.iter().zip(events);
    both.filter_map(|(at, e)| {
        let mut dot = at.clone()?;
        dot.held = held(e);
        Some(dot)
    })
    .collect()
}

/// Until when it isn't known whether it was Home or Away, if one of `rules` asks: nobody had switched yet. Such a rule is
/// taken as working in both until then. On a server where nobody ever has it is Away, and only a rule for Home alone asks.
fn mode_unknown_until<'r>(
    modes: &ModeHistory,
    when: &When,
    rules: impl IntoIterator<Item = &'r NotificationRule>,
) -> Result<Option<TimeUs>> {
    let switched = modes.known_from().is_some();
    let asks = |rule: &NotificationRule| {
        let modes = rule.modes.as_deref().unwrap_or_default();
        !modes.is_empty() && (switched || modes == [sw_api::HouseMode::Home])
    };
    let until = modes.known_from().unwrap_or(when.to).min(when.to);
    if until <= when.from || !rules.into_iter().any(asks) {
        return Ok(None);
    }
    Ok(Some(TimeUs::try_from(until)?))
}

fn sent_by(
    rule: &sw_rules::Rule,
    camera: &Saved,
    events: &[Event],
    others: &[sw_analysis_store::IncidentRow],
    modes: &ModeHistory,
) -> Result<Vec<Alert>> {
    alerts(
        rule,
        camera.id.as_str(),
        events,
        others,
        camera.motion_notifies,
        |at_us| modes.at(at_us).map(crate::notify::to_mode),
    )
    .map_err(|_| Error::Rule("invalid_value"))
}

fn from_verdict(v: Verdict) -> TrialVerdict {
    match v {
        Verdict::Stays => TrialVerdict::Stays,
        Verdict::Goes => TrialVerdict::Goes,
        Verdict::Unsure => TrialVerdict::Unsure,
    }
}

/// Cells of `now` that `was` doesn't have.
fn added(now: &CellMask, was: &CellMask) -> CellMask {
    let mut out = CellMask::empty(now.cols(), now.rows());
    for row in 0..now.rows() {
        for col in 0..now.cols() {
            out.set(col, row, now.get(col, row) && !was.get(col, row));
        }
    }
    out
}

/// Whether part of what `was` covered isn't covered by `now`.
fn uncovered(was: &[Polygon], now: &[Polygon]) -> bool {
    let (across, down) = GRID;
    let open = (0..down)
        .flat_map(|y| (0..across).map(move |x| (x, y)))
        .map(|(x, y)| sw_geom::Point {
            x: (f32::from(x) + 0.5) / f32::from(across),
            y: (f32::from(y) + 0.5) / f32::from(down),
        })
        .filter(|p| was.iter().any(|m| m.contains(*p)) && !now.iter().any(|m| m.contains(*p)))
        .count();
    open >= UNCOVERED_POINTS
}

fn mask_trial(
    kept: &Kept,
    when: When,
    new: &TrialMask,
    look: Option<Look>,
) -> Result<(String, TrialWork)> {
    let value = PutMask {
        name: stand_in(),
        ..new.value.clone()
    };
    let id = new.id.clone();
    let write: Id = match &id {
        Some(id) => id.clone(),
        None => Uuid::new_v4().to_string().try_into()?,
    };
    let masks: Vec<(Id, Mask)> = existing(&kept.cameras, |c| &c.masks);
    sw_control::validate_mask(&write, &value, &masks, &kept.ids)?;
    if id.is_some() && !masks.iter().any(|(m, _)| m == &write) {
        return Err(Error::Rule("not_found"));
    }
    let analysis = kept.camera(&value.camera_id)?;
    let camera = Saved::of(analysis)?;
    let was = analysis.masks.iter().find(|m| m.id == write);
    let was = was.map(|m| (m.value.polygon.clone(), m.value.applies_to));
    // Every mask of the camera, by what it hides, before and with the change.
    let hides = |masks: &[(Id, Vec<Point>, MaskAppliesTo)], detection: bool| {
        masks
            .iter()
            .filter(|m| !detection || m.2 == MaskAppliesTo::MotionAndDetection)
            .map(|m| outline(&m.1))
            .collect::<Result<Vec<_>>>()
    };
    let before: Vec<_> = analysis
        .masks
        .iter()
        .map(|m| (m.id.clone(), m.value.polygon.clone(), m.value.applies_to))
        .collect();
    let mut after = before.clone();
    after.retain(|m| m.0 != write);
    after.push((write.clone(), value.polygon.clone(), value.applies_to));
    // The camera's masks as they would be saved, for a look at the video.
    let mut masks = analysis.masks.clone();
    masks.retain(|m| m.id != write);
    masks.push(Item {
        id: write,
        version: 1.try_into()?,
        value: Mask {
            camera_id: value.camera_id.clone(),
            name: value.name.clone(),
            polygon: value.polygon.clone(),
            applies_to: value.applies_to,
        },
    });
    let detection_masks = hides(&after, true)?;
    let motion_masks = hides(&after, false)?;
    let open = uncovered(&hides(&before, true)?, &detection_masks)
        || uncovered(&hides(&before, false)?, &motion_masks);
    let overlays = analysis_config::overlay_rects(analysis);
    let hidden = added(
        &sw_motion::build_mask(&motion_masks, &overlays),
        &camera.config.motion_mask,
    );
    let motion_only = value.applies_to == MaskAppliesTo::Motion;
    let about = format!("mask {}", id.as_ref().unwrap_or(&camera.id).as_str());
    let work = move |reader: &StoreReader, trial: Id| {
        let past = Past::read(reader, &camera, &when)?;
        let saved = past.as_saved(&camera);
        let how = How {
            masks: detection_masks,
            less_movement: hidden.count() > 0,
            ..saved.clone()
        };
        let events = past.events(&saved, Unknown::Passes, &when);
        let with = |unknown| regroup(&past.day, &how, unknown);
        // A mask that hides nothing more, neither movement nor anything seen that day, takes nothing away.
        let hides_more = how.less_movement || past.day.hides_more(&how.masks, &saved.masks);
        let verdicts = if hides_more {
            verdicts(&events, &with(Unknown::Passes), &with(Unknown::Fails))
        } else {
            vec![Verdict::Stays; events.len()]
        };
        let recognised: Vec<Tried> = events
            .iter()
            .zip(&verdicts)
            .map(|(e, v)| past.tried(&camera.id, e, from_verdict(*v)))
            .collect();
        let motion: Vec<Tried> = past
            .day
            .stored
            .iter()
            .filter(|i| i.kind == "motion")
            .map(|i| {
                let squares = i
                    .motion_grid
                    .as_deref()
                    .and_then(|g| CellMask::from_bytes(SQUARES.0, SQUARES.1, g).ok());
                let verdict = match squares {
                    Some(squares) => motion_under(&squares, &hidden),
                    None if hidden.count() == 0 => Verdict::Stays,
                    None => Verdict::Unsure,
                };
                Tried {
                    verdict: from_verdict(verdict),
                    at_us: i.activity_start_us,
                    end_us: i.activity_end_us,
                    camera: camera.id.clone(),
                    classes: vec![],
                    stored: Some(i.uuid),
                    picture: None,
                }
            })
            .collect();
        // Where the recognised things stood says nothing about a mask that only hides motion.
        let places: Vec<Option<TrialDot>> = events
            .iter()
            .filter(|_| !motion_only)
            .map(|e| dot(&past.day, e, None, None))
            .collect();
        let changed = match &was {
            Some((polygon, applies_to)) => changed(reader, &camera.id, &past, &when, |s| {
                let m = s.masks.iter().find(|m| Some(&m.id) == id.as_ref())?;
                Some(&m.polygon == polygon && &m.applies_to == applies_to)
            })?,
            None => None,
        };
        let (main, other) = if motion_only {
            (
                (TrialCounts::Motion, motion),
                (TrialCounts::Events, recognised),
            )
        } else {
            (
                (TrialCounts::Events, recognised),
                (TrialCounts::Motion, motion),
            )
        };
        if let (Some(look), true) = (&look, open) {
            // What a smaller mask opens can only be seen in the video.
            let mask = OfMask {
                counted: main.0,
                dots: dots_of(&places, &main.1),
            };
            let with = With::Masks(masks);
            return whole_day(look, trial, when, past, &camera.id, with, Some(mask));
        }
        let also = also(!motion_only, &other.1)?;
        // That an event stays under a mask can't be told for certain from its tracks: one of six went after all. Where
        // something only moved it can, from where that was.
        let asked: Vec<bool> = main
            .1
            .iter()
            .map(|e| match e.verdict {
                TrialVerdict::Stays => hides_more && !motion_only,
                verdict => verdict == TrialVerdict::Unsure,
            })
            .collect();
        let answer = Answer {
            id: trial,
            when: &when,
            camera_ids: vec![camera.id.clone()],
            counted: main.0,
            compared: true,
            oldest: past.oldest,
            gaps: past.gaps,
            events: main.1,
        };
        let finish = move |answer: Answer<'_>, looked: bool| {
            let dots = dots_of(&places, &answer.events);
            let mut result = answer.result()?;
            result.trial.also = Some(also);
            result.trial.dots = dots;
            result.trial.changed = changed;
            result.trial.uncovered = open;
            let stays = result
                .events
                .iter()
                .any(|e| e.verdict == TrialVerdict::Stays);
            result.trial.stays_unsure = hides_more && !motion_only && !looked && stays;
            Ok::<_, Error>(result)
        };
        let Some(look) = &look else {
            return finish(answer, false);
        };
        around(look, answer, With::Masks(masks), asked, finish)
    };
    Ok((about, Box::new(work)))
}

/// The trial that looks at the video around the events marked in `asked`, the ones the tracks can't tell about. `finish`
/// makes the answer, and is told whether all of that has been looked at.
fn around(
    look: &Look,
    answer: Answer<'_>,
    with: With,
    asked: Vec<bool>,
    finish: impl Fn(Answer<'_>, bool) -> Result<TrialResult> + Send + Sync + 'static,
) -> Result<TrialResult> {
    let of_asked = answer
        .events
        .iter()
        .zip(&asked)
        .filter(|(_, asked)| **asked);
    let spans: Vec<Span> = of_asked.map(|(e, _)| (e.at_us, e.end_us)).collect();
    let when = answer.when.clone();
    let motion = answer.counted == TrialCounts::Motion;
    let plan = look.plan(&when, with, Some(&spans), motion, vec![])?;
    let Answer {
        id,
        camera_ids,
        counted,
        compared,
        oldest,
        gaps,
        events,
        ..
    } = answer;
    look_at(&look.checks, plan, move |plan, seen| {
        let (events, unanswered) = put_right(&events, &asked, motion, plan, seen);
        let answer = Answer {
            id: id.clone(),
            when: &when,
            camera_ids: camera_ids.clone(),
            counted,
            compared,
            oldest,
            gaps: gaps.clone(),
            events,
        };
        let result = finish(answer, seen.done >= plan.stretches.len())?;
        Ok((result, unanswered))
    })
}

/// A confidence lower than what was in force or another model, which only the day's video can answer for.
fn needs_video(field: &str) -> Error {
    Error::Invalid {
        reason: "needs_video",
        message: "What this would have found isn’t in what was kept of that day: only its video can tell.".into(),
        field: Some(field.into()),
    }
}

fn confidence_trial(
    kept: &Kept,
    when: When,
    new: &TrialConfidence,
    look: Option<Look>,
) -> Result<(String, TrialWork)> {
    let mut values = BTreeMap::new();
    for (key, value) in [
        ("min_confidence", new.min_confidence),
        ("strong_confidence", new.strong_confidence),
    ] {
        if let Some(value) = value {
            values.insert(key.to_owned(), serde_json::json!(value));
        }
    }
    if values.is_empty() {
        return Err(Error::Rule("malformed"));
    }
    let camera = Saved::of(kept.camera(&new.camera_id)?)?;
    let was = &kept.camera(&new.camera_id)?.values;
    let (was_min, was_strong) = (was.min_confidence, was.strong_confidence);
    let min = new.min_confidence.unwrap_or(was_min);
    let strong = new.strong_confidence.unwrap_or(was_strong);
    // Checked together, as saving checks what the camera ends up with.
    values.insert("min_confidence".into(), serde_json::json!(min));
    values.insert("strong_confidence".into(), serde_json::json!(strong));
    sw_control::validate_camera_analysis(&values)?;
    for (new, was, field) in [
        (min, was_min, "min_confidence"),
        (strong, was_strong, "strong_confidence"),
    ] {
        if new < was && look.is_none() {
            return Err(needs_video(field));
        }
    }
    let lower = min < was_min || strong < was_strong;
    let about = format!("confidence {}", camera.id.as_str());
    let work = move |reader: &StoreReader, trial: Id| {
        let past = Past::read(reader, &camera, &when)?;
        // Lowered since that day, or during it: what is between isn't in what was kept either.
        let higher = |new: f64, was: f64, then: fn(&Settings) -> f64| {
            new != was && past.settings.iter().any(|(_, s)| new < then(s))
        };
        let fields = [
            ("min_confidence", higher(min, was_min, |s| s.min_confidence)),
            (
                "strong_confidence",
                higher(strong, was_strong, |s| s.strong_confidence),
            ),
        ];
        let not_kept = fields.iter().find(|(_, lower)| *lower);
        let with = With::Confidence { min, strong };
        match (&look, not_kept) {
            (Some(look), field) if lower || field.is_some() => {
                return whole_day(look, trial, when, past, &camera.id, with, None);
            }
            (None, Some((field, _))) => return Err(needs_video(field)),
            _ => {}
        }
        let saved = past.as_saved(&camera);
        let mut how = saved.clone();
        past.raise(&mut how, min as f32, strong as f32);
        let events = past.events(&saved, Unknown::Passes, &when);
        let passes = |unknown| regroup(&past.day, &how, unknown);
        // With nothing raised there is nothing the store could leave open.
        let same = min == was_min && strong == was_strong;
        let verdicts = if same {
            vec![Verdict::Stays; events.len()]
        } else {
            verdicts(&events, &passes(Unknown::Passes), &passes(Unknown::Fails))
        };
        let changed = changed(reader, &camera.id, &past, &when, |s| {
            Some(s.min_confidence == was_min && s.strong_confidence == was_strong)
        })?;
        let answer = Answer {
            id: trial,
            when: &when,
            camera_ids: vec![camera.id.clone()],
            counted: TrialCounts::Events,
            compared: true,
            oldest: past.oldest,
            events: events
                .iter()
                .zip(verdicts)
                .map(|(e, v)| past.tried(&camera.id, e, from_verdict(v)))
                .collect(),
            gaps: past.gaps,
        };
        let finish = move |answer: Answer<'_>, _looked: bool| {
            let mut result = answer.result()?;
            result.trial.changed = changed;
            Ok::<_, Error>(result)
        };
        let Some(look) = &look else {
            return finish(answer, false);
        };
        let unsure = |e: &Tried| e.verdict == TrialVerdict::Unsure;
        let asked = answer.events.iter().map(unsure).collect();
        around(look, answer, with, asked, finish)
    };
    Ok((about, Box::new(work)))
}

fn rule_trial(
    a: &mut Authorized<'_>,
    kept: &Kept,
    when: When,
    new: &TrialRule,
) -> Result<(String, TrialWork)> {
    a.check_rule(&new.value)?;
    let saved = match &new.id {
        Some(id) => Some(
            saved_rules(a)?
                .into_iter()
                .find(|r| &r.id == id)
                .ok_or(Error::Rule("not_found"))?
                .value,
        ),
        None => None,
    };
    // Tried as if on: what it would send is the question, not whether it is on.
    let on = |rule: &NotificationRule| {
        let mut rule = crate::notify::to_match("tried", rule)?;
        rule.enabled = true;
        Ok::<_, Error>(rule)
    };
    let modes = a.mode_history()?;
    let mut tried = new.value.clone();
    if tried.modes.is_none() {
        // As saving it would: without them the rule keeps its own.
        tried.modes = saved.as_ref().and_then(|saved| saved.modes.clone());
    }
    let unknown = mode_unknown_until(&modes, &when, saved.iter().chain([&tried]))?;
    let after = on(&tried)?;
    let before = saved.as_ref().map(on).transpose()?;
    let names = |rule: &sw_rules::Rule, id: &Id| {
        rule.cameras.is_empty() || rule.cameras.iter().any(|c| c == id.as_str())
    };
    let cameras = kept
        .cameras
        .iter()
        .filter(|c| names(&after, &c.id) || before.as_ref().is_some_and(|b| names(b, &c.id)))
        .map(Saved::of)
        .collect::<Result<Vec<_>>>()?;
    let about = format!("rule {}", new.id.as_ref().map_or("new", Id::as_str));
    let work = move |reader: &StoreReader, trial: Id| {
        let (mut found, mut gaps, mut oldest) = (Vec::new(), Vec::new(), None::<Us>);
        for camera in &cameras {
            let past = Past::read(reader, camera, &when)?;
            let how = How {
                zones: Some(camera.config.zones.clone()),
                ..past.as_saved(camera)
            };
            let events = past.events(&how, Unknown::Passes, &when);
            let sent = |rule: &sw_rules::Rule| -> Result<BTreeMap<Uuid, Us>> {
                Ok(sent_by(rule, camera, &events, &past.day.stored, &modes)?
                    .into_iter()
                    .map(|a| (a.event, a.at_us))
                    .collect())
            };
            let now = sent(&after)?;
            let was = before.as_ref().map(sent).transpose()?.unwrap_or_default();
            let every: BTreeSet<Uuid> = now.keys().chain(was.keys()).copied().collect();
            for id in every {
                let (verdict, at_us) = match (was.get(&id), now.get(&id)) {
                    (Some(_), Some(at)) => (TrialVerdict::Stays, *at),
                    (None, Some(at)) => (TrialVerdict::New, *at),
                    (Some(at), None) => (TrialVerdict::Goes, *at),
                    (None, None) => continue,
                };
                let event = events.iter().find(|e| e.state.id == id);
                let stored = past.day.stored.iter().find(|s| s.uuid == id);
                found.push(Tried {
                    verdict,
                    at_us,
                    end_us: at_us,
                    picture: None,
                    camera: camera.id.clone(),
                    classes: match (event, stored) {
                        (Some(e), _) => e.state.classes.clone(),
                        (_, Some(s)) => s.classes.iter().map(|c| c.0).collect(),
                        _ => vec![],
                    },
                    stored: match event {
                        Some(e) => past.day.stored_as(&e.state),
                        None => stored.map(|s| s.uuid),
                    },
                });
            }
            oldest = oldest.into_iter().chain(past.oldest).min();
            gaps.extend(past.gaps);
        }
        let mut result = Answer {
            id: trial,
            when: &when,
            camera_ids: cameras.iter().map(|c| c.id.clone()).collect(),
            counted: TrialCounts::Alerts,
            compared: before.is_some(),
            oldest,
            gaps,
            events: found,
        }
        .result()?;
        result.trial.mode_unknown_until_us = unknown;
        Ok(result)
    };
    Ok((about, Box::new(work)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_before_the_first_switch_is_said_not_to_be_known_for_a_rule_that_asks() {
        let when = When {
            day: "2026-12-01".into(),
            from: 100,
            to: 200,
            zone: TimeZone::UTC,
        };
        let rule = |modes: serde_json::Value| -> NotificationRule {
            serde_json::from_value(serde_json::json!({
                "name": "Rule", "enabled": true, "channel_ids": [], "cooldown_us": 0, "modes": modes,
            }))
            .unwrap()
        };
        let away = rule(serde_json::json!(["away"]));
        let until = |switched: Option<Us>, rule: &NotificationRule| {
            let modes = ModeHistory::new(switched.map(|at| (at, at, sw_api::HouseMode::Away)));
            mode_unknown_until(&modes, &when, [rule])
                .unwrap()
                .map(i64::from)
        };
        assert_eq!(until(None, &away), None, "nobody has switched: Away");
        let home = rule(serde_json::json!(["home"]));
        assert_eq!(until(None, &home), Some(200), "it never was, for sure");
        assert_eq!(until(Some(500), &away), Some(200), "only later");
        assert_eq!(until(Some(150), &away), Some(150), "during the day");
        assert_eq!(until(Some(50), &away), None, "before the day");
        assert_eq!(until(None, &rule(serde_json::json!([]))), None, "always");
    }

    #[test]
    fn what_was_said_to_stay_is_put_right_too_and_might_go_without_video() {
        const SEC: Us = 1_000_000;
        let events: Vec<Tried> = [100, 200, 300, 700]
            .map(|at| Tried {
                verdict: TrialVerdict::Stays,
                at_us: at * SEC,
                end_us: (at + 10) * SEC,
                camera: "00000000-0000-4000-8000-0000000000c1"
                    .to_owned()
                    .try_into()
                    .unwrap(),
                classes: vec![1],
                stored: None,
                picture: None,
            })
            .to_vec();
        let found = |at: Us| video::Found {
            id: Uuid::new_v4(),
            motion: false,
            start_us: at * SEC,
            end_us: (at + 10) * SEC,
            classes: vec![1],
        };
        let around = |at: Us| ((at - 20) * SEC, (at + 15) * SEC);
        let plan =
            crate::checks::tests::plan(vec![around(100), around(200), around(700)], false, vec![]);
        let seen = Seen {
            found: [vec![found(100), found(200)], vec![found(100)]],
            looked: vec![around(100), around(200)],
            done: 2,
            ..Seen::default()
        };
        let (told, unanswered) = put_right(&events, &[true; 4], false, &plan, &seen);
        let verdicts: Vec<_> = told.iter().map(|e| e.verdict).collect();
        use TrialVerdict::{Goes, Stays, Unsure};
        // The third has no video, and the last isn't looked at yet.
        assert_eq!(verdicts, [Stays, Goes, Unsure, Stays]);
        assert_eq!((unanswered.no_video, unanswered.not_found), (1, 0));
    }
}
