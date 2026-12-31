//! ONVIF PullPoint event subscriptions, topic mapping, clock-offset correction and probe sanitization.
pub use crate::transport::{EventSendHooks, HookFuture, LoginAttemptGuard};
use crate::{
    Error, Login, Result,
    onvif::{clock_offset, deep, doc, parse_time, val},
    transport::{
        BlockingSoap, DEVICE, EVENTS, Http, SOAP_ENV, TT, WSNT, clean_endpoint, is_locked_body,
        soap_fault_has_code,
    },
};
use roxmltree::Node;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use time::{Date, Month, OffsetDateTime, Time, UtcOffset};
use url::Url;

const ONVIF_TOPICS_NS: &str = "http://www.onvif.org/ver10/topics";
const WSA: &str = "http://www.w3.org/2005/08/addressing";

const ACTION_PULL_MESSAGES: &str =
    "http://www.onvif.org/ver10/events/wsdl/PullPointSubscription/PullMessagesRequest";
const ACTION_RENEW: &str = "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager/RenewRequest";
const ACTION_UNSUBSCRIBE: &str =
    "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager/UnsubscribeRequest";

/// Maximum element nesting depth walked inside `<TopicSet>`.
pub const MAX_TOPIC_DEPTH: usize = 16;
/// Maximum number of topics collected from `<TopicSet>`.
pub const MAX_TOPIC_COUNT: usize = 512;
/// Maximum character length of a single topic path collected from `<TopicSet>`.
pub const MAX_TOPIC_PATH_LEN: usize = 256;
const MAX_TOPIC_VISITED_NODES: usize = MAX_TOPIC_COUNT * 8;

/// Maximum `MessageLimit` requested or decoded from a single `PullMessages` reply.
pub const MAX_PULL_MESSAGE_LIMIT: u32 = 64;
/// Maximum `<tt:SimpleItem>` entries (across `Source` and `Data`) decoded per notification.
pub const MAX_ITEMS_PER_MESSAGE: usize = 16;
/// Maximum byte length of a decoded topic or item name.
pub const MAX_ITEM_NAME_BYTES: usize = 256;
/// Maximum byte length of a decoded item value.
pub const MAX_ITEM_VALUE_BYTES: usize = 256;
/// Maximum total decoded text bytes (topics, item names, item values) per `PullMessages` reply.
pub const MAX_DECODED_REPLY_BYTES: usize = 64 * 1024;

/// Extra HTTP deadline slack added above the SOAP `PullMessages` wait timeout (2 seconds).
pub const PULL_HTTP_SLACK: Duration = Duration::from_secs(2);
/// Whole-exchange timeout for short discovery, capability, property, and create calls.
pub const SHORT_REQUEST_BUDGET: Duration = Duration::from_secs(5);
/// Maximum subscription lease duration accepted from the camera (10 minutes).
pub const MAX_SUB_LEASE: Duration = Duration::from_secs(600);
/// Minimum SOAP wait requested on a usable pull (also used before authentication is proven).
pub const MIN_PULL_SOAP: Duration = Duration::from_millis(200);
/// Minimum whole-exchange pull budget (`MIN_PULL_SOAP + PULL_HTTP_SLACK`).
pub const MIN_PULL_EXCHANGE: Duration = Duration::from_millis(2200);

/// Mapped semantic kind of a camera-side event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraEventKind {
    /// Camera-side motion detection or motion alarm.
    Motion,
    /// Camera-side person or human detection.
    Person,
    /// Camera-side vehicle detection.
    Vehicle,
    /// Camera-side line crossing or tripwire detection.
    LineCrossing,
    /// Camera-side region intrusion or objects-inside detection.
    Intrusion,
    /// Explicitly mapped to ignore (neither raises an incident nor counts as unmapped).
    Ignore,
}

impl CameraEventKind {
    /// Wire and configuration name of this event kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Motion => "motion",
            Self::Person => "person",
            Self::Vehicle => "vehicle",
            Self::LineCrossing => "line_crossing",
            Self::Intrusion => "intrusion",
            Self::Ignore => "ignore",
        }
    }

    /// Parse a wire or configuration event kind name.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "motion" => Some(Self::Motion),
            "person" => Some(Self::Person),
            "vehicle" => Some(Self::Vehicle),
            "line_crossing" => Some(Self::LineCrossing),
            "intrusion" => Some(Self::Intrusion),
            "ignore" => Some(Self::Ignore),
            _ => None,
        }
    }
}

/// State transition signalled by a camera event message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSignal {
    /// Activity began or a property turned on.
    Start,
    /// Activity ended or a property turned off or was deleted.
    End,
    /// Stateless event with no on/off property item (opens or extends an incident).
    Pulse,
}

/// ONVIF `PropertyOperation` attribute on a notification message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyOperation {
    /// Initial property snapshot sent when a subscription starts.
    Initialized,
    /// Property state changed.
    Changed,
    /// Property removed. Per ONVIF Core Specification §9.4.3 ("Property Events"), a `Deleted`
    /// notification signals that the property instance identified by `<tt:Source>` has ceased to
    /// exist and is not required to repeat `<tt:Data>`'s boolean state item; mapped property
    /// topics therefore accept `Deleted` directly as [`EventSignal::End`].
    Deleted,
    /// Any unrecognised value.
    Other,
}

/// One decoded ONVIF `NotificationMessage`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvent {
    /// Topic expression exactly as sent (trimmed).
    pub topic: String,
    /// `UtcTime` attribute on `<tt:Message>`, in Unix microseconds, when present and valid.
    pub utc_time_us: Option<i64>,
    /// Optional `PropertyOperation` attribute on `<tt:Message>`.
    pub operation: Option<PropertyOperation>,
    /// `<tt:Source><tt:SimpleItem Name=... Value=.../></tt:Source>` pairs.
    pub source: Vec<(String, String)>,
    /// `<tt:Data><tt:SimpleItem Name=... Value=.../></tt:Data>` pairs.
    pub data: Vec<(String, String)>,
}

/// A camera event mapped to an incident kind and transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedEvent {
    /// Mapped kind (never [`CameraEventKind::Ignore`]).
    pub kind: CameraEventKind,
    /// On/off or pulse signal.
    pub signal: EventSignal,
    /// Raw topic string as sent by the camera.
    pub topic: String,
}

/// Result of classifying one [`RawEvent`] through a [`TopicMap`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapOutcome {
    /// Mapped to an active camera event kind.
    Mapped(MappedEvent),
    /// Matched a rule whose target is [`CameraEventKind::Ignore`].
    Ignored {
        /// Raw topic string as sent by the camera.
        topic: String,
    },
    /// No built-in or configured rule matched this topic (counted, not raised).
    Unmapped {
        /// Raw topic string as sent by the camera.
        topic: String,
    },
    /// Matched a property topic rule, but its configured state item was missing or not a
    /// recognised boolean (ignored and counted as malformed).
    Malformed {
        /// Raw topic string as sent by the camera.
        topic: String,
    },
}

/// One configuration override entry for `[camera_events.topics]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicOverride {
    /// Mapped target kind.
    pub kind: CameraEventKind,
    /// Optional explicit `<tt:Data>` `SimpleItem` name carrying on/off state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

#[derive(Clone, Debug)]
struct Rule {
    topic: String,
    kind: CameraEventKind,
    item: Option<String>,
}

/// Known `<tt:Data>` item names that carry on/off boolean state for property topics and probe display.
pub const KNOWN_ON_OFF_ITEMS: &[&str] = &[
    "State",
    "IsMotion",
    "IsInside",
    "Active",
    "LogicalState",
    "Value",
    "IsTamper",
    "Motion",
    "IsPeople",
    "IsVehicle",
    "ObjectDetected",
];

/// Provenance of a built-in topic mapping rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleOrigin {
    /// Standard ONVIF Core or Analytics specification topic.
    Standard,
    /// Candidate vendor topic from a specific camera family, to be settled by the probe.
    Candidate {
        /// Camera vendor family this candidate topic came from.
        family: &'static str,
    },
}

/// One entry in [`BUILTIN_RULES`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinRule {
    /// Default prefixed ONVIF topic expression.
    pub topic: &'static str,
    /// Target semantic kind.
    pub kind: CameraEventKind,
    /// Required boolean `<tt:Data>` item name for property topics, or `None` for stateless pulse topics.
    pub item: Option<&'static str>,
    /// Whether this entry is standard ONVIF or a candidate vendor topic.
    pub origin: RuleOrigin,
}

/// Built-in topic mapping rules: standard ONVIF topics first, followed by candidate vendor topics.
pub const BUILTIN_RULES: &[BuiltinRule] = &[
    // Standard ONVIF Analytics / Core topics
    BuiltinRule {
        topic: "tns1:RuleEngine/CellMotionDetector/Motion",
        kind: CameraEventKind::Motion,
        item: Some("IsMotion"),
        origin: RuleOrigin::Standard,
    },
    BuiltinRule {
        topic: "tns1:VideoSource/MotionAlarm",
        kind: CameraEventKind::Motion,
        item: Some("State"),
        origin: RuleOrigin::Standard,
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/LineDetector/Crossed",
        kind: CameraEventKind::LineCrossing,
        item: None,
        origin: RuleOrigin::Standard,
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/FieldDetector/ObjectsInside",
        kind: CameraEventKind::Intrusion,
        item: Some("IsInside"),
        origin: RuleOrigin::Standard,
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/MotionRegionDetector/Motion",
        kind: CameraEventKind::Motion,
        item: Some("State"),
        origin: RuleOrigin::Standard,
    },
    // Candidate vendor topics: Dahua / Lorex / Amcrest family
    BuiltinRule {
        topic: "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        kind: CameraEventKind::Person,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/MyRuleDetector/VehicleDetect",
        kind: CameraEventKind::Vehicle,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/MyRuleDetector/FaceDetect",
        kind: CameraEventKind::Person,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/SmartMotionDetection/Human",
        kind: CameraEventKind::Person,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/SmartMotionDetection/Vehicle",
        kind: CameraEventKind::Vehicle,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/SmartMotionDetection/Motion",
        kind: CameraEventKind::Motion,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/CrossLineDetection/CrossLine",
        kind: CameraEventKind::LineCrossing,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/CrossRegionDetection/CrossRegion",
        kind: CameraEventKind::Intrusion,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:VideoAnalytics/CrossLineDetection",
        kind: CameraEventKind::LineCrossing,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    BuiltinRule {
        topic: "tns1:VideoAnalytics/CrossRegionDetection",
        kind: CameraEventKind::Intrusion,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Dahua / Lorex / Amcrest",
        },
    },
    // Candidate vendor topics: Hikvision family
    BuiltinRule {
        topic: "tns1:RuleEngine/VMD3/Human",
        kind: CameraEventKind::Person,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Hikvision",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/VMD3/Vehicle",
        kind: CameraEventKind::Vehicle,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Hikvision",
        },
    },
    // Candidate vendor topics: generic ONVIF object-classification family
    BuiltinRule {
        topic: "tns1:RuleEngine/PeopleDetector/People",
        kind: CameraEventKind::Person,
        item: Some("IsPeople"),
        origin: RuleOrigin::Candidate {
            family: "Generic ONVIF vendor",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/VehicleDetector/Vehicle",
        kind: CameraEventKind::Vehicle,
        item: Some("IsVehicle"),
        origin: RuleOrigin::Candidate {
            family: "Generic ONVIF vendor",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/ObjectDetector/Person",
        kind: CameraEventKind::Person,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Generic ONVIF vendor",
        },
    },
    BuiltinRule {
        topic: "tns1:RuleEngine/ObjectDetector/Vehicle",
        kind: CameraEventKind::Vehicle,
        item: Some("State"),
        origin: RuleOrigin::Candidate {
            family: "Generic ONVIF vendor",
        },
    },
];

/// Maps incoming ONVIF topics to [`CameraEventKind`] and counts unmapped and malformed events.
///
/// Matching is exact against the canonical topic names (after XML namespace-prefix resolution for
/// the standard ONVIF topics namespace): prefix-less and partial matches are never accepted.
#[derive(Clone, Debug)]
pub struct TopicMap {
    overrides: Vec<Rule>,
    builtin: Vec<Rule>,
    unmapped_count: u64,
    malformed_count: u64,
}

impl TopicMap {
    /// Build a mapper with only the built-in ONVIF and common object-classification topics.
    pub fn builtin() -> Self {
        Self::with_overrides(BTreeMap::new())
    }

    /// Build a mapper combining configuration `[camera_events.topics]` overrides (which win) with
    /// the built-in topics.
    pub fn with_overrides(overrides: BTreeMap<String, TopicOverride>) -> Self {
        let overrides = overrides
            .into_iter()
            .map(|(topic, ov)| Rule {
                topic: topic.trim().to_owned(),
                kind: ov.kind,
                item: ov.item.map(|s| s.trim().to_owned()),
            })
            .collect();
        let builtin = BUILTIN_RULES
            .iter()
            .map(|r| Rule {
                topic: r.topic.to_owned(),
                kind: r.kind,
                item: r.item.map(str::to_owned),
            })
            .collect();
        Self {
            overrides,
            builtin,
            unmapped_count: 0,
            malformed_count: 0,
        }
    }

    fn find_rule(&self, topic: &str) -> Option<&Rule> {
        let trimmed = topic.trim();
        self.overrides
            .iter()
            .find(|r| r.topic == trimmed)
            .or_else(|| self.builtin.iter().find(|r| r.topic == trimmed))
    }

    /// Look up the [`CameraEventKind`] a topic name would receive, or `None` when unmapped.
    pub fn map_topic(&self, topic: &str) -> Option<CameraEventKind> {
        self.find_rule(topic).map(|r| r.kind)
    }

    /// Return the canonical label from our map if `topic` matches an entry exactly.
    pub fn canonical_topic(&self, topic: &str) -> Option<&str> {
        self.find_rule(topic).map(|r| r.topic.as_str())
    }

    /// Return the map-declared state item label for `topic`, if `topic` matches a property rule.
    pub fn declared_item(&self, topic: &str) -> Option<&str> {
        self.find_rule(topic).and_then(|r| r.item.as_deref())
    }

    /// Classify a received [`RawEvent`], incrementing [`Self::unmapped_count`] if no rule matches
    /// or [`Self::malformed_count`] if a property topic's configured state item is missing or not
    /// a recognised boolean.
    ///
    /// Matched outcomes always carry the map entry's canonical topic label, never raw camera text.
    pub fn map_event(&mut self, event: &RawEvent) -> MapOutcome {
        let trimmed = event.topic.trim();
        let Some(rule) = self.find_rule(trimmed) else {
            self.unmapped_count = self.unmapped_count.saturating_add(1);
            return MapOutcome::Unmapped {
                topic: trimmed.to_owned(),
            };
        };
        let canonical = rule.topic.clone();
        if rule.kind == CameraEventKind::Ignore {
            return MapOutcome::Ignored { topic: canonical };
        }
        let kind = rule.kind;
        let Some(signal) = event_signal(event, rule.item.as_deref()) else {
            self.malformed_count = self.malformed_count.saturating_add(1);
            return MapOutcome::Malformed { topic: canonical };
        };
        MapOutcome::Mapped(MappedEvent {
            kind,
            signal,
            topic: canonical,
        })
    }

    /// Number of events received whose topic matched no built-in or configured rule.
    pub fn unmapped_count(&self) -> u64 {
        self.unmapped_count
    }

    /// Number of mapped property-topic events ignored because their configured state item was
    /// missing or not a recognised boolean.
    pub fn malformed_count(&self) -> u64 {
        self.malformed_count
    }
}

fn parse_on_off(raw: &str) -> Option<EventSignal> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "active" | "on" | "start" | "begin" | "detected" => Some(EventSignal::Start),
        "false" | "0" | "inactive" | "off" | "stop" | "end" | "normal" => Some(EventSignal::End),
        _ => None,
    }
}

/// Derive the [`EventSignal`] for a matched topic rule.
///
/// Per ONVIF Core Specification §9.4.3 ("Property Events"), `PropertyOperation="Deleted"` signals
/// that the property instance identified by `<tt:Source>` has ceased to exist and need not carry
/// the `<tt:Data>` state item; it is therefore accepted directly as [`EventSignal::End`] without
/// requiring `required_item` in `<tt:Data>`. For `Initialized`, `Changed`, or omitted operations on
/// a property rule, `required_item` MUST be present and parse as a recognised boolean, otherwise
/// `None` is returned (counted as malformed, never falling back to a pulse).
fn event_signal(event: &RawEvent, required_item: Option<&str>) -> Option<EventSignal> {
    if event.operation == Some(PropertyOperation::Deleted) {
        return Some(EventSignal::End);
    }
    if let Some(name) = required_item {
        let (_, value) = event
            .data
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))?;
        return parse_on_off(value);
    }
    for &known in KNOWN_ON_OFF_ITEMS {
        if let Some((_, value)) = event
            .data
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(known))
            && let Some(sig) = parse_on_off(value)
        {
            return Some(sig);
        }
    }
    Some(EventSignal::Pulse)
}

/// Maximum backward skew accepted for a camera-reported event timestamp (60 seconds before receipt).
pub const MAX_EVENT_PAST_SKEW_US: i64 = 60_000_000;

/// Compute the displayed server-timeline timestamp for an event: `event_utc_us - offset_us` when
/// both the event's `UtcTime` and the camera's clock offset (`camera - server`, as in `onvif.rs`)
/// are known, clamped to `[receive_us - 60 s, receive_us]`; otherwise `receive_us`.
pub fn event_time_us(receive_us: i64, event_utc_us: Option<i64>, offset_us: Option<i64>) -> i64 {
    let corrected = match (event_utc_us, offset_us) {
        (Some(utc), Some(offset)) => utc.checked_sub(offset).unwrap_or(receive_us),
        _ => receive_us,
    };
    let floor = receive_us.saturating_sub(MAX_EVENT_PAST_SKEW_US);
    corrected.clamp(floor, receive_us)
}

const MAX_ALIAS_TOPICS: usize = 512;
const MAX_ALIAS_ITEMS_PER_TOPIC: usize = 64;

/// Fixed state classification for a camera-supplied `<tt:SimpleItem>` value.
///
/// No received value is ever printed, logged, or stored verbatim (integers included); every item
/// value is reduced to one of these three fixed states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemValueState {
    /// Recognised on/active/true boolean value.
    On,
    /// Recognised off/inactive/false boolean value.
    Off,
    /// Any other value (including numbers other than 0/1, strings, tokens, or markup).
    Other,
}

impl ItemValueState {
    /// Fixed diagnostic name (`"on"`, `"off"`, or `"other"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for ItemValueState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classify a raw `<tt:SimpleItem>` value into [`ItemValueState::On`], [`ItemValueState::Off`],
/// or [`ItemValueState::Other`]. Never returns or echoes any received bytes.
pub fn classify_item_value(raw: &str) -> ItemValueState {
    match parse_on_off(raw) {
        Some(EventSignal::Start) => ItemValueState::On,
        Some(EventSignal::End) => ItemValueState::Off,
        _ => ItemValueState::Other,
    }
}

/// Typed topic label separating configured canonical labels from opaque aliases and overflow so
/// a user-configured topic named `"topic-1"` or `"topic-overflow"` can never collide with an alias.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TopicLabel {
    /// Canonical label from the built-in or configured topic map.
    Configured(String),
    /// Opaque alias assigned to an unknown topic (`topic-1`, `topic-2`, …).
    Alias(u64),
    /// Unknown topic past the labeler's distinct-topic alias cap.
    Overflow,
}

impl TopicLabel {
    /// Render an alias ID as `"topic-{id}"`.
    pub fn alias_name(id: u64) -> String {
        format!("topic-{id}")
    }
}

/// Typed item label separating map-declared item labels from opaque aliases and overflow.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemLabel {
    /// Item name declared by the matched topic rule.
    Declared(String),
    /// Opaque alias assigned to an undeclared item (`item-1`, `item-2`, …).
    Alias(u64),
    /// Undeclared item past the per-topic alias cap.
    Overflow,
}

impl ItemLabel {
    /// Render an alias ID as `"item-{id}"`.
    pub fn alias_name(id: u64) -> String {
        format!("item-{id}")
    }
}

/// Allowlist labeler ensuring no camera-supplied topic name, item name, or item value ever leaves
/// the camera module verbatim.
///
/// - Topics matching an entry in [`TopicMap`] exactly are emitted as [`TopicLabel::Configured`].
/// - Any other topic receives [`TopicLabel::Alias`] numbered in the order first seen within this
///   labeler's lifetime (or [`TopicLabel::Overflow`] past the cap), keeping distinct raw topics
///   separate from configured labels.
/// - Items declared by the map for that topic receive [`ItemLabel::Declared`]; all other items
///   receive [`ItemLabel::Alias`] (or [`ItemLabel::Overflow`] past 64 per topic). Every item value
///   is classified solely into [`ItemValueState::On`], [`ItemValueState::Off`], or
///   [`ItemValueState::Other`].
#[derive(Clone, Default)]
pub struct TopicLabeler {
    unknown_topics: HashMap<String, u64>,
    next_topic: u64,
    unknown_items: HashMap<String, (u64, HashMap<String, u64>)>,
}

impl fmt::Debug for TopicLabeler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TopicLabeler([redacted])")
    }
}

impl TopicLabeler {
    /// Start a fresh labeler for one camera events worker lifetime.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return `(typed_label, mapped_kind)` for `raw_topic`.
    pub fn label_topic(
        &mut self,
        map: &TopicMap,
        raw_topic: &str,
    ) -> (TopicLabel, Option<CameraEventKind>) {
        let trimmed = raw_topic.trim();
        if let Some(rule) = map.find_rule(trimmed) {
            return (TopicLabel::Configured(rule.topic.clone()), Some(rule.kind));
        }
        if let Some(&id) = self.unknown_topics.get(trimmed) {
            return (TopicLabel::Alias(id), None);
        }
        if self.unknown_topics.len() < MAX_ALIAS_TOPICS {
            self.next_topic = self.next_topic.saturating_add(1);
            let id = self.next_topic;
            self.unknown_topics.insert(trimmed.to_owned(), id);
            (TopicLabel::Alias(id), None)
        } else {
            (TopicLabel::Overflow, None)
        }
    }

    /// Return `(typed_item_label, state)` for one `<tt:SimpleItem>` belonging to `raw_topic`.
    /// Never returns any raw value bytes (integers included).
    pub fn label_item(
        &mut self,
        map: &TopicMap,
        raw_topic: &str,
        raw_name: &str,
        raw_value: &str,
    ) -> (ItemLabel, ItemValueState) {
        let state = classify_item_value(raw_value);
        let trimmed_topic = raw_topic.trim();
        let trimmed_name = raw_name.trim();
        if let Some(declared) = map.declared_item(trimmed_topic)
            && trimmed_name.eq_ignore_ascii_case(declared)
        {
            return (ItemLabel::Declared(declared.to_owned()), state);
        }
        let label = if let Some((next_item, items)) = self.unknown_items.get_mut(trimmed_topic) {
            if let Some(&existing) = items.get(trimmed_name) {
                ItemLabel::Alias(existing)
            } else if items.len() < MAX_ALIAS_ITEMS_PER_TOPIC {
                *next_item = next_item.saturating_add(1);
                let id = *next_item;
                items.insert(trimmed_name.to_owned(), id);
                ItemLabel::Alias(id)
            } else {
                ItemLabel::Overflow
            }
        } else if self.unknown_items.len() < MAX_ALIAS_TOPICS {
            let mut items = HashMap::new();
            items.insert(trimmed_name.to_owned(), 1);
            self.unknown_items
                .insert(trimmed_topic.to_owned(), (1, items));
            ItemLabel::Alias(1)
        } else {
            ItemLabel::Overflow
        };
        (label, state)
    }
}

/// Capabilities reported by `GetServiceCapabilities` on the ONVIF Events service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventCapabilities {
    /// Whether the camera advertises PullPoint subscriptions.
    pub pull_point_support: bool,
}

/// One batch returned by `PullMessages`.
#[derive(Clone, Debug)]
pub struct PullBatch {
    /// Decoded notification messages in wire order.
    pub events: Vec<RawEvent>,
    /// Remaining lifetime reported by the camera, when parseable.
    pub remaining: Option<Duration>,
    /// Number of notifications skipped because their XML structure did not match the expected shape.
    pub malformed_notifications: u64,
    /// True when a reply-level cap (message limit, items per message, name/value size, or 64 KB
    /// decoded text) stopped decoding early.
    pub malformed_reply: bool,
}

/// ONVIF Events service client pinned to a single camera socket address, owning one login gate.
pub struct EventsClient {
    http: Arc<Http>,
    device_url: Url,
    events_url: Option<Url>,
    offset_us: Option<i64>,
    clock_read: bool,
    auth_ready: bool,
}

impl EventsClient {
    /// Construct an ONVIF Events client for `device_url` without contacting the camera yet, with
    /// optional account-gate and write-ahead lease hooks.
    pub fn new_with_hooks(
        addr: SocketAddr,
        device_url: Url,
        login: Option<Login>,
        hooks: Option<Arc<dyn EventSendHooks>>,
    ) -> Result<Self> {
        let path = device_url.path();
        if !path.starts_with('/') || path.starts_with("//") || path.contains(['?', '#']) {
            return Err(Error::Invalid);
        }
        let mut http = match login {
            Some(l) => Http::new(addr, l, device_url.clone())?,
            None => Http::new_anonymous(addr, device_url.clone())?,
        }
        .with_strict_events_gate();
        if let Some(h) = hooks {
            http = http.with_events_hooks(h);
        }
        Ok(Self {
            http: Arc::new(http),
            device_url,
            events_url: None,
            offset_us: None,
            clock_read: false,
            auth_ready: false,
        })
    }

    /// Construct an ONVIF Events client for `device_url` without contacting the camera yet.
    pub fn new(addr: SocketAddr, device_url: Url, login: Option<Login>) -> Result<Self> {
        Self::new_with_hooks(addr, device_url, login, None)
    }

    /// Clear cached Events service discovery so the next [`Self::discover`] re-checks
    /// `GetCapabilities`, while keeping this client's single login gate intact.
    pub fn reset_discovery(&mut self) {
        self.events_url = None;
    }

    /// Run ONVIF clock discovery, authentication bootstrap and `GetCapabilities(Events)` on this
    /// client's shared login gate. Safe to call again after a transient offline failure; once
    /// discovered, returns `Ok(())` without repeating discovery.
    pub async fn discover(&mut self) -> Result<()> {
        if self.events_url.is_some() {
            return Ok(());
        }
        if !self.clock_read {
            let now_us = || (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64;
            let before = now_us();
            let utc = match self
                .http
                .soap_ex(
                    &self.device_url,
                    DEVICE,
                    None,
                    "GetSystemDateAndTime",
                    None,
                    false,
                    "",
                    None,
                    Some(SHORT_REQUEST_BUDGET),
                )
                .await
            {
                Ok(raw) => Some(parse_time(&raw)?),
                Err(Error::AuthenticationRequired | Error::Unsupported) => None,
                Err(e) => return Err(e),
            };
            self.http
                .valid_clock
                .store(utc.is_some(), std::sync::atomic::Ordering::Relaxed);
            let after = now_us();
            self.offset_us = utc
                .map(|s| clock_offset(s, i64::midpoint(before, after)))
                .transpose()?;
            self.clock_read = true;
        }

        if !self.auth_ready {
            // Establish authentication (Digest or WS-Security token) on the device service first.
            match self
                .http
                .soap_ex(
                    &self.device_url,
                    DEVICE,
                    None,
                    "GetDeviceInformation",
                    None,
                    false,
                    "",
                    None,
                    Some(SHORT_REQUEST_BUDGET),
                )
                .await
            {
                Err(Error::AuthenticationRequired) if self.offset_us.is_some() => {
                    self.http
                        .soap_ex(
                            &self.device_url,
                            DEVICE,
                            None,
                            "GetDeviceInformation",
                            None,
                            false,
                            "",
                            self.clock(),
                            Some(SHORT_REQUEST_BUDGET),
                        )
                        .await?;
                }
                other => {
                    other?;
                }
            }
            self.auth_ready = true;
        }

        // Discover Events XAddr via GetCapabilities.
        let caps = self
            .http
            .soap_ex(
                &self.device_url,
                DEVICE,
                None,
                "GetCapabilities",
                None,
                false,
                "<m:Category>Events</m:Category>",
                self.clock(),
                Some(SHORT_REQUEST_BUDGET),
            )
            .await?;
        let events_url = parse_events_xaddr(&caps, &self.http)?;
        self.events_url = Some(events_url);
        Ok(())
    }

    /// Convenience helper: construct a new client and immediately run [`Self::discover`].
    pub async fn connect(addr: SocketAddr, device_url: Url, login: Option<Login>) -> Result<Self> {
        let mut client = Self::new(addr, device_url, login)?;
        client.discover().await?;
        Ok(client)
    }

    /// Whether [`Self::discover`] has already located the Events service endpoint.
    pub fn is_discovered(&self) -> bool {
        self.events_url.is_some()
    }

    /// Measured camera clock offset (`camera - server`) in microseconds, when known.
    pub fn clock_offset_us(&self) -> Option<i64> {
        self.offset_us
    }

    fn clock(&self) -> Option<OffsetDateTime> {
        self.offset_us
            .map(|us| OffsetDateTime::now_utc() + time::Duration::microseconds(us))
    }

    fn events_url(&self) -> Result<&Url> {
        self.events_url.as_ref().ok_or(Error::Invalid)
    }

    /// Call `GetServiceCapabilities` on the Events service.
    ///
    /// If the camera reports `WSPullPointSupport="false"`, returns [`Error::Unsupported`]. If the
    /// camera does not implement `GetServiceCapabilities` (`Error::Unsupported` SOAP fault/404),
    /// returns `pull_point_support: true` so `GetEventProperties` / `CreatePullPointSubscription`
    /// can decide.
    pub async fn capabilities(&self) -> Result<EventCapabilities> {
        let events_url = self.events_url()?;
        match self
            .http
            .soap_ex(
                events_url,
                EVENTS,
                None,
                "GetServiceCapabilities",
                None,
                false,
                "",
                self.clock(),
                Some(SHORT_REQUEST_BUDGET),
            )
            .await
        {
            Ok(raw) => {
                let d = doc(&raw)?;
                if let Some(caps) = deep(d.root(), "Capabilities")
                    && caps
                        .attribute("WSPullPointSupport")
                        .is_some_and(|v| v.eq_ignore_ascii_case("false"))
                {
                    return Err(Error::Unsupported);
                }
                Ok(EventCapabilities {
                    pull_point_support: true,
                })
            }
            Err(Error::Unsupported) => Ok(EventCapabilities {
                pull_point_support: true,
            }),
            Err(e) => Err(e),
        }
    }

    /// Call `GetEventProperties` and return the advertised topic names from `<TopicSet>`.
    pub async fn properties(&self) -> Result<Vec<String>> {
        let events_url = self.events_url()?;
        let raw = self
            .http
            .soap_ex(
                events_url,
                EVENTS,
                None,
                "GetEventProperties",
                None,
                false,
                "",
                self.clock(),
                Some(SHORT_REQUEST_BUDGET),
            )
            .await?;
        parse_topic_set(&raw)
    }

    /// Create a PullPoint subscription with no topic filter and initial termination duration.
    /// Create a PullPoint subscription using a default 5-second exchange budget.
    pub async fn subscribe(&self, initial_termination: Duration) -> Result<PullSubscription> {
        self.subscribe_with_budget(initial_termination, Duration::from_secs(5))
            .await
    }

    /// Create a PullPoint subscription with `initial_termination` and an explicit whole-exchange
    /// deadline starting at `t0` (before the write-ahead `lease_until` write). If the write finishes
    /// at or after `t0 + exchange_budget`, nothing is sent and reservation starts over with a fresh `t0`.
    pub async fn subscribe_with_budget(
        &self,
        initial_termination: Duration,
        exchange_budget: Duration,
    ) -> Result<PullSubscription> {
        let events_url = self.events_url()?;
        let secs = initial_termination.as_secs().max(1);
        let requested = Duration::from_secs(secs);
        let mut deadline = Instant::now() + exchange_budget;
        let max_lease = self.http.hooks().map_or(MAX_SUB_LEASE, |h| h.max_lease());
        if let Some(hooks) = self.http.hooks() {
            const MAX_RESERVE_ATTEMPTS: usize = 3;
            let mut reserved = false;
            for _ in 0..MAX_RESERVE_ATTEMPTS {
                hooks.before_http_send("CreatePullPointSubscription", false)?;
                let t0_mono = Instant::now();
                let t0_epoch_ms = now_epoch_ms();
                hooks.reserve_lease(t0_epoch_ms, requested.max(max_lease), exchange_budget)?;
                let d = t0_mono + exchange_budget;
                if Instant::now() < d {
                    deadline = d;
                    reserved = true;
                    break;
                }
            }
            if !reserved {
                return Err(Error::Offline);
            }
        }
        let payload = format!("<m:InitialTerminationTime>PT{secs}S</m:InitialTerminationTime>");
        let raw = self
            .http
            .soap_ex_checked(
                events_url,
                EVENTS,
                None,
                "CreatePullPointSubscription",
                None,
                false,
                &payload,
                self.clock(),
                Some(deadline),
                Some(Box::new(|http, d| {
                    let addr_raw = parse_subscribe_address(d)?;
                    pin_http_url(http, addr_raw)?;
                    Ok(())
                })),
            )
            .await?;
        let d = doc(&raw)?;
        let resp = find_body_response(&d, EVENTS, None, "CreatePullPointSubscriptionResponse")
            .ok_or(Error::Protocol)?;
        let addr_raw = parse_subscribe_address(&d)?;
        let sub_url = pin_http_url(&self.http, addr_raw)?;
        let now = Instant::now();
        let lifetime = parse_remaining_lifetime_in(resp, self.offset_us).unwrap_or(requested);
        let exceeds_max_lease = lifetime > max_lease;
        if let Some(hooks) = self.http.hooks() {
            hooks.reserve_lease(now_epoch_ms(), lifetime, Duration::ZERO)?;
        }
        Ok(PullSubscription {
            http: Arc::clone(&self.http),
            offset_us: self.offset_us,
            events_url: events_url.clone(),
            sub_url,
            lifetime,
            expires_at: now + lifetime,
            exceeds_max_lease,
            reserved_until: now + lifetime.max(max_lease),
        })
    }

    /// Whether this client's login gate is currently latched.
    pub fn is_login_latched(&self) -> bool {
        self.http.is_login_latched()
    }

    /// Device service URL used to open this client (for diagnostics/tests only; never log).
    pub fn device_url(&self) -> &Url {
        &self.device_url
    }
}

/// Cloneable handle that sends a bounded `Unsubscribe` even when an in-flight pull is dropped.
#[derive(Clone)]
pub struct UnsubscribeHandle {
    http: Arc<Http>,
    offset_us: Option<i64>,
    sub_url: Url,
}

impl UnsubscribeHandle {
    fn clock(&self) -> Option<OffsetDateTime> {
        self.offset_us
            .map(|us| OffsetDateTime::now_utc() + time::Duration::microseconds(us))
    }

    /// Unsubscribe cleanly with a bounded 2-second timeout.
    ///
    /// Only a confirmed `UnsubscribeResponse` clears the write-ahead `lease_until` record.
    pub async fn unsubscribe(self) -> Result<()> {
        if self.http.is_login_latched() {
            return Err(Error::LoginUnknown);
        }
        let res = self
            .http
            .soap_ex(
                &self.sub_url,
                WSNT,
                Some(EVENTS),
                "Unsubscribe",
                Some(ACTION_UNSUBSCRIBE),
                true,
                "",
                self.clock(),
                Some(Duration::from_secs(2)),
            )
            .await
            .map(drop);
        if res.is_ok()
            && let Some(hooks) = self.http.hooks()
        {
            let _ = hooks.clear_lease();
        }
        res
    }
}

/// Active ONVIF PullPoint subscription sharing its parent [`EventsClient`]'s single login gate.
pub struct PullSubscription {
    http: Arc<Http>,
    offset_us: Option<i64>,
    events_url: Url,
    sub_url: Url,
    lifetime: Duration,
    expires_at: Instant,
    exceeds_max_lease: bool,
    reserved_until: Instant,
}

impl PullSubscription {
    fn clock(&self) -> Option<OffsetDateTime> {
        self.offset_us
            .map(|us| OffsetDateTime::now_utc() + time::Duration::microseconds(us))
    }

    /// Whether the camera granted a lease longer than the configured maximum (10 minutes).
    pub fn exceeds_max_lease(&self) -> bool {
        self.exceeds_max_lease
    }

    /// Whether this subscription's login has been proven by an accepted credentialed exchange.
    pub fn is_proven(&self) -> bool {
        self.http.is_proven()
    }

    /// Whether this client was constructed without credentials.
    pub fn is_anonymous_only(&self) -> bool {
        self.http.anonymous_only
    }

    /// Drop login proof so the next credentialed exchange reserves a fresh attempt on the gate.
    pub fn reset_auth_proof(&self) {
        self.http.reset_proven();
    }

    /// Prove the login with one short non-pull `GetEventProperties` request before pulling again.
    pub async fn prove_login(&self) -> Result<Vec<String>> {
        let raw = self
            .http
            .soap_ex(
                &self.events_url,
                EVENTS,
                None,
                "GetEventProperties",
                None,
                false,
                "",
                self.clock(),
                Some(SHORT_REQUEST_BUDGET),
            )
            .await?;
        parse_topic_set(&raw)
    }

    /// Clone a handle that can send `Unsubscribe` if an in-flight pull is cancelled on stop or shutdown.
    pub fn unsubscribe_handle(&self) -> UnsubscribeHandle {
        UnsubscribeHandle {
            http: Arc::clone(&self.http),
            offset_us: self.offset_us,
            sub_url: self.sub_url.clone(),
        }
    }

    /// Subscription lifetime reported at creation or last renewal.
    pub fn lifetime(&self) -> Duration {
        self.lifetime
    }

    /// Monotonic deadline when this subscription is expected to expire.
    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// Time remaining before this subscription expires at `now`.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.expires_at.saturating_duration_since(now)
    }

    /// Whether `Renew` should be sent now so the subscription does not expire within `margin`.
    pub fn needs_renew(&self, now: Instant, margin: Duration) -> bool {
        self.expires_at.saturating_duration_since(now) <= margin
    }

    /// Long-poll for events with `timeout` and at most `limit` messages (capped at
    /// [`MAX_PULL_MESSAGE_LIMIT`]), using `timeout + PULL_HTTP_SLACK` as the whole-exchange budget.
    pub async fn pull(&mut self, timeout: Duration, limit: u32) -> Result<PullBatch> {
        let budget = timeout.saturating_add(PULL_HTTP_SLACK);
        self.pull_with_budget(timeout, budget, limit).await
    }

    /// Long-poll for events with SOAP wait `timeout`, an explicit whole-exchange HTTP budget
    /// covering every HTTP send (challenge + answer + body read), and at most `limit` messages.
    ///
    /// XML parsing and bounded decoding run off the shared async worker threads via
    /// `tokio::task::spawn_blocking`.
    pub async fn pull_with_budget(
        &mut self,
        timeout: Duration,
        exchange_budget: Duration,
        limit: u32,
    ) -> Result<PullBatch> {
        // Never allow a long pull to be the first credentialed exchange (or run while unproven).
        let (timeout, exchange_budget) = if !self.http.is_proven() && !self.http.anonymous_only {
            (
                timeout.min(MIN_PULL_SOAP),
                exchange_budget.min(MIN_PULL_EXCHANGE),
            )
        } else {
            (timeout, exchange_budget)
        };
        let timeout_str = format_iso_duration(timeout);
        let limit = limit.clamp(1, MAX_PULL_MESSAGE_LIMIT);
        let payload =
            format!("<m:Timeout>{timeout_str}</m:Timeout><m:MessageLimit>{limit}</m:MessageLimit>");
        let max_messages = limit as usize;
        let offset_us = self.offset_us;
        let batch = self
            .http
            .soap_ex_blocking(
                &self.sub_url,
                EVENTS,
                "PullMessages",
                Some(ACTION_PULL_MESSAGES),
                true,
                &payload,
                self.clock(),
                Some(exchange_budget),
                move |raw| decode_pull_soap(&raw, max_messages, offset_us),
            )
            .await?;
        if let Some(rem) = batch.remaining {
            let max_lease = self.http.hooks().map_or(MAX_SUB_LEASE, |h| h.max_lease());
            let now = Instant::now();
            self.expires_at = now + rem;
            if rem > max_lease {
                self.exceeds_max_lease = true;
                if let Some(hooks) = self.http.hooks() {
                    hooks.reserve_lease(now_epoch_ms(), rem, Duration::ZERO)?;
                    self.reserved_until = self.reserved_until.max(self.expires_at);
                }
            } else if self.expires_at > self.reserved_until
                && let Some(hooks) = self.http.hooks()
            {
                hooks.reserve_lease(now_epoch_ms(), rem, Duration::ZERO)?;
                self.reserved_until = self.expires_at;
            }
        }
        Ok(batch)
    }

    /// Extend the subscription before it expires using a default 5-second exchange budget.
    pub async fn renew(&mut self, termination: Duration) -> Result<()> {
        self.renew_with_budget(termination, Duration::from_secs(5))
            .await
    }

    /// Extend the subscription before it expires with an explicit whole-exchange deadline starting
    /// at `t0` (before the write-ahead `lease_until` write).
    pub async fn renew_with_budget(
        &mut self,
        termination: Duration,
        exchange_budget: Duration,
    ) -> Result<()> {
        let secs = termination.as_secs().max(1);
        let requested = Duration::from_secs(secs);
        let mut deadline = Instant::now() + exchange_budget;
        let max_lease = self.http.hooks().map_or(MAX_SUB_LEASE, |h| h.max_lease());
        if let Some(hooks) = self.http.hooks() {
            const MAX_RESERVE_ATTEMPTS: usize = 3;
            let mut reserved = false;
            for _ in 0..MAX_RESERVE_ATTEMPTS {
                hooks.before_http_send("Renew", false)?;
                let t0_mono = Instant::now();
                let t0_epoch_ms = now_epoch_ms();
                hooks.reserve_lease(t0_epoch_ms, requested.max(max_lease), exchange_budget)?;
                let d = t0_mono + exchange_budget;
                if Instant::now() < d {
                    deadline = d;
                    reserved = true;
                    break;
                }
            }
            if !reserved {
                return Err(Error::Offline);
            }
        }
        let payload = format!("<m:TerminationTime>PT{secs}S</m:TerminationTime>");
        let raw = self
            .http
            .soap_ex_checked(
                &self.sub_url,
                WSNT,
                Some(EVENTS),
                "Renew",
                Some(ACTION_RENEW),
                true,
                &payload,
                self.clock(),
                Some(deadline),
                Some(Box::new(|_, d| {
                    let resp = find_body_response(d, WSNT, Some(EVENTS), "RenewResponse")
                        .ok_or(Error::Protocol)?;
                    parse_termination_time_us(resp)
                        .map(|_| ())
                        .ok_or(Error::Protocol)
                })),
            )
            .await?;
        let d = doc(&raw)?;
        let resp =
            find_body_response(&d, WSNT, Some(EVENTS), "RenewResponse").ok_or(Error::Protocol)?;
        let _ = parse_termination_time_us(resp).ok_or(Error::Protocol)?;
        let lifetime = parse_remaining_lifetime_in(resp, self.offset_us).unwrap_or(requested);
        let now = Instant::now();
        self.lifetime = lifetime;
        self.expires_at = now + lifetime;
        self.exceeds_max_lease = lifetime > max_lease;
        if let Some(hooks) = self.http.hooks() {
            hooks.reserve_lease(now_epoch_ms(), lifetime, Duration::ZERO)?;
        }
        self.reserved_until = now + lifetime.max(max_lease);
        Ok(())
    }

    /// Whether the underlying login gate is currently latched.
    pub fn is_login_latched(&self) -> bool {
        self.http.is_login_latched()
    }

    /// Unsubscribe cleanly with a bounded 2-second timeout.
    ///
    /// Only a confirmed `UnsubscribeResponse` clears the write-ahead `lease_until` record.
    pub async fn unsubscribe(self) -> Result<()> {
        self.unsubscribe_handle().unsubscribe().await
    }
}

fn pin_http_url(http: &Http, raw: &str) -> Result<Url> {
    let mut u = Url::parse(raw).map_err(|_| Error::Protocol)?;
    if !http.matches_host(&u) {
        return Err(Error::UnsupportedEndpoint(None));
    }
    if u.scheme() != http.scheme()
        || !clean_endpoint(&u, (!http.anonymous_only).then_some(&http.login))
    {
        return Err(Error::Protocol);
    }
    if u.port_or_known_default() != Some(http.addr.port()) {
        return Err(Error::UnsupportedEndpoint(None));
    }
    u.set_password(None).map_err(|_| Error::Protocol)?;
    u.set_username("").map_err(|_| Error::Protocol)?;
    u.set_fragment(None);
    Ok(u)
}

fn parse_events_xaddr(raw: &str, http: &Http) -> Result<Url> {
    let d = doc(raw)?;
    let Some(events_node) = deep(d.root(), "Events") else {
        return Err(Error::Unsupported);
    };
    if val(events_node, "WSPullPointSupport").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return Err(Error::Unsupported);
    }
    let Some(xaddr) = val(events_node, "XAddr")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(Error::Unsupported);
    };
    pin_http_url(http, xaddr)
}

fn parse_topic_set(raw: &str) -> Result<Vec<String>> {
    let d = doc(raw)?;
    let Some(set) = deep(d.root(), "TopicSet") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut visited = 0usize;
    let mut stack: Vec<(Node<'_, '_>, usize, String)> = Vec::new();
    let roots: Vec<_> = set
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() != "MessageDescription")
        .collect();
    for child in roots.into_iter().rev() {
        stack.push((child, 1, String::new()));
    }
    while let Some((node, depth, prefix)) = stack.pop() {
        visited += 1;
        if visited > MAX_TOPIC_VISITED_NODES || depth > MAX_TOPIC_DEPTH {
            return Err(Error::TopicsTooLarge);
        }
        let local = node.tag_name().name();
        let segment = if prefix.is_empty() {
            match node.tag_name().namespace() {
                Some(ns) if ns == ONVIF_TOPICS_NS => format!("tns1:{local}"),
                Some(ns) => match node.lookup_prefix(ns) {
                    Some(p) if !p.is_empty() && p != "tns1" => format!("{p}:{local}"),
                    _ => format!("{{{ns}}}{local}"),
                },
                None => local.to_owned(),
            }
        } else {
            local.to_owned()
        };
        let full_path = if prefix.is_empty() {
            segment
        } else {
            format!("{prefix}/{segment}")
        };
        if full_path.len() > MAX_TOPIC_PATH_LEN {
            return Err(Error::TopicsTooLarge);
        }
        let is_topic = node
            .attributes()
            .any(|a| a.name() == "topic" && a.value().eq_ignore_ascii_case("true"));
        let child_elements: Vec<_> = node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() != "MessageDescription")
            .collect();
        if is_topic || child_elements.is_empty() {
            if out.len() >= MAX_TOPIC_COUNT {
                return Err(Error::TopicsTooLarge);
            }
            out.push(full_path.clone());
        }
        for child in child_elements.into_iter().rev() {
            if depth + 1 > MAX_TOPIC_DEPTH {
                return Err(Error::TopicsTooLarge);
            }
            stack.push((child, depth + 1, full_path.clone()));
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn resolve_topic_namespace(topic_node: Node<'_, '_>, raw_topic: &str) -> String {
    let trimmed = raw_topic.trim();
    let first = trimmed.split('/').next().unwrap_or(trimmed);
    if let Some((prefix, _)) = first.split_once(':') {
        let rest = &trimmed[prefix.len() + 1..];
        match topic_node.lookup_namespace_uri(Some(prefix)) {
            Some(ns) if ns == ONVIF_TOPICS_NS => format!("tns1:{rest}"),
            Some(other) if prefix == "tns1" => format!("{{{other}}}{rest}"),
            _ => trimmed.to_owned(),
        }
    } else {
        trimmed.to_owned()
    }
}

enum NotifDecode {
    Event(RawEvent),
    MalformedNotification,
    ReplyCapHit,
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn decode_pull_soap(
    raw: &str,
    max_messages: usize,
    offset_us: Option<i64>,
) -> BlockingSoap<PullBatch> {
    if is_locked_body(&raw.to_ascii_lowercase()) {
        return BlockingSoap::Locked;
    }
    let Ok(d) = doc(raw) else {
        return BlockingSoap::InvalidEnvelope;
    };
    let env = d.root_element();
    if !env.has_tag_name((SOAP_ENV, "Envelope")) {
        return BlockingSoap::InvalidEnvelope;
    }
    let Some(body) = env
        .children()
        .find(|n| n.is_element() && n.has_tag_name((SOAP_ENV, "Body")))
    else {
        return BlockingSoap::InvalidEnvelope;
    };
    if let Some(fault) = body
        .children()
        .find(|n| n.is_element() && n.has_tag_name((SOAP_ENV, "Fault")))
    {
        if soap_fault_has_code(fault, &["NotAuthorized", "FailedAuthentication"]) {
            return BlockingSoap::UnauthorizedFault;
        }
        if soap_fault_has_code(fault, &["ResourceUnknownFault", "UnableToGetMessagesFault"]) {
            return BlockingSoap::ExpiredFault;
        }
        return BlockingSoap::OtherFault;
    }
    let Some(resp) = body
        .children()
        .find(|n| n.is_element() && n.has_tag_name((EVENTS, "PullMessagesResponse")))
    else {
        return BlockingSoap::InvalidEnvelope;
    };

    let mut term_us = None;
    let mut curr_us = None;
    let mut events = Vec::new();
    let mut malformed_notifications = 0u64;
    let mut malformed_reply = false;
    let mut decoded_bytes = 0usize;
    let mut seen_notifications = 0usize;

    for child in resp.children().filter(|n| n.is_element()) {
        if child.has_tag_name((EVENTS, "CurrentTime")) || child.has_tag_name((WSNT, "CurrentTime"))
        {
            curr_us = child.text().and_then(parse_iso_utc_us);
        } else if child.has_tag_name((EVENTS, "TerminationTime"))
            || child.has_tag_name((WSNT, "TerminationTime"))
        {
            term_us = child.text().and_then(parse_iso_utc_us);
        } else if child.has_tag_name((WSNT, "NotificationMessage")) {
            // Every direct notification counts against MessageLimit, malformed ones included
            // Visiting the (max_messages + 1)-th stops the pass immediately.
            seen_notifications += 1;
            if seen_notifications > max_messages {
                malformed_reply = true;
                break;
            }
            match decode_notification(child, &mut decoded_bytes) {
                NotifDecode::Event(ev) => events.push(ev),
                NotifDecode::MalformedNotification => {
                    malformed_notifications = malformed_notifications.saturating_add(1);
                }
                NotifDecode::ReplyCapHit => {
                    malformed_reply = true;
                    break;
                }
            }
        }
    }

    let remaining = term_us.and_then(|t| {
        let c = curr_us.or_else(|| {
            let off = offset_us?;
            let now_us = (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64;
            now_us.checked_add(off)
        })?;
        let diff_us = t.checked_sub(c)?;
        if diff_us <= 0 {
            Some(Duration::from_millis(100))
        } else {
            Some(Duration::from_micros(diff_us as u64))
        }
    });

    BlockingSoap::Ok(PullBatch {
        events,
        remaining,
        malformed_notifications,
        malformed_reply,
    })
}

fn decode_notification(notif: Node<'_, '_>, decoded_bytes: &mut usize) -> NotifDecode {
    let mut topic_node = None;
    let mut msg_wrapper = None;
    for child in notif.children().filter(|n| n.is_element()) {
        if child.has_tag_name((WSNT, "Topic")) {
            if topic_node.is_some() || child.children().any(|c| c.is_element()) {
                return NotifDecode::MalformedNotification;
            }
            topic_node = Some(child);
        } else if child.has_tag_name((WSNT, "Message")) {
            if msg_wrapper.is_some() {
                return NotifDecode::MalformedNotification;
            }
            msg_wrapper = Some(child);
        } else if child.has_tag_name((WSNT, "SubscriptionReference"))
            || child.has_tag_name((WSNT, "ProducerReference"))
        {
            // Allowed optional WSN metadata siblings.
        } else {
            return NotifDecode::MalformedNotification;
        }
    }

    let Some(topic_node) = topic_node else {
        return NotifDecode::MalformedNotification;
    };
    let Some(topic_text) = topic_node.text().map(str::trim).filter(|s| !s.is_empty()) else {
        return NotifDecode::MalformedNotification;
    };
    if topic_text.len() > MAX_ITEM_NAME_BYTES {
        return NotifDecode::ReplyCapHit;
    }
    let topic = resolve_topic_namespace(topic_node, topic_text);
    if topic.len() > MAX_ITEM_NAME_BYTES {
        return NotifDecode::ReplyCapHit;
    }

    let Some(wrapper) = msg_wrapper else {
        return NotifDecode::MalformedNotification;
    };
    let mut inner_elems = wrapper.children().filter(|n| n.is_element());
    let Some(tt_msg) = inner_elems.next() else {
        return NotifDecode::MalformedNotification;
    };
    if !tt_msg.has_tag_name((TT, "Message")) || inner_elems.next().is_some() {
        return NotifDecode::MalformedNotification;
    }

    let utc_time_us = tt_msg.attribute("UtcTime").and_then(parse_iso_utc_us);
    let operation = tt_msg.attribute("PropertyOperation").map(|v| match v {
        "Initialized" => PropertyOperation::Initialized,
        "Changed" => PropertyOperation::Changed,
        "Deleted" => PropertyOperation::Deleted,
        _ => PropertyOperation::Other,
    });

    let mut source = Vec::new();
    let mut data = Vec::new();
    let mut msg_items = 0usize;
    let mut added_bytes = topic.len();
    if *decoded_bytes + added_bytes > MAX_DECODED_REPLY_BYTES {
        return NotifDecode::ReplyCapHit;
    }

    for section in tt_msg.children().filter(|n| n.is_element()) {
        let target = if section.has_tag_name((TT, "Source")) {
            &mut source
        } else if section.has_tag_name((TT, "Data")) {
            &mut data
        } else if section.has_tag_name((TT, "Key")) {
            continue;
        } else {
            return NotifDecode::MalformedNotification;
        };
        for item in section.children().filter(|n| n.is_element()) {
            if !item.has_tag_name((TT, "SimpleItem")) || item.children().any(|c| c.is_element()) {
                return NotifDecode::MalformedNotification;
            }
            let (Some(name), Some(value)) = (item.attribute("Name"), item.attribute("Value"))
            else {
                return NotifDecode::MalformedNotification;
            };
            msg_items += 1;
            if msg_items > MAX_ITEMS_PER_MESSAGE
                || name.len() > MAX_ITEM_NAME_BYTES
                || value.len() > MAX_ITEM_VALUE_BYTES
            {
                return NotifDecode::ReplyCapHit;
            }
            added_bytes = added_bytes.saturating_add(name.len() + value.len());
            if *decoded_bytes + added_bytes > MAX_DECODED_REPLY_BYTES {
                return NotifDecode::ReplyCapHit;
            }
            target.push((name.to_owned(), value.to_owned()));
        }
    }

    *decoded_bytes += added_bytes;
    NotifDecode::Event(RawEvent {
        topic,
        utc_time_us,
        operation,
        source,
        data,
    })
}

fn find_body_response<'a>(
    d: &'a roxmltree::Document<'a>,
    primary_ns: &str,
    alt_ns: Option<&str>,
    response_name: &str,
) -> Option<Node<'a, 'a>> {
    let env = d.root_element();
    if !env.has_tag_name((SOAP_ENV, "Envelope")) {
        return None;
    }
    let body = env
        .children()
        .find(|n| n.is_element() && n.has_tag_name((SOAP_ENV, "Body")))?;
    body.children().find(|n| {
        n.is_element()
            && (n.has_tag_name((primary_ns, response_name))
                || alt_ns.is_some_and(|alt| n.has_tag_name((alt, response_name))))
    })
}

fn parse_subscribe_address<'a>(d: &'a roxmltree::Document<'a>) -> Result<&'a str> {
    let resp = find_body_response(d, EVENTS, None, "CreatePullPointSubscriptionResponse")
        .ok_or(Error::Protocol)?;
    let sub_ref = resp
        .children()
        .find(|n| {
            n.is_element()
                && (n.has_tag_name((EVENTS, "SubscriptionReference"))
                    || n.has_tag_name((WSNT, "SubscriptionReference")))
        })
        .ok_or(Error::Protocol)?;
    let addr = sub_ref
        .children()
        .find(|n| n.is_element() && n.has_tag_name((WSA, "Address")))
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Error::Protocol)?;
    Ok(addr)
}

fn parse_termination_time_us(resp: Node<'_, '_>) -> Option<i64> {
    resp.children()
        .find(|n| {
            n.is_element()
                && (n.has_tag_name((EVENTS, "TerminationTime"))
                    || n.has_tag_name((WSNT, "TerminationTime")))
        })
        .and_then(|n| n.text())
        .and_then(parse_iso_utc_us)
}

fn parse_remaining_lifetime_in(resp: Node<'_, '_>, offset_us: Option<i64>) -> Option<Duration> {
    let term_us = parse_termination_time_us(resp)?;
    let curr_us = resp
        .children()
        .find(|n| {
            n.is_element()
                && (n.has_tag_name((EVENTS, "CurrentTime"))
                    || n.has_tag_name((WSNT, "CurrentTime")))
        })
        .and_then(|n| n.text())
        .and_then(parse_iso_utc_us)
        .or_else(|| {
            let off = offset_us?;
            let now_us = (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64;
            now_us.checked_add(off)
        })?;
    let diff_us = term_us.checked_sub(curr_us)?;
    if diff_us <= 0 {
        return Some(Duration::from_millis(100));
    }
    Some(Duration::from_micros(diff_us as u64))
}

fn format_iso_duration(d: Duration) -> String {
    let ms = d.as_millis().max(50);
    if ms.is_multiple_of(1000) {
        format!("PT{}S", ms / 1000)
    } else {
        format!("PT{}.{:03}S", ms / 1000, ms % 1000)
    }
}

/// Parse an ISO-8601 / RFC-3339 UTC or offset timestamp into Unix microseconds.
pub fn parse_iso_utc_us(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let (date_part, rest) = s.split_once('T').or_else(|| s.split_once('t'))?;
    let mut date_iter = date_part.split('-');
    let year: i32 = date_iter.next()?.parse().ok()?;
    let month: u8 = date_iter.next()?.parse().ok()?;
    let day: u8 = date_iter.next()?.parse().ok()?;
    if date_iter.next().is_some() {
        return None;
    }

    let (time_part, offset_secs) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0i32)
    } else if let Some(pos) = rest.rfind(['+', '-']) {
        let sign = if rest.as_bytes()[pos] == b'-' { -1 } else { 1 };
        let tz = &rest[pos + 1..];
        let (oh, om) = tz.split_once(':')?;
        let h: i32 = oh.parse().ok()?;
        let m: i32 = om.parse().ok()?;
        if h > 23 || m > 59 {
            return None;
        }
        (&rest[..pos], sign * (h * 3600 + m * 60))
    } else {
        (rest, 0i32)
    };

    let (hms, frac) = match time_part.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (time_part, None),
    };
    let mut time_iter = hms.split(':');
    let hour: u8 = time_iter.next()?.parse().ok()?;
    let minute: u8 = time_iter.next()?.parse().ok()?;
    let second: u8 = time_iter.next()?.parse().ok()?;
    if time_iter.next().is_some() {
        return None;
    }

    let micro: u32 = match frac {
        None => 0,
        Some(f) if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) => return None,
        Some(f) => {
            let mut val = 0u32;
            for i in 0..6 {
                let d = f.as_bytes().get(i).map_or(0, |b| u32::from(b - b'0'));
                val = val * 10 + d;
            }
            val
        }
    };

    let date = Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()?;
    let time = Time::from_hms_micro(hour, minute, second, micro).ok()?;
    let offset = UtcOffset::from_whole_seconds(offset_secs).ok()?;
    let dt = date.with_time(time).assume_offset(offset);
    i64::try_from(dt.unix_timestamp_nanos() / 1_000).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iso_timestamps_with_and_without_fraction_or_offset() {
        let a = parse_iso_utc_us("2026-12-17T12:00:00Z").unwrap();
        let b = parse_iso_utc_us("2026-12-17T12:00:00.500000Z").unwrap();
        let c = parse_iso_utc_us("2026-12-17T14:00:00+02:00").unwrap();
        assert_eq!(b - a, 500_000);
        assert_eq!(a, c);
        assert!(parse_iso_utc_us("not-a-time").is_none());
    }

    #[test]
    fn parse_topic_set_resolves_onvif_namespace_prefix() {
        let xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wstop="http://docs.oasis-open.org/wsn/t-1" xmlns:myonvif="http://www.onvif.org/ver10/topics" xmlns:tns1="http://evil.invalid/topics"><s:Body><GetEventPropertiesResponse><wstop:TopicSet><myonvif:RuleEngine><CellMotionDetector><Motion wstop:topic="true"/></CellMotionDetector></myonvif:RuleEngine><tns1:RuleEngine><CellMotionDetector><Motion wstop:topic="true"/></CellMotionDetector></tns1:RuleEngine></wstop:TopicSet></GetEventPropertiesResponse></s:Body></s:Envelope>"#;
        let topics = parse_topic_set(xml).unwrap();
        assert!(topics.contains(&"tns1:RuleEngine/CellMotionDetector/Motion".to_owned()));
        assert!(topics.contains(
            &"{http://evil.invalid/topics}RuleEngine/CellMotionDetector/Motion".to_owned()
        ));
    }

    #[test]
    fn decode_pull_response_enforces_64kb_decoded_text_cap() {
        let val = "x".repeat(200);
        let items: String = (0..16)
            .map(|i| format!(r#"<tt:SimpleItem Name="K{i}" Value="{val}"/>"#))
            .collect();
        let notif = format!(
            r#"<wsnt:NotificationMessage xmlns:tns1="{ONVIF_TOPICS_NS}"><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data>{items}</tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"#
        );
        // Each notification has ~3.3 KB of decoded text; 30 of them exceed 64 KB (~99 KB).
        let xml = format!(
            r#"<s:Envelope xmlns:s="{SOAP_ENV}" xmlns:m="{EVENTS}" xmlns:wsnt="{WSNT}" xmlns:tt="{TT}"><s:Body><m:PullMessagesResponse>{}</m:PullMessagesResponse></s:Body></s:Envelope>"#,
            notif.repeat(30)
        );
        let BlockingSoap::Ok(batch) = decode_pull_soap(&xml, 64, None) else {
            panic!("expected Ok pull batch");
        };
        assert!(batch.malformed_reply, "must trigger 64 KB decoded text cap");
        assert!(batch.events.len() < 30 && !batch.events.is_empty());
    }

    #[test]
    fn decode_pull_soap_rejects_wrong_element_namespaces() {
        // Right local names, wrong namespace on inner Message/Data -> skipped as malformed!
        let xml = format!(
            r#"<s:Envelope xmlns:s="{SOAP_ENV}" xmlns:m="{EVENTS}" xmlns:wsnt="{WSNT}" xmlns:bad="http://evil.invalid/schema" xmlns:tns1="{ONVIF_TOPICS_NS}"><s:Body><m:PullMessagesResponse><wsnt:NotificationMessage><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><bad:Message PropertyOperation="Changed"><bad:Data><bad:SimpleItem Name="IsMotion" Value="true"/></bad:Data></bad:Message></wsnt:Message></wsnt:NotificationMessage></m:PullMessagesResponse></s:Body></s:Envelope>"#
        );
        let BlockingSoap::Ok(batch) = decode_pull_soap(&xml, 16, None) else {
            panic!("expected Ok batch with malformed notification skipped");
        };
        assert!(batch.events.is_empty());
        assert_eq!(batch.malformed_notifications, 1);
    }

    #[test]
    fn parse_topic_set_rejects_path_over_256_chars() {
        let seg = "A".repeat(70);
        let xml = format!(
            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wstop="http://docs.oasis-open.org/wsn/t-1" xmlns:tns1="http://www.onvif.org/ver10/topics"><s:Body><GetEventPropertiesResponse><wstop:TopicSet><tns1:{seg}><{seg}><{seg}><{seg} wstop:topic="true"/></{seg}></{seg}></tns1:{seg}></wstop:TopicSet></GetEventPropertiesResponse></s:Body></s:Envelope>"#
        );
        assert_eq!(parse_topic_set(&xml).unwrap_err(), Error::TopicsTooLarge);
    }

    #[test]
    fn decode_pull_soap_recognises_expired_only_from_fault_code_not_reason_text() {
        // Expiry-looking text in Reason/Text with a non-expiry fault code must NOT be ExpiredFault!
        let reason_only = format!(
            r#"<s:Envelope xmlns:s="{SOAP_ENV}" xmlns:ter="http://www.onvif.org/ver10/error"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value><s:Subcode><s:Value>ter:InternalError</s:Value></s:Subcode></s:Code><s:Reason><s:Text xml:lang="en">ResourceUnknownFault</s:Text></s:Reason></s:Fault></s:Body></s:Envelope>"#
        );
        assert!(
            matches!(
                decode_pull_soap(&reason_only, 16, None),
                BlockingSoap::OtherFault
            ),
            "expiry text in Reason/Text must not be treated as ExpiredFault"
        );

        // Valid fault Subcode MUST be recognised as ExpiredFault.
        let code_expired = format!(
            r#"<s:Envelope xmlns:s="{SOAP_ENV}" xmlns:wsrf-rw="http://docs.oasis-open.org/wsrf/rw-2"><s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>wsrf-rw:ResourceUnknownFault</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>"#
        );
        assert!(matches!(
            decode_pull_soap(&code_expired, 16, None),
            BlockingSoap::ExpiredFault
        ));
    }
}
