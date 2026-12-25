//! Turning the raw config of a node instance into the values the node sees: defaults, template
//! rendering and coercion to the declared field kinds.

use serde_json::{Map, Value};

use crate::expr::{self, Scope};
use crate::meta::{ConfigField, FieldType, NodeMeta};

/// Whether any string inside `value` contains a `{{ }}` placeholder.
pub(crate) fn has_template(value: &Value) -> bool {
    match value {
        Value::String(text) => expr::is_template(text),
        Value::Array(items) => items.iter().any(has_template),
        Value::Object(map) => map.values().any(has_template),
        _ => false,
    }
}

fn kind_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "nothing",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Converts a (template-free) value to the kind declared by `field`, or says why it does not fit.
/// `null` always passes: whether a value is required is checked separately.
pub(crate) fn coerce(field: &ConfigField, value: &Value) -> Result<Value, String> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match &field.field_type {
        FieldType::Json | FieldType::Expression => Ok(value.clone()),
        FieldType::Text { .. } | FieldType::Path { .. } | FieldType::Code { .. } => {
            scalar_text(value)
                .map(Value::String)
                .ok_or_else(|| format!("expected text, got {}", kind_name(value)))
        }
        FieldType::Number { min, max, integer } => {
            let number = match value {
                Value::Number(n) => n.as_f64(),
                Value::String(text) => text.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("expected a number, got {}", kind_name(value)))?;
            if *integer && number.fract() != 0.0 {
                return Err(format!("expected a whole number, got {number}"));
            }
            if min.is_some_and(|min| number < min) || max.is_some_and(|max| number > max) {
                return Err(match (min, max) {
                    (Some(min), Some(max)) => format!("{number} is not between {min} and {max}"),
                    (Some(min), None) => format!("{number} is below the minimum of {min}"),
                    (_, Some(max)) => format!("{number} is above the maximum of {max}"),
                    (None, None) => unreachable!("a bound was violated"),
                });
            }
            Ok(if number.fract() == 0.0 && number.abs() < 9.0e15 {
                Value::from(number as i64)
            } else {
                Value::from(number)
            })
        }
        FieldType::Boolean => match value {
            Value::Bool(_) => Ok(value.clone()),
            Value::String(text) if text.eq_ignore_ascii_case("true") => Ok(Value::Bool(true)),
            Value::String(text) if text.eq_ignore_ascii_case("false") => Ok(Value::Bool(false)),
            _ => Err(format!("expected true or false, got {}", kind_name(value))),
        },
        FieldType::Select { options } => match value {
            Value::String(text) if options.iter().any(|option| option.value == *text) => {
                Ok(value.clone())
            }
            Value::String(text) => Err(format!("`{text}` is not one of the allowed options")),
            _ => Err(format!(
                "expected one of the options, got {}",
                kind_name(value)
            )),
        },
        FieldType::List => match value {
            Value::Array(items) => items
                .iter()
                .map(|item| {
                    scalar_text(item)
                        .map(Value::String)
                        .ok_or_else(|| format!("list items must be text, got {}", kind_name(item)))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array),
            Value::String(text) => Ok(Value::Array(vec![Value::String(text.clone())])),
            _ => Err(format!("expected a list, got {}", kind_name(value))),
        },
        FieldType::KeyValue => match value {
            Value::Object(map) => {
                let mut out = Map::with_capacity(map.len());
                for (key, item) in map {
                    let text = scalar_text(item).ok_or_else(|| {
                        format!("value of `{key}` must be text, got {}", kind_name(item))
                    })?;
                    out.insert(key.clone(), Value::String(text));
                }
                Ok(Value::Object(out))
            }
            _ => Err(format!(
                "expected key/value pairs, got {}",
                kind_name(value)
            )),
        },
    }
}

/// Whether `field` is currently shown, given the other values of the instance.
pub(crate) fn is_visible(
    field: &ConfigField,
    meta: &NodeMeta,
    config: &Map<String, Value>,
) -> bool {
    let Some(show_when) = &field.show_when else {
        return true;
    };
    let controlling = config
        .get(&show_when.field)
        .filter(|value| !value.is_null())
        .or_else(|| {
            meta.config
                .iter()
                .find(|f| f.key == show_when.field)
                .map(|f| &f.default)
        });
    controlling.is_some_and(|value| show_when.equals.contains(value))
}

pub(crate) fn is_missing(value: &Value) -> bool {
    value.is_null() || matches!(value, Value::String(text) if text.is_empty())
}

/// Resolves the config of a node instance right before it runs.
///
/// Fields declared in the metadata get their default when absent, have their templates rendered
/// (except `expression` fields, which are passed through untouched) and are coerced to their
/// kind. Keys the metadata does not declare are rendered and passed through.
pub(crate) fn resolve(
    meta: &NodeMeta,
    raw: &Map<String, Value>,
    scope: &Scope<'_>,
) -> Result<Map<String, Value>, String> {
    let mut out = Map::with_capacity(meta.config.len().max(raw.len()));
    for field in &meta.config {
        let value = raw
            .get(&field.key)
            .filter(|value| !value.is_null())
            .unwrap_or(&field.default);
        let resolved = if matches!(field.field_type, FieldType::Expression) {
            value.clone()
        } else {
            let rendered = expr::render_value(value, scope)
                .map_err(|err| format!("{}: {}", field.label, err.message))?;
            coerce(field, &rendered).map_err(|message| format!("{}: {message}", field.label))?
        };
        out.insert(field.key.clone(), resolved);
    }
    for field in &meta.config {
        if field.required && is_missing(&out[&field.key]) && is_visible(field, meta, &out) {
            return Err(format!("{} is required", field.label));
        }
    }
    for (key, value) in raw {
        if !out.contains_key(key) {
            let rendered = expr::render_value(value, scope)
                .map_err(|err| format!("{key}: {}", err.message))?;
            out.insert(key.clone(), rendered);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{NodeCategory, PathMode};
    use serde_json::json;

    fn meta() -> NodeMeta {
        NodeMeta::new("t.t", "T", NodeCategory::Utility)
            .field(ConfigField::text("name", "Name").required())
            .field(
                ConfigField::number("count", "Count")
                    .integer()
                    .range(Some(0.0), Some(10.0))
                    .default(3),
            )
            .field(ConfigField::boolean("flag", "Flag").default(false))
            .field(ConfigField::select("mode", "Mode", &[("a", "A"), ("b", "B")]).default("a"))
            .field(ConfigField::expression("when", "When"))
            .field(ConfigField::list("args", "Args"))
            .field(ConfigField::key_value("env", "Env"))
            .field(ConfigField::path("dir", "Dir", PathMode::Directory))
            .field(
                ConfigField::text("extra", "Extra")
                    .required()
                    .show_when("mode", &[json!("b")]),
            )
    }

    fn resolve_with(raw: Value) -> Result<Map<String, Value>, String> {
        let vars = json!({"n": 4, "who": "Abu", "yes": true});
        let scope = Scope::new().with("vars", &vars);
        resolve(&meta(), raw.as_object().expect("object"), &scope)
    }

    #[test]
    fn applies_defaults_renders_and_coerces() {
        let config = resolve_with(json!({
            "name": "Hi {{ vars.who }}",
            "count": "{{ vars.n * 2 }}",
            "flag": "{{ vars.yes }}",
            "when": "{{ item.size > vars.n }}",
            "args": ["-n", "{{ vars.n }}"],
            "env": {"WHO": "{{ vars.who }}", "N": 1},
            "unknown": "{{ vars.n }}"
        }))
        .expect("resolves");
        assert_eq!(config["name"], "Hi Abu");
        assert_eq!(config["count"], 8);
        assert_eq!(config["flag"], true);
        assert_eq!(config["mode"], "a");
        assert_eq!(
            config["when"], "{{ item.size > vars.n }}",
            "expressions stay raw"
        );
        assert_eq!(config["args"], json!(["-n", "4"]));
        assert_eq!(config["env"], json!({"WHO": "Abu", "N": "1"}));
        assert_eq!(config["dir"], Value::Null);
        assert_eq!(config["unknown"], 4);
    }

    #[test]
    fn reports_missing_and_invalid_values() {
        assert_eq!(resolve_with(json!({})).unwrap_err(), "Name is required");
        assert_eq!(
            resolve_with(json!({"name": "{{ vars.none }}"})).unwrap_err(),
            "Name is required"
        );
        assert!(
            resolve_with(json!({"name": "x", "count": 11}))
                .unwrap_err()
                .contains("between")
        );
        assert!(
            resolve_with(json!({"name": "x", "count": 1.5}))
                .unwrap_err()
                .contains("whole")
        );
        assert!(
            resolve_with(json!({"name": "x", "count": "abc"}))
                .unwrap_err()
                .contains("number")
        );
        assert!(
            resolve_with(json!({"name": "x", "mode": "z"}))
                .unwrap_err()
                .contains("allowed")
        );
        assert!(
            resolve_with(json!({"name": "x", "flag": 1}))
                .unwrap_err()
                .contains("true or false")
        );
        assert!(
            resolve_with(json!({"name": "x", "env": []}))
                .unwrap_err()
                .contains("key/value")
        );
        assert!(
            resolve_with(json!({"name": "{{ 1 + }}"}))
                .unwrap_err()
                .starts_with("Name:")
        );
    }

    #[test]
    fn hidden_fields_are_not_required() {
        assert!(resolve_with(json!({"name": "x"})).is_ok());
        assert_eq!(
            resolve_with(json!({"name": "x", "mode": "b"})).unwrap_err(),
            "Extra is required"
        );
        assert!(resolve_with(json!({"name": "x", "mode": "b", "extra": "e"})).is_ok());
    }

    #[test]
    fn detects_templates_in_nested_values() {
        assert!(has_template(&json!({"a": [1, "{{ x }}"]})));
        assert!(!has_template(&json!({"a": [1, "x"]})));
    }
}
