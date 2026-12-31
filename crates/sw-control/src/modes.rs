//! Home and Away (`/mode`, `/mode/switches` and the `mode` mirror item, capability `modes.v1`).
//!
//! - **The mode** is one item keyed by the installation ID: the switch made last, and how many alert rules work in each
//!   mode. What is sent is always that item as it is when it is sent, with whether this principal may switch added, so a
//!   replayed change gives the mode now and not one from before.
//! - **The switches** of the last 90 days are rows of `control_mode_switches`, with the last one before that, which says
//!   what held at the beginning. [`ModeHistory`] tells the mode at a moment from them.
//! - **A rule's `modes`** are in `control_rule_modes` and never in the rule's own item or in the journal: an older server
//!   refuses a rule with a field it doesn't know, and would send no alert at all. They are put into a rule where it is read.
use super::*;
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sw_api::{
    HouseMode, Item, ModeRules, ModeState, ModeSwitch, NotificationRule, Page, PrincipalKind,
    PrincipalToken, PutMode, Role, SwitchedBy, TimeUs, User,
};

/// The kind of the mode's item.
pub(crate) const MODE: &str = "mode";
const RULE: &str = "notification_rule";

/// The switch as the item keeps it: everything everybody is told.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    mode: HouseMode,
    from_us: Option<TimeUs>,
    at_us: Option<TimeUs>,
    by: Option<SwitchedBy>,
    by_name: Option<String>,
    by_device: Option<String>,
    #[serde(default)]
    rules: ModeRules,
}

impl Default for Stored {
    /// A new server is at Away, so that the first alert somebody makes arrives.
    fn default() -> Self {
        Self {
            mode: HouseMode::Away,
            from_us: None,
            at_us: None,
            by: None,
            by_name: None,
            by_device: None,
            rules: ModeRules::default(),
        }
    }
}

/// Which mode held when, from the switches that are kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModeHistory {
    /// When each mode began, in order.
    began: Vec<(i64, HouseMode)>,
}

impl ModeHistory {
    /// From the switches in the order they were made, each as when it was made, when it begins and its mode. One that was
    /// still waiting to begin when the next was made never began. The one made last wins too where the clock was set back
    /// in between, which would otherwise leave them out of order.
    pub fn new(switches: impl IntoIterator<Item = (i64, i64, HouseMode)>) -> Self {
        let mut began: Vec<(i64, HouseMode)> = Vec::new();
        for (at_us, from_us, mode) in switches {
            while began
                .last()
                .is_some_and(|(from, _)| *from > at_us.min(from_us))
            {
                began.pop();
            }
            began.push((from_us, mode));
        }
        Self { began }
    }

    /// The mode that held at `at_us`, or `None` before the first switch that is kept.
    pub fn at(&self, at_us: i64) -> Option<HouseMode> {
        let after = self.began.partition_point(|(from, _)| *from <= at_us);
        Some(self.began.get(after.checked_sub(1)?)?.1)
    }

    /// The mode at `at_us` of something happening now. A server where nobody has switched yet is at Away.
    pub fn live(&self, at_us: i64) -> HouseMode {
        self.at(at_us).unwrap_or(HouseMode::Away)
    }

    /// When the first switch that is kept began.
    pub fn known_from(&self) -> Option<i64> {
        self.began.first().map(|(from, _)| *from)
    }
}

fn history(db: &Connection) -> Result<ModeHistory> {
    let mut q =
        db.prepare_cached("SELECT at_us,from_us,mode FROM control_mode_switches ORDER BY seq")?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut switches = Vec::new();
    for row in rows {
        let (at_us, from_us, mode) = row?;
        switches.push((at_us, from_us, serde_json::from_value(Value::String(mode))?));
    }
    Ok(ModeHistory::new(switches))
}

/// Deletes the switches older than 90 days, but for the last of them: it says what held at the beginning of the 90 days.
fn prune(db: &Connection, now_us: i64) -> Result<()> {
    db.execute(
        "DELETE FROM control_mode_switches WHERE at_us<?1 AND seq<(SELECT max(seq) FROM control_mode_switches WHERE at_us<?1)",
        [now_us - sw_api::MODE_SWITCHES_KEPT_US],
    )?;
    Ok(())
}

/// The modes in a rule's row; empty, for always, when there is none or it says something this server doesn't know.
fn read_modes(text: Option<String>) -> Vec<HouseMode> {
    text.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn rule_modes(db: &Connection, rule: &str) -> Result<Vec<HouseMode>> {
    Ok(read_modes(
        db.prepare_cached("SELECT modes FROM control_rule_modes WHERE rule=?")?
            .query_row([rule], |r| r.get(0))
            .optional()?,
    ))
}

fn write_modes(db: &Connection, rule: &str, modes: &[HouseMode]) -> Result<()> {
    if modes.len() == 1 {
        db.execute(
            "INSERT OR REPLACE INTO control_rule_modes VALUES(?,?)",
            params![rule, serde_json::to_string(modes)?],
        )?;
    } else {
        db.execute("DELETE FROM control_rule_modes WHERE rule=?", [rule])?;
    }
    Ok(())
}

/// How many rules are on, and how many of those work in each mode.
fn count_rules(db: &Connection) -> Result<ModeRules> {
    let mut q = db.prepare_cached(
        "SELECT m.modes FROM control_items r LEFT JOIN control_rule_modes m ON m.rule=r.id \
         WHERE r.kind=? AND r.value IS NOT NULL AND json_extract(r.value,'$.enabled')=1",
    )?;
    let mut rows = q.query([RULE])?;
    let mut rules = ModeRules::default();
    while let Some(row) = rows.next()? {
        let modes = read_modes(row.get(0)?);
        let works = |mode| u32::from(modes.is_empty() || modes.contains(&mode));
        rules.total += 1;
        rules.home += works(HouseMode::Home);
        rules.away += works(HouseMode::Away);
    }
    Ok(rules)
}

fn stored(db: &Connection, installation: &str) -> Result<Option<(u64, Stored)>> {
    let row: Option<(i64, String)> = db
        .prepare_cached(
            "SELECT version,value FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL",
        )?
        .query_row(params![MODE, installation], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    row.map(|(version, text)| Ok((version as u64, serde_json::from_str(&text)?)))
        .transpose()
}

/// The step to a server that starts at Away, where alerts are quiet at Home: a rule that worked at any time is one for Away
/// from now on. One for Home alone would fall silent without anybody having switched, so it works in both.
fn begin_away(tx: &Transaction<'_>, changes: &mut Vec<Value>) -> Result<()> {
    let mut q = tx.prepare(
        "SELECT r.id,r.version+1,r.value,m.modes FROM control_items r LEFT JOIN control_rule_modes m ON m.rule=r.id \
         WHERE r.kind=? AND r.value IS NOT NULL ORDER BY r.id",
    )?;
    let rows = q.query_map([RULE], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows.collect::<rusqlite::Result<Vec<_>>>()? {
        let (rule, version, value, modes) = row;
        let modes: &[HouseMode] = match read_modes(modes)[..] {
            [] => &[HouseMode::Away],
            [HouseMode::Home] => &[],
            _ => continue,
        };
        write_modes(tx, &rule, modes)?;
        tx.execute(
            "UPDATE control_items SET version=? WHERE kind=? AND id=?",
            params![version, RULE, rule],
        )?;
        let data: Value = serde_json::from_str(&value)?;
        changes.push(json!({"op":"upsert","entry":{"id":rule,"version":version,"resource":{"kind":RULE,"data":data}}}));
    }
    Ok(())
}

/// Seeds the mode where it is missing and counts the rules again, which an older server may have changed, inside
/// `Control::open`'s transaction; the caller journals the changes.
pub(crate) fn seed(
    tx: &Transaction<'_>,
    installation: &str,
    changes: &mut Vec<Value>,
) -> Result<()> {
    let before = stored(tx, installation)?;
    let mut next = match &before {
        Some((_, s)) if s.from_us.is_some() || s.mode == HouseMode::Away => s.clone(),
        // Nobody has ever switched, and it isn't at Away yet: only once, as nothing leads back here.
        _ => {
            begin_away(tx, changes)?;
            Stored::default()
        }
    };
    next.rules = count_rules(tx)?;
    if before.as_ref().is_some_and(|(_, s)| *s == next) {
        return Ok(());
    }
    let version = before.map_or(1, |(version, _)| version + 1);
    let data = serde_json::to_value(&next)?;
    tx.execute(
        "INSERT INTO control_items VALUES(?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET version=excluded.version,value=excluded.value",
        params![MODE, installation, version as i64, serde_json::to_string(&data)?],
    )?;
    changes.push(json!({"op":"upsert","entry":{"id":installation,"version":version,"resource":{"kind":MODE,"data":data}}}));
    Ok(())
}

impl Control {
    /// Which mode held when, for the server's matching.
    pub fn mode_history(&self) -> Result<ModeHistory> {
        history(&self.db)
    }

    /// Deletes the switches that are older than 90 days.
    pub fn prune_mode_switches(&self, now_us: i64) -> Result<()> {
        prune(&self.db, now_us)
    }

    /// Puts a stored rule's modes into it.
    pub(crate) fn with_modes(&self, id: &str, rule: &mut NotificationRule) -> Result<()> {
        rule.modes = Some(rule_modes(&self.db, id)?).filter(|modes| !modes.is_empty());
        Ok(())
    }
}

impl Authorized<'_> {
    /// Which mode held when, for trying a rule on a day that has been.
    pub fn mode_history(&self) -> Result<ModeHistory> {
        history(self.tx)
    }

    /// Whether this principal may switch: a person's own device, of an administrator or of somebody who was allowed to.
    fn can_switch_mode(&self) -> Result<bool> {
        if !matches!(self.session.kind, PrincipalKind::Device) {
            return Ok(false);
        }
        if matches!(self.session.role, Role::Admin) {
            return Ok(true);
        }
        Ok(
            super::items::value::<User>(self.tx, "user", self.session.user_id.as_str())?
                .is_some_and(|user| user.can_switch_mode),
        )
    }

    fn stored_mode(&self) -> Result<(u64, Stored)> {
        stored(self.tx, self.installation.as_str())?.ok_or(Error::Unavailable)
    }

    /// GET /mode: everybody signed in. An integration key isn't told: it says when people are out. Nor is a visitor to a
    /// demo, who can't switch it.
    pub fn mode(&self) -> Result<Item<ModeState>> {
        if !matches!(self.session.kind, PrincipalKind::Device) || self.visiting() {
            return Err(Error::Rule("forbidden"));
        }
        let (version, s) = self.stored_mode()?;
        Ok(Item {
            id: self.installation.clone(),
            version: version.try_into()?,
            value: ModeState {
                mode: s.mode,
                from_us: s.from_us,
                at_us: s.at_us,
                by: s.by,
                by_name: s.by_name,
                by_device: s.by_device,
                rules: s.rules,
                can_switch: self.can_switch_mode()?,
            },
        })
    }

    /// The `mode` mirror entry for this principal, as a snapshot item or an upsert's entry.
    pub(crate) fn mode_entry(&self) -> Result<Value> {
        let item = self.mode()?;
        Ok(json!({"id":item.id,"version":item.version,"resource":{"kind":MODE,"data":item.value}}))
    }

    /// PUT /mode, by hand. Home begins now; Away in five minutes, or now when that is asked for. The last one to press
    /// wins, so there is no version to match.
    pub fn put_mode(&mut self, put: &PutMode) -> Result<Item<ModeState>> {
        if !self.can_switch_mode()? {
            return Err(Error::Rule("forbidden"));
        }
        let (_, current) = self.stored_mode()?;
        // Home never waits: where it seems to, the clock was set back, and what held then stays.
        let waiting = current.mode == HouseMode::Away
            && current
                .from_us
                .is_some_and(|from| i64::from(from) > self.now);
        if current.mode == put.mode && !(waiting && put.now) {
            return self.mode();
        }
        let now = TimeUs::try_from(self.now)?;
        let mut next = current.clone();
        if current.mode == put.mode {
            // Start Now: the switch that is there, begun sooner.
            next.from_us = Some(now);
            self.tx.execute(
                "UPDATE control_mode_switches SET from_us=? WHERE seq=(SELECT max(seq) FROM control_mode_switches)",
                [self.now],
            )?;
        } else {
            let wait = match put.mode {
                HouseMode::Away if !put.now => sw_api::AWAY_WAIT_US,
                _ => 0,
            };
            let user = self.session.user_id.as_str();
            let name = super::items::value::<User>(self.tx, "user", user)?.map(|u| u.name);
            let device: Option<PrincipalToken> =
                super::items::value(self.tx, "device", self.session.principal_id.as_str())?;
            next = Stored {
                mode: put.mode,
                from_us: Some(TimeUs::try_from(self.now + wait)?),
                at_us: Some(now),
                by: Some(SwitchedBy::Person),
                by_name: Some(name.unwrap_or_else(|| "This server".into())),
                by_device: device.map(|d| d.name),
                rules: current.rules,
            };
            self.tx.execute(
                "INSERT INTO control_mode_switches(mode,from_us,at_us,by_kind,by_id,by_name,by_device) VALUES(?,?,?,?,?,?,?)",
                params![
                    word(next.mode)?,
                    next.from_us.map(i64::from),
                    self.now,
                    word(SwitchedBy::Person)?,
                    user,
                    next.by_name,
                    next.by_device,
                ],
            )?;
            prune(self.tx, self.now)?;
        }
        self.save_mode(&next)?;
        self.mode()
    }

    /// Saves the mode's item at its next version and journals it.
    fn save_mode(&self, next: &Stored) -> Result<()> {
        let (version, _) = self.stored_mode()?;
        self.save(MODE, self.installation, version + 1, next)?;
        Ok(())
    }

    /// Tells everybody the mode again, when who may switch it has changed.
    pub(crate) fn tell_mode(&self) -> Result<()> {
        let (_, current) = self.stored_mode()?;
        self.save_mode(&current)
    }

    /// Counts the rules again after a write that changed one, before its journal entry is written.
    pub(crate) fn sync_mode_rules(&self) -> Result<()> {
        let rule = |c: &Value| c["kind"] == RULE || c["entry"]["resource"]["kind"] == RULE;
        if !self.changes.borrow().iter().any(rule) {
            return Ok(());
        }
        let (_, mut current) = self.stored_mode()?;
        let rules = count_rules(self.tx)?;
        if rules != current.rules {
            current.rules = rules;
            self.save_mode(&current)?;
        }
        Ok(())
    }

    /// GET /mode/switches: the last 90 days, newest first, for administrators. The list says a lot about when people are in.
    pub fn mode_switches(&self, limit: u16, cursor: Option<&str>) -> Result<Page<Value>> {
        self.admin()?;
        self.page("mode_switches", limit, cursor, || {
            let mut q = self.tx.prepare(
                "SELECT mode,from_us,at_us,by_kind,by_name,by_device FROM control_mode_switches WHERE at_us>=? ORDER BY seq DESC",
            )?;
            let mut rows = q.query([self.now - sw_api::MODE_SWITCHES_KEPT_US])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let switch: ModeSwitch = serde_json::from_value(json!({
                    "mode": r.get::<_, String>(0)?,
                    "from_us": r.get::<_, i64>(1)?,
                    "at_us": r.get::<_, i64>(2)?,
                    "by": r.get::<_, String>(3)?,
                    "by_name": r.get::<_, String>(4)?,
                    "by_device": r.get::<_, Option<String>>(5)?,
                }))?;
                out.push(serde_json::to_value(switch)?);
            }
            Ok(out)
        })
    }

    /// The modes a rule works in, empty for always.
    pub(crate) fn rule_modes(&self, id: &str) -> Result<Vec<HouseMode>> {
        rule_modes(self.tx, id)
    }

    /// Puts a rule's modes into it where it is read or sent. A rule that works always has none.
    pub(crate) fn fill_modes(&self, kind: &str, id: &str, value: &mut Value) -> Result<()> {
        if kind == RULE
            && let Some(rule) = value.as_object_mut()
        {
            let modes = self.rule_modes(id)?;
            if modes.is_empty() {
                rule.remove("modes");
            } else {
                rule.insert("modes".into(), serde_json::to_value(modes)?);
            }
        }
        Ok(())
    }

    /// Keeps the modes a rule was saved with. Both of them are the same as neither: always.
    pub(crate) fn save_rule_modes(&self, id: &Id, modes: &[HouseMode]) -> Result<()> {
        write_modes(self.tx, id.as_str(), modes)
    }
}

/// How the database writes `value`: as the API does.
fn word(value: impl Serialize) -> Result<String> {
    match serde_json::to_value(value)? {
        Value::String(word) => Ok(word),
        _ => Err(Error::Unavailable),
    }
}
