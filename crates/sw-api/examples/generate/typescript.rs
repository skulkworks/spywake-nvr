//! Render the JSON Schema constructs actually emitted by the Rust models.
//! Unhandled structural keywords are errors so new constructs cannot silently widen a DTO.
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) fn declarations(defs: &Value) -> Result<String, String> {
    let mut output = String::from(
        "// Generated from sw-api Rust schemas. Regenerate with the generate example.\n\n",
    );
    for (name, schema) in defs.as_object().ok_or("expected schema definitions")? {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("unsupported TypeScript identifier {name}"));
        }
        output.push_str(&format!("export type {name} = {};\n\n", render(schema)?));
    }
    // Each declaration is separated from the next by one empty line.
    output.pop();
    Ok(output)
}

fn render(s: &Value) -> Result<String, String> {
    if s == true {
        return Ok("unknown".into());
    }
    if s == false {
        return Ok("never".into());
    }
    let obj = s.as_object().ok_or("expected schema object")?;
    if obj
        .keys()
        .all(|k| matches!(k.as_str(), "description" | "title"))
    {
        return Ok("unknown".into());
    }
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "description"
                | "title"
                | "type"
                | "format"
                | "pattern"
                | "uniqueItems"
                | "exclusiveMinimum"
                | "minimum"
                | "maximum"
                | "minItems"
                | "maxItems"
                | "minLength"
                | "maxLength"
                | "default"
                | "examples"
                | "writeOnly"
                | "$ref"
                | "oneOf"
                | "anyOf"
                | "allOf"
                | "enum"
                | "const"
                | "not"
                | "properties"
                | "additionalProperties"
                | "required"
                | "items"
                | "prefixItems"
        ) {
            return Err(format!("unsupported schema keyword {key}"));
        }
    }
    // TypeScript cannot subtract literal tags from the open string type.
    // The OpenAPI validator enforces the exclusion for the unknown-kind branch.
    if let Some(excluded) = s.get("not")
        && !(s["type"] == "string" && excluded.get("enum").is_some_and(Value::is_array))
    {
        return Err("unsupported schema exclusion".into());
    }
    if let Some(reference) = s["$ref"].as_str() {
        return reference
            .strip_prefix("#/components/schemas/")
            .map(str::to_owned)
            .ok_or_else(|| format!("unresolved reference {reference}"));
    }
    // An object whose `anyOf` branches only name more required properties: one object type per branch.
    if s.get("properties").is_some()
        && let Some(branches) = s["anyOf"].as_array()
    {
        let mut objects = Vec::new();
        for branch in branches {
            let names = branch
                .as_object()
                .filter(|b| b.len() == 1)
                .and_then(|b| b.get("required"))
                .and_then(Value::as_array)
                .ok_or("unsupported anyOf on an object: only required lists")?;
            let mut each = s.clone();
            each.as_object_mut()
                .ok_or("expected schema object")?
                .remove("anyOf");
            let required = each["required"].as_array().cloned().unwrap_or_default();
            each["required"] =
                Value::Array(required.into_iter().chain(names.iter().cloned()).collect());
            objects.push(object(&each)?);
        }
        return Ok(format!("({})", objects.join(" | ")));
    }
    for (key, join) in [("oneOf", " | "), ("anyOf", " | "), ("allOf", " & ")] {
        if let Some(options) = s[key].as_array() {
            return Ok(format!(
                "({})",
                options
                    .iter()
                    .map(render)
                    .collect::<Result<Vec<_>, _>>()?
                    .join(join)
            ));
        }
    }
    if let Some(v) = s.get("const") {
        return Ok(v.to_string());
    }
    if let Some(values) = s["enum"].as_array() {
        return Ok(values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" | "));
    }
    let kinds: Vec<&str> = if let Some(t) = s["type"].as_str() {
        vec![t]
    } else if let Some(ts) = s["type"].as_array() {
        ts.iter()
            .map(|t| t.as_str().ok_or("invalid type"))
            .collect::<Result<_, _>>()?
    } else {
        return Err(format!("missing schema type {s}"));
    };
    kinds
        .into_iter()
        .map(|kind| match kind {
            "null" | "string" | "boolean" => Ok(kind.to_owned()),
            "number" | "integer" => Ok("number".into()),
            "array" => {
                if let Some(tuple) = s["prefixItems"]
                    .as_array()
                    .or_else(|| s["items"].as_array())
                {
                    // Elements past `minItems` are optional (TrackSample's still bit): `name?`, a union in brackets.
                    let required = s["minItems"].as_u64().map_or(tuple.len(), |n| n as usize);
                    let elements = tuple
                        .iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let rendered = render(item)?;
                            Ok(if i < required {
                                rendered
                            } else if rendered.contains(' ') {
                                format!("({rendered})?")
                            } else {
                                format!("{rendered}?")
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    Ok(format!("[{}]", elements.join(", ")))
                } else {
                    Ok(format!("Array<{}>", render(&s["items"])?))
                }
            }
            "object" => object(s),
            _ => Err(format!("unknown schema type {kind}")),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join(" | "))
}

fn object(s: &Value) -> Result<String, String> {
    if let Some(additional) = s.get("additionalProperties")
        && additional != false
    {
        if s.get("properties").is_some() {
            return Err("mixed map/struct needs a mapping".into());
        }
        return Ok(format!("Record<string, {}>", render(additional)?));
    }
    let required: BTreeSet<_> = s["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut out = String::from("{\n");
    for (name, p) in s["properties"].as_object().into_iter().flatten() {
        let optional = if required.contains(name.as_str()) {
            ""
        } else {
            "?"
        };
        out.push_str(&format!("  {name}{optional}: {};\n", render(p)?));
    }
    out.push('}');
    Ok(out)
}
