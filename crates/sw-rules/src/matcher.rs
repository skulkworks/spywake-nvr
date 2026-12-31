//! Stateful incident-notice matcher with compiled schedules, per-camera cooldowns, and open-incident tracking.

use std::collections::{HashMap, HashSet};

use sw_geom::Us;
use sw_schedule::CompiledSchedule;
use uuid::Uuid;

use crate::types::{HouseMode, IncidentNotice, NoticePhase, Rule, RuleError};

#[derive(Debug)]
struct CompiledRule {
    rule: Rule,
    schedule: Option<CompiledSchedule>,
}

/// Matches [`IncidentNotice`] values against compiled [`Rule`]s while tracking cooldowns and open incidents.
///
/// The open-incident state for an incident is held from its [`NoticePhase::Start`] until
/// its [`NoticePhase::End`]. The caller is expected to send exactly one `End` for every
/// `Start`; an incident that never ends stays held until [`Matcher::set_rules`] removes
/// the rule.
#[derive(Debug)]
pub struct Matcher {
    rules: Vec<CompiledRule>,
    /// Latest matched [`IncidentNotice::moment_us`] per `(rule_id, camera_id)`.
    last_sent: HashMap<String, HashMap<String, Us>>,
    /// Currently open incident IDs per `rule_id`.
    open_incidents: HashMap<String, HashSet<Uuid>>,
}

fn compile_rules(rules: Vec<Rule>) -> Result<Vec<CompiledRule>, RuleError> {
    let mut compiled = Vec::with_capacity(rules.len());
    for rule in rules {
        if rule.cooldown_us < 0 {
            return Err(RuleError::Cooldown(rule.id));
        }
        let schedule = match &rule.schedule {
            Some(sched) => {
                Some(
                    CompiledSchedule::new(sched).map_err(|error| RuleError::Schedule {
                        rule: rule.id.clone(),
                        error,
                    })?,
                )
            }
            None => None,
        };
        compiled.push(CompiledRule { rule, schedule });
    }
    Ok(compiled)
}

impl Matcher {
    /// Compiles and validates `rules` into a new [`Matcher`].
    ///
    /// Every rule is validated regardless of [`Rule::enabled`]; negative cooldowns are
    /// checked before schedule compilation. Rule IDs are expected to be unique; if
    /// duplicate IDs are provided, they share cooldown and open-incident state keyed by ID.
    pub fn new(rules: Vec<Rule>) -> Result<Matcher, RuleError> {
        let compiled = compile_rules(rules)?;
        Ok(Matcher {
            rules: compiled,
            last_sent: HashMap::new(),
            open_incidents: HashMap::new(),
        })
    }

    /// Replaces the rules; cooldown and open-incident state is kept for rule ids that remain.
    ///
    /// Validation is atomic: if any rule in `rules` fails validation, the existing rules,
    /// cooldowns, and open incidents remain unchanged. Rule IDs are expected to be unique
    /// where rules are stored; repeated IDs are not rejected, share state by ID, and are
    /// returned at most once per notice in the order of the first rule with that ID.
    pub fn set_rules(&mut self, rules: Vec<Rule>) -> Result<(), RuleError> {
        let compiled = compile_rules(rules)?;
        let remaining: HashSet<&str> = compiled.iter().map(|c| c.rule.id.as_str()).collect();
        self.last_sent
            .retain(|rule_id, _| remaining.contains(rule_id.as_str()));
        self.open_incidents
            .retain(|rule_id, _| remaining.contains(rule_id.as_str()));
        self.rules = compiled;
        Ok(())
    }

    /// The ids of the rules the notice matches, in rule order.
    ///
    /// Each rule ID is returned at most once, in the order of the first rule with that ID.
    ///
    /// For [`NoticePhase::Start`], a rule matches when it is enabled, its camera, kind,
    /// class, zone, and schedule filters pass, and its cooldown allows `activity_start_us`.
    /// When `cooldown_us > 0`, any start with `activity_start_us < last_sent + cooldown_us`
    /// (including out-of-order timestamps earlier than `last_sent`) is suppressed. When
    /// `cooldown_us == 0`, cooldown never suppresses and `last_sent` retains the maximum
    /// matched `activity_start_us` for that rule and camera. A repeated `Start` for an
    /// already-open `(rule, incident)` is evaluated normally and leaves the pair open.
    ///
    /// For [`NoticePhase::Reached`], the same holds with the time the zone was reached in place of `activity_start_us`, for
    /// rules with a zone only, and never for a rule the incident has already matched: a rule sends one alert per incident,
    /// at its start or when its zone is reached. An entry the cooldown or the schedule held back is not looked at again.
    ///
    /// For [`NoticePhase::Named`], it holds with the time the name was sure, for rules that ask for a species by itself: one
    /// for animals, or for anything, was asked at the start or when the zone was reached, and a name is nothing new to it.
    ///
    /// For [`NoticePhase::Turned`], it holds for every rule that names classes: what is an animal now was asked about as a
    /// vehicle.
    ///
    /// For [`NoticePhase::End`], a rule matches if and only if `(rule, incident)` is
    /// currently open, closing that pair on the first matching rule with that ID without
    /// re-checking rule filters or `enabled`.
    ///
    /// The mode at the notice's moment is taken as not known: see [`Matcher::matches_in`].
    pub fn matches(&mut self, notice: &IncidentNotice) -> Vec<String> {
        self.matches_in(notice, None)
    }

    /// [`Matcher::matches`] with the `mode` that held at [`IncidentNotice::moment_us`]. A rule with [`Rule::modes`] matches
    /// only in one of them. When the mode is not known (`None`) such a rule matches: an alert too many, rather than none.
    pub fn matches_in(&mut self, notice: &IncidentNotice, mode: Option<HouseMode>) -> Vec<String> {
        match notice.phase {
            NoticePhase::End => self.match_end(notice),
            _ => self.match_start(notice, mode),
        }
    }

    fn match_start(&mut self, notice: &IncidentNotice, mode: Option<HouseMode>) -> Vec<String> {
        let moment_us = notice.moment_us();
        let mut matched_ids: HashSet<&str> = HashSet::new();
        for compiled in &self.rules {
            let rule = &compiled.rule;
            if matched_ids.contains(rule.id.as_str()) {
                continue;
            }
            if !rule_filters_match(compiled, notice, mode) {
                continue;
            }
            let asked = match notice.phase {
                NoticePhase::Reached => !rule.zones.is_empty(),
                NoticePhase::Named => {
                    !rule.classes.is_empty() && !rule.classes.contains(&sw_geom::ANIMAL)
                }
                NoticePhase::Turned => !rule.classes.is_empty(),
                NoticePhase::Start | NoticePhase::End => true,
            };
            if !asked
                || notice.phase != NoticePhase::Start
                    && self
                        .open_incidents
                        .get(&rule.id)
                        .is_some_and(|open| open.contains(&notice.incident))
            {
                continue;
            }
            if rule.cooldown_us > 0
                && let Some(&last_us) = self
                    .last_sent
                    .get(&rule.id)
                    .and_then(|cams| cams.get(&notice.camera_id))
            {
                let elapsed = i128::from(moment_us) - i128::from(last_us);
                if elapsed < i128::from(rule.cooldown_us) {
                    continue;
                }
            }

            self.last_sent
                .entry(rule.id.clone())
                .or_default()
                .entry(notice.camera_id.clone())
                .and_modify(|prev| *prev = (*prev).max(moment_us))
                .or_insert(moment_us);
            self.open_incidents
                .entry(rule.id.clone())
                .or_default()
                .insert(notice.incident);
            matched_ids.insert(rule.id.as_str());
        }
        if matched_ids.is_empty() {
            return Vec::new();
        }
        let mut matched = Vec::with_capacity(matched_ids.len());
        for compiled in &self.rules {
            if matched_ids.remove(compiled.rule.id.as_str()) {
                matched.push(compiled.rule.id.clone());
            }
        }
        matched
    }

    fn match_end(&mut self, notice: &IncidentNotice) -> Vec<String> {
        let mut matched = Vec::new();
        for compiled in &self.rules {
            let rule_id = &compiled.rule.id;
            let removed = if let Some(ids) = self.open_incidents.get_mut(rule_id) {
                let was_open = ids.remove(&notice.incident);
                if ids.is_empty() {
                    self.open_incidents.remove(rule_id);
                }
                was_open
            } else {
                false
            };
            if removed {
                matched.push(rule_id.clone());
            }
        }
        matched
    }
}

fn rule_filters_match(
    compiled: &CompiledRule,
    notice: &IncidentNotice,
    mode: Option<HouseMode>,
) -> bool {
    let rule = &compiled.rule;
    if !rule.enabled {
        return false;
    }
    if !rule.cameras.is_empty() && !rule.cameras.iter().any(|c| c == &notice.camera_id) {
        return false;
    }
    let is_left = matches!(notice.kind.as_str(), "left_object" | "object_removed");
    let kind_matches = if is_left {
        rule.left_objects
    } else if rule.kinds.is_empty() {
        notice.kind == "object"
    } else {
        rule.kinds.iter().any(|k| k == &notice.kind)
    };
    if !kind_matches {
        return false;
    }
    if !is_left && !rule.classes.is_empty() {
        let class_matches = notice
            .classes
            .iter()
            .any(|&c| sw_geom::list_covers_class(&rule.classes, c));
        if !class_matches {
            return false;
        }
    }
    if !rule.zones.is_empty() {
        let named = |zone: &String| rule.zones.iter().any(|rz| rz == zone);
        let reached = if is_left {
            notice.zone_ids.iter().any(named)
        } else {
            // Something of the rule's classes has to be what is in the zone, not only somewhere in the event.
            notice.entered.iter().any(|(class, zone)| {
                named(zone)
                    && (rule.classes.is_empty()
                        || sw_geom::list_covers_class(&rule.classes, *class))
            })
        };
        if !reached {
            return false;
        }
    }
    if !rule.modes.is_empty() && mode.is_some_and(|mode| !rule.modes.contains(&mode)) {
        return false;
    }
    if let Some(schedule) = &compiled.schedule
        && !schedule.active_at(notice.moment_us())
    {
        return false;
    }
    true
}
