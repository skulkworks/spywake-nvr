//! The alerts a rule would have sent.

use sw_analysis_store::IncidentRow;
use sw_geom::{ClassCode, Us};
use sw_incident::IncidentState;
use sw_rules::{HouseMode, IncidentNotice, Matcher, NoticePhase, Rule, RuleError};
use uuid::Uuid;

use crate::group::Event;

/// How long after an event opened its start is told at the latest: what is known of it by then is what a rule without a
/// zone is asked about. (Live it is told with the event's first picture, when that is stored sooner.)
const START_WAIT_US: Us = 2_000_000;

/// An alert a rule would have sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alert {
    /// The event it is about: an [`Event`]'s id, or a stored event's of another kind.
    pub event: Uuid,
    /// The moment it is about: the event's start, or when the zone was reached.
    pub at_us: Us,
}

/// One notice, with when it would have been given.
struct Given {
    given_us: Us,
    notice: IncidentNotice,
}

/// The alerts `rule` would have sent for one camera: for its object events `events`, and for its stored events of the other
/// kinds in `others`, which a change of zones doesn't touch. `motion`: whether the camera's plain motion is told at all. The
/// wait between alerts starts from nothing at the first event. `mode` tells whether it was Home or Away at a moment, or
/// `None` for one that isn't known, when a rule works whichever it asks for.
pub fn alerts(
    rule: &Rule,
    camera: &str,
    events: &[Event],
    others: &[IncidentRow],
    motion: bool,
    mode: impl Fn(Us) -> Option<HouseMode>,
) -> Result<Vec<Alert>, RuleError> {
    let mut given = Vec::new();
    for e in events {
        given.extend(object(camera, e));
    }
    for row in others {
        if row.kind == "object" || (row.kind == "motion" && !motion) {
            continue;
        }
        // Told once it is over: its start and end go together.
        let given_us = row.activity_end_us;
        let mut notice = blank(camera, row.uuid, &row.kind);
        notice.zone_ids = row.zones.clone();
        notice.start_us = row.start_us;
        notice.activity_start_us = row.activity_start_us;
        given.push(Given { given_us, notice });
    }
    given.sort_by_key(|g| g.given_us);
    let mut matcher = Matcher::new(vec![rule.clone()])?;
    Ok(given
        .into_iter()
        .filter(|g| {
            let mode = mode(g.notice.moment_us());
            !matcher.matches_in(&g.notice, mode).is_empty()
        })
        .map(|g| Alert {
            event: g.notice.incident,
            at_us: g.notice.moment_us(),
        })
        .collect())
}

fn blank(camera: &str, incident: Uuid, kind: &str) -> IncidentNotice {
    IncidentNotice {
        phase: NoticePhase::Start,
        incident,
        kind: kind.to_owned(),
        camera_id: camera.to_owned(),
        camera_name: String::new(),
        classes: Vec::new(),
        class_names: Vec::new(),
        zone_ids: Vec::new(),
        zone_names: Vec::new(),
        entered: Vec::new(),
        reached_us: None,
        start_us: 0,
        activity_start_us: 0,
        end_us: None,
        snapshot: None,
        with_person: None,
    }
}

/// An object event's start, and a notice each time a zone was reached after it.
fn object(camera: &str, event: &Event) -> Vec<Given> {
    let Some(&(opened, _)) = event.history.first() else {
        return Vec::new();
    };
    let named = |entered: &[(ClassCode, Uuid)]| {
        entered
            .iter()
            .map(|(class, zone)| (*class, zone.hyphenated().to_string()))
            .collect::<Vec<_>>()
    };
    let notice = |state: &IncidentState, entered: &[(ClassCode, Uuid)]| {
        let mut n = blank(camera, state.id, "object");
        n.classes = state.classes.clone();
        n.zone_ids = named(entered).into_iter().map(|e| e.1).collect();
        n.entered = named(entered);
        n.start_us = state.start_us;
        n.activity_start_us = state.activity_start_us;
        n
    };
    let start_us = opened + START_WAIT_US;
    let split = event.history.partition_point(|(at, _)| *at <= start_us);
    let Some((_, first)) = split.checked_sub(1).and_then(|n| event.history.get(n)) else {
        return Vec::new();
    };
    let mut out = vec![Given {
        given_us: start_us,
        notice: notice(first, &first.entered),
    }];
    let mut told = first.entered.clone();
    for (at, state) in &event.history[split..] {
        let new = state.entered_since(&told);
        if new.is_empty() {
            continue;
        }
        told = state.entered.clone();
        let mut n = notice(state, &new);
        n.phase = NoticePhase::Reached;
        n.reached_us = Some(*at);
        out.push(Given {
            given_us: *at,
            notice: n,
        });
    }
    out
}
