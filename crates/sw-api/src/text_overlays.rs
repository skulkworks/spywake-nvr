//! Camera text settings (capability `viewing.text_overlays`).
use serde::{Deserialize, Serialize};

/// Font family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextFont {
    /// System.
    System,
    /// Rounded.
    Rounded,
}

/// Font weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextWeight {
    /// Regular.
    Regular,
    /// Bold.
    Bold,
}

/// Treatment at the edge of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextEdge {
    /// Shadow.
    Shadow,
    /// Outline.
    Outline,
    /// None.
    None,
}

/// Treatment behind the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextBackground {
    /// None.
    None,
    /// Box.
    Box,
}

/// Physical positions on the visible picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextAnchor {
    /// TopLeft.
    TopLeft,
    /// TopCenter.
    TopCenter,
    /// TopRight.
    TopRight,
    /// MiddleLeft.
    MiddleLeft,
    /// MiddleCenter.
    MiddleCenter,
    /// MiddleRight.
    MiddleRight,
    /// BottomLeft.
    BottomLeft,
    /// BottomCenter.
    BottomCenter,
    /// BottomRight.
    BottomRight,
}

/// Complete style of the server’s camera text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TextOverlayStyle {
    /// Font family.
    pub font: TextFont,
    /// Font weight.
    pub weight: TextWeight,
    /// Size as a percentage of visible picture height.
    pub size_pct: i32,
    /// sRGB colour as #RRGGBB.
    pub color: String,
    /// Opacity as a percentage.
    pub opacity_pct: i32,
    /// Text edge effect.
    pub edge: TextEdge,
    /// Background effect.
    pub background: TextBackground,
}

/// A camera item’s sparse style. Omitted fields inherit from the server style.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TextOverlayOverride {
    /// Font family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<TextFont>,
    /// Font weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<TextWeight>,
    /// Size as a percentage of visible picture height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_pct: Option<i32>,
    /// sRGB colour as #RRGGBB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Opacity as a percentage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity_pct: Option<i32>,
    /// Text edge effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<TextEdge>,
    /// Background effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<TextBackground>,
}

impl Default for TextOverlayStyle {
    fn default() -> Self {
        Self {
            font: TextFont::System,
            weight: TextWeight::Regular,
            size_pct: 3,
            color: "#FFFFFF".into(),
            opacity_pct: 100,
            edge: TextEdge::Shadow,
            background: TextBackground::None,
        }
    }
}

/// One entry in a camera's ordered text list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TextOverlay {
    /// Whether the row is drawn.
    pub enabled: bool,
    /// Plain text and optional expansion tokens.
    pub template: String,
    /// Anchor in the visible picture.
    pub anchor: TextAnchor,
    /// Margin as a percentage of visible picture height.
    pub margin_pct: i32,
    /// Fields that override the global style for this row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<TextOverlayOverride>,
}

/// Starting text overlays for a new or upgraded camera.
pub fn default_text_overlays() -> Vec<TextOverlay> {
    [
        ("{name}", TextAnchor::TopLeft),
        ("{time}", TextAnchor::TopRight),
    ]
    .into_iter()
    .map(|(template, anchor)| TextOverlay {
        enabled: true,
        template: template.into(),
        anchor,
        margin_pct: 2,
        style: None,
    })
    .collect()
}
