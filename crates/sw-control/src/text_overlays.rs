//! Validation and upgrade for camera text.
use super::*;
use serde_json::Value;
use sw_api::{
    PutCamera, PutViewing, TextOverlay, TextOverlayOverride, Viewing, default_text_overlays,
};

fn invalid(field: impl Into<String>, message: &str) -> Error {
    Error::Detail {
        code: "invalid_value",
        field: Some(field.into()),
        message: message.into(),
    }
}

pub(crate) fn check_list(value: Option<&Value>, field: &str) -> Result<()> {
    if let Some(value) = value {
        let rows = value
            .as_array()
            .ok_or_else(|| invalid(field, "Use a list of text overlays."))?;
        for (index, row) in rows.iter().enumerate() {
            serde_json::from_value::<TextOverlay>(row.clone())
                .map_err(|_| invalid(format!("{field}.{index}"), "Use a valid text overlay."))?;
        }
    }
    Ok(())
}

pub(crate) fn check_viewing_input(input: &Value) -> Result<()> {
    check_list(input.get("default_text_overlays"), "default_text_overlays")?;
    if let Some(value) = input.get("text_overlay_style") {
        serde_json::from_value::<sw_api::TextOverlayStyle>(value.clone())
            .map_err(|_| invalid("text_overlay_style", "Supply a complete camera text style."))?;
    }
    for key in ["date_pattern", "time_pattern"] {
        if input.get(key).is_some_and(|value| !value.is_string()) {
            return Err(invalid(key, "Use a camera text date or time pattern."));
        }
    }
    Ok(())
}

fn pattern_ok(pattern: &str) -> bool {
    if !(1..=64).contains(&pattern.chars().count())
        || pattern
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return false;
    }
    let mut quoted = false;
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.next_if_eq(&'\'').is_none() {
                quoted = !quoted;
            }
        } else if !quoted && c.is_alphabetic() {
            let mut width = 1;
            while chars.next_if_eq(&c).is_some() {
                width += 1;
            }
            if !matches!(
                (c, width),
                ('y', 1 | 2 | 4)
                    | ('M' | 'L', 1..=4)
                    | ('E', 3 | 4)
                    | ('d' | 'H' | 'h' | 'm' | 's', 1 | 2)
                    | ('a', 1)
                    | ('X', 3)
            ) {
                return false;
            }
        } else if !quoted && matches!(c, '{' | '}') {
            return false;
        }
    }
    !quoted
}

fn style(
    field: &str,
    size: Option<i32>,
    opacity: Option<i32>,
    color: Option<&mut String>,
) -> Result<()> {
    if size.is_some_and(|n| !(1..=8).contains(&n)) {
        return Err(invalid(
            format!("{field}.size_pct"),
            "Size must be 1 to 8 percent.",
        ));
    }
    if opacity.is_some_and(|n| !(0..=100).contains(&n)) {
        return Err(invalid(
            format!("{field}.opacity_pct"),
            "Opacity must be 0 to 100 percent.",
        ));
    }
    if let Some(color) = color {
        if color.len() != 7
            || !color.starts_with('#')
            || !color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(invalid(
                format!("{field}.color"),
                "Use a colour in #RRGGBB format.",
            ));
        }
        color.make_ascii_uppercase();
    }
    Ok(())
}

pub(crate) fn viewing(mut put: PutViewing, current: &Viewing) -> Result<Viewing> {
    if let Some(s) = &mut put.text_overlay_style {
        style(
            "text_overlay_style",
            Some(s.size_pct),
            Some(s.opacity_pct),
            Some(&mut s.color),
        )?;
    }
    for (field, pattern) in [
        ("date_pattern", &put.date_pattern),
        ("time_pattern", &put.time_pattern),
    ] {
        if pattern.as_deref().is_some_and(|p| !pattern_ok(p)) {
            return Err(invalid(
                field,
                "Use a valid camera text date or time pattern.",
            ));
        }
    }
    if let Some(rows) = &mut put.default_text_overlays {
        validate_list(rows, "default_text_overlays")?;
    }
    Ok(put.apply(current))
}

/// Resolve an explicit list or reset, keeping the current choice when both fields are absent.
pub(crate) fn camera(camera: &mut PutCamera, old: Option<&PutCamera>, field: &str) -> Result<()> {
    match (
        camera.text_overlays_follow_defaults,
        &mut camera.text_overlays,
    ) {
        (Some(true), Some(_)) => {
            return Err(invalid(field, "Omit the list to use the Viewing defaults."));
        }
        (Some(false), None) => return Err(invalid(field, "Supply this camera’s overlay list.")),
        (_, Some(rows)) => {
            validate_list(rows, field)?;
            camera.text_overlays_follow_defaults = Some(false);
        }
        (Some(true), None) => {}
        (None, None) => {
            camera.text_overlays_follow_defaults = Some(
                old.and_then(|camera| camera.text_overlays_follow_defaults)
                    .unwrap_or(true),
            );
            camera.text_overlays = old.and_then(|camera| camera.text_overlays.clone());
        }
    }
    Ok(())
}

/// Apply the OV1 upgrade to normalized imported rows without an explicit inheritance choice.
pub(crate) fn import_camera(
    put: &mut PutCamera,
    old: Option<&PutCamera>,
    field: &str,
) -> Result<()> {
    if put.text_overlays_viewing_version.is_some() {
        return Err(Error::Rule("malformed"));
    }
    let legacy_rows = put.text_overlays_follow_defaults.is_none() && put.text_overlays.is_some();
    camera(put, old, field)?;
    if legacy_rows && legacy_follows(put.text_overlays.as_deref()) {
        put.text_overlays = None;
        put.text_overlays_follow_defaults = Some(true);
    }
    Ok(())
}

fn legacy_follows(rows: Option<&[TextOverlay]>) -> bool {
    rows.is_none_or(|rows| rows == default_text_overlays())
}

pub(crate) fn default_rows(viewing: &Viewing) -> Vec<TextOverlay> {
    viewing
        .default_text_overlays
        .clone()
        .unwrap_or_else(default_text_overlays)
}

fn validate_list(rows: &mut [TextOverlay], field: &str) -> Result<()> {
    if rows.len() > 4 {
        return Err(invalid(field, "Use at most four text overlays."));
    }
    for (index, row) in rows.iter_mut().enumerate() {
        let field = format!("{field}.{index}");
        if !(1..=256).contains(&row.template.chars().count())
            || row.template.trim().is_empty()
            || row
                .template
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(invalid(
                format!("{field}.template"),
                "Use 1 to 256 characters on one line.",
            ));
        }
        if !(0..=12).contains(&row.margin_pct) {
            return Err(invalid(
                format!("{field}.margin_pct"),
                "Margin must be 0 to 12 percent.",
            ));
        }
        if let Some(s) = &mut row.style {
            style(
                &format!("{field}.style"),
                s.size_pct,
                s.opacity_pct,
                s.color.as_mut(),
            )?;
            if *s == TextOverlayOverride::default() {
                row.style = None;
            }
        }
    }
    Ok(())
}
