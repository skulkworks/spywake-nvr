//! Viewing (capability `viewing.v1`) and the camera order (capability `camera.order`).
use crate::*;
use serde::{Deserialize, Serialize};

/// How things that aren't moving are drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NotMoving {
    /// Drawn faintly.
    #[default]
    Faint,
    /// Drawn like moving things.
    Shown,
    /// Not drawn.
    Hidden,
}

/// Whether boxes on things that aren't moving show labels without focus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NotMovingLabels {
    /// Only show the label when focused.
    #[default]
    Off,
    /// Show labels as for moving things.
    On,
}

/// What a box's label says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BoxLabels {
    /// The class only.
    #[default]
    Class,
    /// The class and the detector's confidence.
    ClassConfidence,
}

/// When grid tiles carry boxes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TileBoxes {
    /// On tiles drawn at least 320 px wide.
    #[default]
    #[serde(rename = "from_320")]
    From320,
    /// Never on grid tiles.
    Never,
}

/// How plain motion (motion without a detected object) is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlainMotion {
    /// A faint mark on the timeline and tiles.
    #[default]
    Faint,
    /// Listed with the events.
    Listed,
    /// Not shown.
    Hidden,
}

/// Whether plain motion lights grid tiles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlainMotionTiles {
    /// Only recognised things (a person, a vehicle, an animal, another class) light a tile.
    #[default]
    Off,
    /// An open plain motion incident lights its camera's tile too, more quietly than an object.
    On,
}

/// How every client, and the server's own text, writes a time of day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum TimeFormat {
    /// 24-hour: 15:04.
    #[default]
    #[serde(rename = "24h")]
    H24,
    /// 12-hour: 3:04 PM.
    #[serde(rename = "12h")]
    H12,
}

impl TimeFormat {
    /// A time of day with its seconds: "15:04:05" or "3:04:05 PM".
    pub fn time(self, hour: u8, minute: u8, second: u8) -> String {
        match self {
            Self::H24 => format!("{hour:02}:{minute:02}:{second:02}"),
            Self::H12 => {
                let twelve = match hour % 12 {
                    0 => 12,
                    other => other,
                };
                let half = if hour < 12 { "AM" } else { "PM" };
                format!("{twelve}:{minute:02}:{second:02} {half}")
            }
        }
    }
}

/// GET /viewing and the `viewing` mirror item: how events and boxes are shown on every device signed in to this
/// server. One item, its ID the installation ID, readable by every principal and in every mirror; replaced by an
/// admin with [`PutViewing`] and If-Match. A read type: fields a later server adds are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Viewing {
    /// Ordered text overlays for cameras that use the Viewing defaults. Admin only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_text_overlays: Option<Vec<TextOverlay>>,
    /// Complete camera text style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlay_style: Option<TextOverlayStyle>,
    /// Default date token pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_pattern: Option<String>,
    /// Default time token pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_pattern: Option<String>,
    /// Things that aren't moving: faint (seed), shown or hidden.
    pub not_moving: NotMoving,
    /// Labels on things that aren't moving: off (seed) or on. A stored item from before the field reads off.
    #[serde(default)]
    pub not_moving_labels: NotMovingLabels,
    /// Box labels: class (seed) or class_confidence.
    pub labels: BoxLabels,
    /// Boxes on grid tiles: from_320 (seed) or never.
    pub tile_boxes: TileBoxes,
    /// Plain motion: faint (seed), listed or hidden.
    pub plain_motion: PlainMotion,
    /// Whether plain motion lights grid tiles: off (seed) or on. A stored item from before the field reads off.
    #[serde(default)]
    pub plain_motion_tiles: PlainMotionTiles,
    /// How every client writes a time of day: 24h (seed) or 12h. A stored item from before the field reads 24h. Text
    /// drawn on a camera's picture doesn't follow it: that has its own `time_pattern`.
    #[serde(default)]
    pub time_format: TimeFormat,
}

/// PUT /viewing (admin, If-Match), and schema 2's `[viewing]`: a closed object, an unknown field refused. Every field
/// is required except the two optional switches, the time format and the camera text fields. The server keeps each optional field left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutViewing {
    /// Up to four ordered text overlays for cameras that use the Viewing defaults.
    /// An empty list hides their text. Leaving this field out keeps the current list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_text_overlays: Option<Vec<TextOverlay>>,
    /// Complete camera text style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlay_style: Option<TextOverlayStyle>,
    /// Default date token pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_pattern: Option<String>,
    /// Default time token pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_pattern: Option<String>,
    /// Things that aren't moving: faint, shown or hidden.
    pub not_moving: NotMoving,
    /// Labels on things that aren't moving: off or on. Optional: left out, the current value is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_moving_labels: Option<NotMovingLabels>,
    /// Box labels: class or class_confidence.
    pub labels: BoxLabels,
    /// Boxes on grid tiles: from_320 or never.
    pub tile_boxes: TileBoxes,
    /// Plain motion: faint, listed or hidden.
    pub plain_motion: PlainMotion,
    /// Whether plain motion lights grid tiles: off or on. Optional: left out, the current value is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_motion_tiles: Option<PlainMotionTiles>,
    /// How every client writes a time of day: 24h or 12h. Optional: left out, the current value is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_format: Option<TimeFormat>,
}

impl PutViewing {
    /// Applies the write, keeping each omitted field from `current`.
    pub fn apply(self, current: &Viewing) -> Viewing {
        Viewing {
            default_text_overlays: self
                .default_text_overlays
                .or_else(|| current.default_text_overlays.clone()),
            text_overlay_style: self
                .text_overlay_style
                .or_else(|| current.text_overlay_style.clone()),
            date_pattern: self.date_pattern.or_else(|| current.date_pattern.clone()),
            time_pattern: self.time_pattern.or_else(|| current.time_pattern.clone()),
            not_moving: self.not_moving,
            not_moving_labels: self.not_moving_labels.unwrap_or(current.not_moving_labels),
            labels: self.labels,
            tile_boxes: self.tile_boxes,
            plain_motion: self.plain_motion,
            plain_motion_tiles: self
                .plain_motion_tiles
                .unwrap_or(current.plain_motion_tiles),
            time_format: self.time_format.unwrap_or(current.time_format),
        }
    }
}

impl From<Viewing> for PutViewing {
    fn from(v: Viewing) -> Self {
        PutViewing {
            default_text_overlays: v.default_text_overlays,
            text_overlay_style: v.text_overlay_style,
            date_pattern: v.date_pattern,
            time_pattern: v.time_pattern,
            not_moving: v.not_moving,
            not_moving_labels: Some(v.not_moving_labels),
            labels: v.labels,
            tile_boxes: v.tile_boxes,
            plain_motion: v.plain_motion,
            plain_motion_tiles: Some(v.plain_motion_tiles),
            time_format: Some(v.time_format),
        }
    }
}

impl Default for Viewing {
    fn default() -> Self {
        Self {
            default_text_overlays: Some(default_text_overlays()),
            text_overlay_style: Some(TextOverlayStyle::default()),
            date_pattern: Some("yyyy-MM-dd".into()),
            time_pattern: Some("HH:mm:ss".into()),
            not_moving: NotMoving::default(),
            not_moving_labels: NotMovingLabels::default(),
            labels: BoxLabels::default(),
            tile_boxes: TileBoxes::default(),
            plain_motion: PlainMotion::default(),
            plain_motion_tiles: PlainMotionTiles::default(),
            time_format: TimeFormat::default(),
        }
    }
}

/// GET /camera-order and the `camera_order` mirror item, its ID the installation ID.
///
/// The server keeps one order of every camera. One route serves every principal its own projection: an admin's GET
/// answers the whole list; every other principal reads the IDs of the cameras its own catalog shows, in that order.
/// The version is a hash of the list the caller receives, so a change among cameras the caller can't see leaves both
/// the list and its version as they were; compare it only for equality. A read type: fields a later server adds are
/// ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraOrder {
    /// Camera IDs, first to last.
    pub camera_ids: Vec<Id>,
}

/// PUT /camera-order (admin, If-Match of the whole order's version): the whole list. The answer is the canonical
/// one: IDs of unknown or removed cameras and repeats dropped, cameras left out appended in their current order. A
/// closed object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutCameraOrder {
    /// Camera IDs, first to last.
    pub camera_ids: Vec<Id>,
}
