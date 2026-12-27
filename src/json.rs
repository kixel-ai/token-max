//! Readers of loosely typed JSON, shared by `build.rs`, which can't include `safe.rs`.

use std::sync::OnceLock;

use serde_json::{Map, Value};

/// Accept objects without retaining surrounding content; anything else is empty.
pub fn object(value: &Value) -> &Map<String, Value> {
    static EMPTY: OnceLock<Map<String, Value>> = OnceLock::new();
    match value {
        Value::Object(map) => map,
        _ => EMPTY.get_or_init(Map::new),
    }
}

/// Retain only metadata identifiers, never free-form strings.
pub fn label(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let valid = (1..=160).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:/@<>+-".contains(&b));
    valid.then(|| text.to_string())
}

/// Whether an optional JSON member is set: not absent, null, false, zero or an empty string.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}
