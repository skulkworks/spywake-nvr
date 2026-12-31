//! Home and Away (capability `modes.v1`): one switch for the whole server that decides which alert rules work, and
//! nothing else. Recording, detection and events are the same in both.
use crate::*;
use serde::{Deserialize, Serialize};

/// Capability for GET and PUT /mode, GET /mode/switches, the `mode` mirror kind, a rule's `modes` and a person's
/// `can_switch_mode`.
pub const MODES_V1: &str = "modes.v1";
/// How long after somebody chose Away it begins, so that nobody gets an alert about themselves leaving: five minutes.
pub const AWAY_WAIT_US: i64 = 5 * 60_000_000;
/// How long a switch is kept: 90 days.
pub const MODE_SWITCHES_KEPT_US: i64 = 90 * 86_400_000_000;

/// Whether anybody is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HouseMode {
    /// Somebody is in.
    Home,
    /// The house is empty.
    Away,
}

/// What switched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SwitchedBy {
    /// Somebody signed in, by hand.
    Person,
    /// An integration key.
    Key,
    /// The phones of the people of the house.
    Phones,
    /// Something a newer server knows.
    #[serde(other)]
    Other,
}

/// How many alert rules are on, and how many of them work in each mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModeRules {
    /// The rules that are on. Without one the switch does nothing, and the clients don't show it.
    pub total: u32,
    /// Those that work at Home.
    pub home: u32,
    /// Those that work at Away.
    pub away: u32,
}

/// The mode now, for everybody who is signed in: GET and PUT /mode, and the `mode` mirror kind with the installation ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModeState {
    /// The mode chosen last. It holds from `from_us`; until then the one before it does.
    pub mode: HouseMode,
    /// When it begins, which may lie ahead. Null while nobody has ever switched: a new server is at Away.
    pub from_us: Option<TimeUs>,
    /// When it was chosen.
    pub at_us: Option<TimeUs>,
    /// What chose it.
    pub by: Option<SwitchedBy>,
    /// The person's or the key's name then.
    pub by_name: Option<String>,
    /// The name of the device it was chosen on, for a person.
    pub by_device: Option<String>,
    /// The alert rules.
    pub rules: ModeRules,
    /// Whether the caller may switch: administrators, and people with `can_switch_mode`.
    pub can_switch: bool,
}

/// Body of PUT /mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutMode {
    /// The mode to switch to. Choosing the one that is chosen already changes nothing.
    pub mode: HouseMode,
    /// Start Away now, rather than in five minutes; also for one that is waiting to begin. Home always begins now.
    #[serde(default)]
    pub now: bool,
}

/// One switch, in GET /mode/switches (administrators), newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModeSwitch {
    /// The mode chosen.
    pub mode: HouseMode,
    /// When it began, or would have.
    pub from_us: TimeUs,
    /// When it was chosen.
    pub at_us: TimeUs,
    /// What chose it.
    pub by: SwitchedBy,
    /// The person's or the key's name then.
    pub by_name: String,
    /// The name of the device it was chosen on, for a person.
    pub by_device: Option<String>,
}
