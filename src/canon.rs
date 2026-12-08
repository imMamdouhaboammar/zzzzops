//! Canonical JSON serialization, SHA-256 hashing, float rejection, and deterministic time.

use crate::error::{ErrorCode, Refused, Result};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Maximum integer representable without IEEE-754 precision loss (2^53 - 1).
pub const MAX_INT: i64 = (1_i64 << 53) - 1;
pub const ZERO_OID: &str = "0000000000000000000000000000000000000000";
pub const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Recursively clones a JSON value into a sorted-key representation.
pub fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for k in keys {
                sorted.insert(k.clone(), canonical_value(&map[k]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

/// Compact UTF-8 JSON bytes with lexicographically sorted keys and no extra whitespace.
pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    let norm = canonical_value(value);
    serde_json::to_vec(&norm).expect("serde_json::Value serialization is infallible")
}

/// Lowercase SHA-256 hex digest of `canonical_bytes(value)`.
pub fn hash_value(value: &Value) -> String {
    let digest = Sha256::digest(canonical_bytes(value));
    hex::encode(digest)
}

/// Lowercase SHA-256 hex digest of raw bytes.
pub fn hash_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 2-space indented, sorted-key UTF-8 JSON with trailing newline for `goal.json`.
pub fn goal_bytes(doc: &Value) -> Vec<u8> {
    let norm = canonical_value(doc);
    let mut bytes = serde_json::to_vec_pretty(&norm).expect("Value pretty print is infallible");
    bytes.push(b'\n');
    bytes
}

/// Returns JSON paths of any float values or integers whose magnitude exceeds `MAX_INT`.
pub fn find_floats(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_floats(value, "$", &mut out);
    out
}

fn collect_floats(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => {}
        Value::Number(n) => {
            let safe = if let Some(i) = n.as_i64() {
                i.saturating_abs() <= MAX_INT
            } else if let Some(u) = n.as_u64() {
                u <= MAX_INT as u64
            } else {
                false
            };
            if !safe {
                out.push(path.to_string());
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                collect_floats(item, &format!("{path}[{idx}]"), out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                collect_floats(v, &format!("{path}.{k}"), out);
            }
        }
    }
}

/// Rejects any JSON floats or out-of-range integers in untrusted documents.
pub fn reject_floats(value: &Value, label: &str) -> Result<()> {
    let paths = find_floats(value);
    if paths.is_empty() {
        return Ok(());
    }
    Err(Refused::new(
        ErrorCode::Validation,
        format!(
            "{label} contains unsupported float or out-of-range integer at {}",
            paths.join(", ")
        ),
    ))
}

/// Returns current Unix timestamp, honoring `ZZZOPS_NOW` when set for deterministic tests.
pub fn read_now() -> Result<i64> {
    if let Ok(raw) = std::env::var("ZZZOPS_NOW") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.parse::<i64>().map_err(|_| {
                Refused::new(
                    ErrorCode::Environment,
                    format!("invalid ZZZOPS_NOW value: {trimmed:?}"),
                )
            });
        }
    }
    Ok(Utc::now().timestamp())
}

/// Formats UTC seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn iso(seconds: i64) -> String {
    DateTime::<Utc>::from_timestamp(seconds, 0)
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).expect("epoch valid"))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// Parses strict `YYYY-MM-DDTHH:MM:SSZ` UTC timestamps.
pub fn parse_iso(text: &str) -> Result<i64> {
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%SZ").map_err(|_| {
        Refused::new(
            ErrorCode::Validation,
            format!("invalid ISO timestamp: {text:?}"),
        )
    })?;
    Ok(naive.and_utc().timestamp())
}

/// Formats seconds as a Git raw date string (`@<secs> +0000`).
pub fn git_date(seconds: i64) -> String {
    format!("@{seconds} +0000")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_sorts_keys_recursively_and_hashes_deterministically() {
        let a = json!({"b": 1, "a": {"d": true, "c": [2, {"y": 1, "x": 0}]}});
        let b = json!({"a": {"c": [2, {"x": 0, "y": 1}], "d": true}, "b": 1});
        assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
        assert_eq!(hash_value(&a), hash_value(&b));
        assert_eq!(
            String::from_utf8(canonical_bytes(&a)).unwrap(),
            r#"{"a":{"c":[2,{"x":0,"y":1}],"d":true},"b":1}"#
        );
    }

    #[test]
    fn find_floats_catches_floats_and_large_ints() {
        let v = json!({"ok": 42, "bad_float": 1.5, "nested": [{"big": (1_i64 << 54)}]});
        let found = find_floats(&v);
        assert_eq!(found, vec!["$.bad_float", "$.nested[0].big"]);
    }

    #[test]
    fn iso_roundtrips_cleanly() {
        let ts = 1_760_000_123;
        let formatted = iso(ts);
        assert_eq!(formatted, "2025-10-09T08:55:23Z");
        assert_eq!(parse_iso(&formatted).unwrap(), ts);
    }
}
